//! Web pages as sources: the Chromium Embedded Framework in a program of its own,
//! `moonbase-bridge-browser` (ADR-022).
//!
//! **Two processes.** The helper runs the engine and applies the rules for a page. Everything that
//! is a decision is here: when a page is on air, when it reloads, when it has failed and how long it
//! waits. The two talk through one socket (`bridge_pages::wire`), and pictures come through shared
//! memory (`bridge_pages::frames`) as ordinary frames of the CPU path. A fault of the engine closes
//! the socket, and that is all Bridge sees of it.
//!
//! **Two threads, and nobody waits for them.** The thread `browser` holds the pages and the helper
//! process. [`BrowserHost::open`], [`Session::consumers_changed`] and dropping a session only post a
//! command. A thread `browser-frames` for each helper reads its reports: it publishes pictures
//! itself and hands the rest on. Only the end of the host waits, about two seconds at most.
//!
//! **Sound** comes through the socket, and the thread `browser-frames` hands it to the mix
//! ([`PageSounds`]) while the page is on air. It passes the same gate as the pictures.
//!
//! **A page that fails** leaves the air under the lock of its gate, which publishing takes too: no
//! new frames, no picture, then `Failed`, once. No late frame can bring it back.
//!
//! **A page that opens** is on air when its document has drawn two frames: before that the engine shows
//! white.
//!
//! **A page that reloads** (back on screen with `refreshOnActivate`, or `intervalMs`) blocks frames
//! first, reloads, and lets them through when the new document has drawn two frames. A page that must
//! not show its old picture is cleared as well, directly in [`Session::consumers_changed`] when the
//! last consumer leaves: the next tick of the renderer would take the old frame before a command
//! reached this thread.
//!
//! **Failures:** a page that failed waits before it opens again (2 s, doubling to 60 s, per key), and
//! says `Starting` meanwhile. The end of the helper fails every page it had, and the next page
//! starts a new one. A helper whose main thread does not answer for too long is ended. A page whose
//! script never returns is found by a question that gets no answer.
//!
//! **The first start** of an engine can take many seconds, because it reads every font of the system
//! then. So the thread starts a new engine once before a page asks for it, and the start has a limit of
//! its own that does not count as the time of a page.
//!
//! The address of a page never reaches a log or an error: only scheme and host do.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Program, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bridge_contract::source_error_code::UNSUPPORTED;
use bridge_pages::frames::FrameStore;
use bridge_pages::wire::{Channel, FromHelper, Level, LoadFailure, Order, PageId, Question, Report};
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions};

use super::page_sound::{PageSounds, monotonic_ns};
use crate::browser::{BROWSER_CRASHED, BrowserKey, BrowserSettings, PAGE_FAILED};
use crate::browser_data::prepare_data_folder;
use crate::browser_life::{PageLife, Ping, Reload, ScriptPing, Waits};
use crate::clock::MediaClock;
use crate::frame::VideoFrame;
use crate::live::{CapturePath, CpuReason, LiveError, LiveSink, LiveStatus};
use crate::manager::Session;
use crate::preview::CpuPreview;
use crate::visual_sound::VisualSounds;

/// The library of the engine, in its folder.
const ENGINE_LIBRARY: &str = "libcef.so";

/// How long a page may take until `DOMContentLoaded`, before it fails with `page_failed`. It counts from
/// its opening, or from the moment the engine is ready when that comes later. A reload has the same time.
const LOAD_TIMEOUT: Duration = Duration::from_secs(20);
/// How long the engine may take to start. It is ready in less than a second, except when the font list
/// it keeps for itself in `~/.cache/fontconfig` is not there: then it reads every font of the system
/// first, which took more than 20 s on a computer with many. A helper that ends is noticed at once.
const START_LIMIT: Duration = Duration::from_secs(90);
/// How often the thread looks at its pages while some are open, and while none is.
const TICK: Duration = Duration::from_millis(20);
const IDLE_TICK: Duration = Duration::from_millis(250);
/// How often the helper is pinged, and how long silence may last.
const PING_EVERY: Duration = Duration::from_secs(2);
const SILENCE_LIMIT: Duration = Duration::from_secs(10);
/// How often a page with consumers is asked to run a script, and how long it may not answer.
const SCRIPT_EVERY: Duration = Duration::from_secs(3);
const SCRIPT_LIMIT: Duration = Duration::from_secs(10);
/// How long the block stays after `DOMContentLoaded`, when the page does not say that it painted.
const PAINT_WAIT: Duration = Duration::from_secs(5);
/// A question that failed (the document was replaced) is asked again after this.
const PAINT_RETRY: Duration = Duration::from_millis(50);
/// How long the block stays after the page said it drew two frames: its process has drawn them, but
/// the engine can still hand over the old document for a frame.
const PAINT_SETTLE: Duration = Duration::from_millis(100);
/// A helper without pages ends after this: it holds a few hundred megabytes.
const IDLE_HELPER: Duration = Duration::from_secs(30);
/// How long `--check` may take. It loads the engine from the disk, 200 MB.
const CHECK_LIMIT: Duration = Duration::from_secs(20);
/// What one helper may write into Bridge's log: so many lines, of so many characters.
const MOST_LOG_LINES: usize = 256;
const MOST_LOG_TEXT: usize = 512;
/// How long a helper that was asked to end may take.
const END_WAIT: Duration = Duration::from_secs(2);

/// Counts the frames of all pages, so a session that takes over never repeats one.
static SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// What a test can change.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Timing {
    pub(crate) start_limit: Duration,
    pub(crate) load_timeout: Duration,
    pub(crate) ping_every: Duration,
    pub(crate) silence_limit: Duration,
    pub(crate) script_every: Duration,
    pub(crate) script_limit: Duration,
    pub(crate) idle_helper: Duration,
    /// More switches for the engine of a debug helper.
    pub(crate) switches: &'static str,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            start_limit: START_LIMIT,
            load_timeout: LOAD_TIMEOUT,
            ping_every: PING_EVERY,
            silence_limit: SILENCE_LIMIT,
            script_every: SCRIPT_EVERY,
            script_limit: SCRIPT_LIMIT,
            idle_helper: IDLE_HELPER,
            switches: "",
        }
    }
}

fn failure(code: &'static str, message: impl Into<String>) -> LiveError {
    LiveError {
        code,
        message: message.into(),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The folder of the engine in use. It changes when Bridge moves to another version: the browser thread
/// then ends the helper of the old one, and its pages load again in the new one.
#[derive(Debug, Clone)]
pub struct EngineFolder(Arc<Mutex<PathBuf>>);

impl EngineFolder {
    /// The engine Bridge begins with.
    pub fn new(folder: impl Into<PathBuf>) -> Self {
        Self(Arc::new(Mutex::new(folder.into())))
    }

    /// Changes to another engine, for every copy of this.
    pub fn set(&self, folder: impl Into<PathBuf>) {
        *lock(&self.0) = folder.into();
    }

    /// Where the engine is now.
    pub fn get(&self) -> PathBuf {
        lock(&self.0).clone()
    }
}

/// Whether the engine runs on this computer, told by the part of Bridge that tries it. Until then a page
/// says `Starting`: trying it takes a second or more, and nothing waits for that.
#[derive(Debug, Clone, Default)]
pub struct EngineVerdict(Arc<Mutex<Option<Result<(), String>>>>);

impl EngineVerdict {
    /// The engine passed its check. From now on pages open.
    pub fn runs(&self) {
        *lock(&self.0) = Some(Ok(()));
    }

    /// The engine does not run, and `why` is the reason each page gives. A later check may change it.
    pub fn fails(&self, why: impl Into<String>) {
        *lock(&self.0) = Some(Err(why.into()));
    }

    /// Whether the engine passed its check.
    pub fn is_good(&self) -> bool {
        matches!(*lock(&self.0), Some(Ok(())))
    }

    /// `None` while nobody knows.
    fn get(&self) -> Option<Result<(), LiveError>> {
        lock(&self.0)
            .clone()
            .map(|result| result.map_err(|why| failure(UNSUPPORTED, why)))
    }
}

// ------------------------------------------------------------------------------------------------
// The picture of a page.

/// What every thread that touches a page shares with it.
struct PageHandle {
    sink: LiveSink,
    key: BrowserKey,
    gate: Mutex<Gate>,
    /// Taken before `gate`, never after it.
    preview: Mutex<CpuPreview>,
}

/// Whether frames of the page go on air. Publishing holds the lock, so a change is exact. The renderer
/// asks for it in [`Session::consumers_changed`], so nothing that takes time happens under it.
struct Gate {
    /// For good: the page failed or was closed.
    gone: bool,
    /// Until [`PageHandle::lift`].
    held: bool,
    /// Counts the blocks. A picture that was being copied when one began belongs to the past.
    blocks: u64,
    failed: bool,
}

impl PageHandle {
    /// Held until the first document is there.
    fn new(sink: LiveSink, key: BrowserKey) -> Arc<Self> {
        Arc::new(Self {
            sink,
            key,
            gate: Mutex::new(Gate {
                gone: false,
                held: true,
                blocks: 0,
                failed: false,
            }),
            preview: Mutex::default(),
        })
    }

    /// The number of the block a picture must be published under, or `None` when it would be dropped.
    fn open_for(&self) -> Option<u64> {
        let gate = lock(&self.gate);
        (!gate.gone && !gate.held).then_some(gate.blocks)
    }

    /// Does something with the sink while no block can begin, or nothing when one began since `blocks`.
    fn if_open(&self, blocks: u64, act: impl FnOnce(&LiveSink)) {
        let gate = lock(&self.gate);
        if !gate.gone && !gate.held && gate.blocks == blocks {
            act(&self.sink);
        }
    }

    fn publish(&self, blocks: u64, captured_ns: u64, picture: Vec<u8>) {
        let (width, height) = (self.key.width, self.key.height);
        self.if_open(blocks, |sink| {
            let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let stride = width as usize * 4;
            sink.publish(VideoFrame::bgra(seq, captured_ns, width, height, stride, picture));
        });
        self.offer_preview(blocks, &mut lock(&self.preview));
    }

    /// Makes the preview picture a page that stands still owes.
    fn flush_preview(&self) {
        // While the other thread makes one, nothing is owed.
        if let Ok(mut preview) = self.preview.try_lock()
            && let Some(blocks) = self.open_for()
        {
            self.offer_preview(blocks, &mut preview);
        }
    }

    /// Scales the newest frame for the previews, without the lock of the gate.
    fn offer_preview(&self, blocks: u64, preview: &mut CpuPreview) {
        if let Some(frame) = self.sink.frame()
            && let Some(picture) = preview.make(&self.sink, &frame)
        {
            self.if_open(blocks, |sink| sink.publish_preview(picture));
        }
    }

    fn block(&self, clear: bool) {
        let mut gate = lock(&self.gate);
        gate.held = true;
        gate.blocks += 1;
        if clear {
            self.sink.clear_frame();
        }
    }

    fn lift(&self) {
        lock(&self.gate).held = false;
    }

    fn is_held(&self) -> bool {
        lock(&self.gate).held
    }

    fn close(&self) {
        lock(&self.gate).gone = true;
    }

    /// Takes the page off the air and says why. `false` when it had failed already.
    fn fail(&self, error: &LiveError) -> bool {
        let mut gate = lock(&self.gate);
        gate.gone = true;
        if std::mem::replace(&mut gate.failed, true) {
            return false;
        }
        self.sink.clear_frame();
        self.sink.set_status(LiveStatus::Failed(error.clone()));
        true
    }

    fn is_failed(&self) -> bool {
        lock(&self.gate).failed
    }
}

// ------------------------------------------------------------------------------------------------
// The host.

enum Command {
    Open {
        id: PageId,
        key: BrowserKey,
        handle: Arc<PageHandle>,
    },
    Consumers {
        id: PageId,
        count: usize,
    },
    Close {
        id: PageId,
    },
    /// From the thread that reads the helper number `helper`.
    Report {
        helper: u64,
        report: Report,
    },
    /// The socket of the helper closed.
    Lost {
        helper: u64,
    },
    Shutdown,
    /// The process id of the helper, for tests.
    #[cfg(test)]
    Helper(mpsc::Sender<Option<u32>>),
    /// A fault on the browser thread, for tests.
    #[cfg(test)]
    Panic,
}

/// The browser thread and the way to it.
pub(crate) struct BrowserHost {
    settings: BrowserSettings,
    commands: mpsc::Sender<Command>,
    thread: Mutex<Option<JoinHandle<()>>>,
    next_id: AtomicU64,
}

impl std::fmt::Debug for BrowserHost {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("BrowserHost").finish_non_exhaustive()
    }
}

impl BrowserHost {
    /// Starts the thread. The helper starts with the first page, and once before it when this engine
    /// never ran here ([`Engine::warm_up`]).
    pub(crate) fn start(settings: BrowserSettings, timing: Timing) -> io::Result<Self> {
        let (commands, receiver) = mpsc::channel();
        let (own_settings, own_commands) = (settings.clone(), commands.clone());
        let thread = std::thread::Builder::new()
            .name("browser".to_owned())
            .spawn(move || run(own_settings, timing, own_commands, &receiver))?;
        Ok(Self {
            settings,
            commands,
            thread: Mutex::new(Some(thread)),
            next_id: AtomicU64::new(1),
        })
    }

    /// Opens a page. The status is `Starting` and the call returns at once: the page is made by the
    /// browser thread and the helper, and its failures arrive as `Failed` on `sink`.
    pub(crate) fn open(&self, key: &BrowserKey, sink: LiveSink) -> Result<Box<dyn Session>, LiveError> {
        key.check_size()?;
        if !self.settings.engine.get().join(ENGINE_LIBRARY).is_file() {
            return Err(failure(UNSUPPORTED, "the browser engine is not downloaded"));
        }
        if let Some(Err(error)) = self.settings.verdict.get() {
            return Err(error);
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        sink.set_path(CapturePath::Cpu(CpuReason::GpuPathDisabled));
        sink.set_status(LiveStatus::Starting);
        let handle = PageHandle::new(sink, key.clone());
        let session = Box::new(PageSession {
            id,
            commands: self.commands.clone(),
            handle: Arc::clone(&handle),
            refresh_on_activate: key.refresh_on_activate,
        });
        let open = Command::Open {
            id,
            key: key.clone(),
            handle,
        };
        self.commands
            .send(open)
            .map_err(|_| failure(PAGE_FAILED, "the browser thread is not running"))?;
        Ok(session)
    }

    /// The process id of the helper, while one runs.
    #[cfg(test)]
    pub(crate) fn helper(&self) -> Option<u32> {
        let (sender, receiver) = mpsc::channel();
        self.commands.send(Command::Helper(sender)).ok()?;
        receiver.recv_timeout(Duration::from_secs(5)).ok()?
    }

    /// Makes the browser thread fail.
    #[cfg(test)]
    pub(crate) fn break_thread(&self) {
        let _ = self.commands.send(Command::Panic);
    }
}

impl Drop for BrowserHost {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Shutdown);
        if let Some(thread) = lock(&self.thread).take() {
            // It ends the helper within `END_WAIT`, by force if it must.
            let _ = thread.join();
        }
    }
}

/// A page held by the manager. Dropping it blocks the page's frames at once and posts its close.
struct PageSession {
    id: PageId,
    commands: mpsc::Sender<Command>,
    handle: Arc<PageHandle>,
    refresh_on_activate: bool,
}

impl Session for PageSession {
    fn consumers_changed(&self, count: usize) {
        if count == 0 && self.refresh_on_activate && !self.handle.is_failed() {
            // The renderer takes the newest frame in the tick that follows, and a command to the
            // browser thread would come after it.
            self.handle.block(true);
        }
        let _ = self.commands.send(Command::Consumers { id: self.id, count });
    }
}

impl Drop for PageSession {
    fn drop(&mut self) {
        self.handle.close();
        let _ = self.commands.send(Command::Close { id: self.id });
    }
}

// ------------------------------------------------------------------------------------------------
// The helper process.

/// The pages of one helper that hand over pictures, for the thread that reads it.
type Stores = Arc<Mutex<HashMap<PageId, (Arc<PageHandle>, Arc<FrameStore>)>>>;

/// A running helper.
struct Helper {
    number: u64,
    /// The folder of the engine it runs.
    engine: PathBuf,
    child: Child,
    channel: Arc<Channel>,
    reader: Option<JoinHandle<()>>,
    stores: Stores,
    started: Instant,
    /// The engine said that it runs.
    ready: bool,
    pinged: Instant,
    answered: Instant,
}

/// What the helper gets of Bridge's environment: where things are, the language, and the proxy. No
/// display and no message bus, so the engine cannot reach the desktop, and nothing secret.
fn environment(engine: &Path) -> Vec<(OsString, OsString)> {
    environment_of(engine, |name| std::env::var_os(name))
}

fn environment_of(engine: &Path, own: impl Fn(&str) -> Option<OsString>) -> Vec<(OsString, OsString)> {
    const KEPT: [&str; 24] = [
        "HOME",
        "PATH",
        "LANG",
        "LANGUAGE",
        "LC_ALL",
        "LC_CTYPE",
        "TZ",
        "TMPDIR",
        "XDG_CACHE_HOME",
        "XDG_CONFIG_DIRS",
        "XDG_CONFIG_HOME",
        "XDG_DATA_DIRS",
        "XDG_DATA_HOME",
        "FONTCONFIG_FILE",
        "FONTCONFIG_PATH",
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "no_proxy",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "MOONBASE_BROWSER_LOG",
    ];
    let mut kept: Vec<(OsString, OsString)> = KEPT
        .iter()
        .filter_map(|name| Some((OsString::from(name), own(name)?)))
        .collect();
    kept.push(("LD_LIBRARY_PATH".into(), engine.into()));
    // An address that leads nowhere: without one the libraries look in the usual place.
    kept.push(("DBUS_SESSION_BUS_ADDRESS".into(), "unix:path=/dev/null".into()));
    kept.push(("DBUS_SYSTEM_BUS_ADDRESS".into(), "unix:path=/dev/null".into()));
    kept
}

/// Whether the engine can run on this computer: every library it needs is there, and so is its
/// sandbox. It takes a moment, and is asked once when Bridge starts or the engine arrives.
pub(crate) fn check_engine(settings: &BrowserSettings) -> Result<(), LiveError> {
    let unsupported = |why: String| Err(failure(UNSUPPORTED, why));
    let engine = settings.engine.get();
    if !engine.join(ENGINE_LIBRARY).is_file() {
        return unsupported("the browser engine is not downloaded".to_owned());
    }
    let mut check = settings.program.command();
    check.arg("--check").env_clear().envs(environment(&engine));
    match output_in_time(check, CHECK_LIMIT) {
        Err(error) => unsupported(format!("the browser helper does not start: {error}")),
        Ok(output) => match output.status.code() {
            Some(0) => Ok(()),
            Some(3) => unsupported(
                "this system does not let programs make user namespaces, and the browser engine does not run without \
                 its sandbox (see README.txt of the Linux package)"
                    .to_owned(),
            ),
            // The loader's own code. It names the first library that is missing.
            Some(127) => unsupported(format!(
                "a system library of the browser engine is missing: {}",
                missing_library(&String::from_utf8_lossy(&output.stderr))
            )),
            _ => unsupported(format!("the browser engine does not run here ({})", output.status)),
        },
    }
}

/// Starts the engine in `folder` beside the one in use, until it says that it is ready. It takes a
/// second or more, and up to a minute and a half for an engine that is new to this computer.
pub(crate) fn try_engine(settings: &BrowserSettings, folder: &Path) -> Result<(), LiveError> {
    try_engine_in(settings, folder, START_LIMIT)
}

fn try_engine_in(settings: &BrowserSettings, folder: &Path, limit: Duration) -> Result<(), LiveError> {
    let mut name = settings.data_folder.file_name().unwrap_or_default().to_owned();
    name.push("-trial");
    let trial = BrowserSettings {
        engine: EngineFolder::new(folder),
        data_folder: settings.data_folder.with_file_name(name),
        ..settings.clone()
    };
    check_engine(&trial)?;
    let failed = |why: String| failure(PAGE_FAILED, why);
    prepare_data_folder(&trial.data_folder).map_err(|error| failed(format!("no folder for the trial: {error}")))?;
    let (commands, reports) = mpsc::channel();
    let result = Helper::start(&trial, "", 0, &commands)
        .map_err(|error| failed(format!("the browser helper did not start: {error}")))
        .and_then(|mut helper| {
            let result = wait_until_ready(&reports, Instant::now() + limit).map_err(failed);
            let _ = helper.end(END_WAIT);
            result
        });
    if let Err(error) = std::fs::remove_dir_all(&trial.data_folder) {
        tracing::debug!(%error, "the folder of the trial stays");
    }
    result
}

fn wait_until_ready(reports: &mpsc::Receiver<Command>, deadline: Instant) -> Result<(), String> {
    loop {
        match reports.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Command::Report {
                report: Report::Ready, ..
            }) => return Ok(()),
            Ok(Command::Report {
                report: Report::StartFailed { why },
                ..
            }) => return Err(why),
            Ok(Command::Lost { .. }) => return Err("the browser process stopped".to_owned()),
            Ok(_) => {}
            Err(_) => return Err("the browser engine did not start in time".to_owned()),
        }
    }
}

/// Runs a program to its end, or ends it after `limit`. What it says on standard error is short.
fn output_in_time(mut program: Program, limit: Duration) -> io::Result<Output> {
    let mut child = program
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let end = Instant::now() + limit;
    while child.try_wait()?.is_none() {
        if Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(io::ErrorKind::TimedOut, "it gave no answer in time"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child.wait_with_output()
}

/// The library in `error while loading shared libraries: libnss3.so: cannot open ...`.
fn missing_library(message: &str) -> &str {
    message
        .split_once("shared libraries: ")
        .and_then(|(_, rest)| rest.split(':').next())
        .unwrap_or("unknown")
}

impl Helper {
    fn start(
        settings: &BrowserSettings,
        switches: &str,
        number: u64,
        commands: &mpsc::Sender<Command>,
    ) -> io::Result<Self> {
        let (channel, theirs) = Channel::pair()?;
        // The engine's own log, for a developer, only with a debug build of the helper.
        let errors = if std::env::var_os("MOONBASE_BROWSER_LOG").is_some() {
            Stdio::inherit()
        } else {
            Stdio::null()
        };
        let engine = settings.engine.get();
        let child = settings
            .program
            .command()
            .env_clear()
            .envs(environment(&engine))
            .env("MOONBASE_BROWSER_SWITCHES", switches)
            .current_dir("/")
            .stdin(Stdio::from(OwnedFd::from(theirs)))
            .stdout(Stdio::null())
            .stderr(errors)
            // A group of its own: Ctrl+C in a terminal reaches only Bridge, and the engine's
            // processes can be ended together.
            .process_group(0)
            .spawn()?;
        let channel = Arc::new(channel);
        let now = Instant::now();
        let mut helper = Self {
            number,
            engine,
            child,
            channel: Arc::clone(&channel),
            reader: None,
            stores: Stores::default(),
            started: now,
            ready: false,
            pinged: now,
            answered: now,
        };
        // From here on a failure drops `helper`, which ends the process.
        let (stores, commands) = (Arc::clone(&helper.stores), commands.clone());
        let sounds = settings.sounds.clone();
        helper.reader = Some(
            std::thread::Builder::new()
                .name("browser-frames".to_owned())
                .spawn(move || read_reports(number, &channel, &stores, sounds, &commands))?,
        );
        helper.channel.send(
            &Order::Start {
                engine: helper.engine.clone(),
                data: settings.data_folder.clone(),
                bridge_port: settings.bridge_port,
            },
            None,
        )?;
        tracing::info!(pid = helper.child.id(), "the browser helper starts");
        Ok(helper)
    }

    /// Never waits. A full or closed socket needs nothing here: the reader sees the end of the
    /// helper, and the ping its silence.
    fn send(&self, order: &Order) {
        if let Err(error) = self.channel.send(order, None) {
            tracing::debug!(%error, ?order, "the browser helper did not take an order");
        }
    }

    /// Whether the process ended. It is not collected yet, so its number still belongs to it.
    fn ended(&self) -> bool {
        let options = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
        !matches!(rustix::process::waitid(WaitId::Pid(self.pid()), options), Ok(None))
    }

    fn pid(&self) -> Pid {
        Pid::from_child(&self.child)
    }

    /// Ends the helper and every process of the engine. `wait` lets it close its pages first.
    fn end(&mut self, wait: Duration) -> io::Result<ExitStatus> {
        if !wait.is_zero() {
            self.send(&Order::Quit);
            let end = Instant::now() + wait;
            while !self.ended() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        // The whole group, also when the helper is gone already.
        let _ = rustix::process::kill_process_group(self.pid(), Signal::KILL);
        let status = self.child.wait();
        self.channel.shut();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        status
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        if self.reader.is_some() {
            let _ = self.end(Duration::ZERO);
        }
    }
}

/// The thread `browser-frames` of one helper.
///
/// The helper is trusted with pictures and words, not with Bridge's time or its log: a slot whose
/// release did not reach it stays taken, and it can write only so many lines.
fn read_reports(
    helper: u64,
    channel: &Channel,
    stores: &Stores,
    sounds: VisualSounds,
    commands: &mpsc::Sender<Command>,
) {
    let mut sounds = PageSounds::new(sounds);
    let mut taken: HashSet<(PageId, u8)> = HashSet::new();
    let mut lines = 0_usize;
    loop {
        match channel.receive_from_helper() {
            Ok(Some(FromHelper::Report(Report::Frame { page, slot }))) => {
                let captured_ns = MediaClock::now_ns();
                let entry = lock(stores).get(&page).cloned();
                let Some((handle, store)) = entry else {
                    continue;
                };
                if taken.contains(&(page, slot)) {
                    continue;
                }
                if let Some(blocks) = handle.open_for()
                    && let Ok(picture) = store.read(slot)
                {
                    handle.publish(blocks, captured_ns, picture);
                }
                if channel.send(&Order::Release { page, slot }, None).is_err() {
                    taken.insert((page, slot));
                }
            }
            Ok(Some(FromHelper::Sound(sound))) => {
                let handle = {
                    let stores = lock(stores);
                    sounds.keep(|page| stores.contains_key(&page));
                    stores.get(&sound.page).map(|(handle, _)| Arc::clone(handle))
                };
                if let Some(handle) = handle
                    && handle.open_for().is_some()
                {
                    sounds.play(&handle.key, sound, monotonic_ns());
                }
            }
            Ok(Some(FromHelper::Report(Report::Log { level, text }))) => {
                lines += 1;
                if lines <= MOST_LOG_LINES {
                    let text = log_text(&text);
                    match level {
                        Level::Warn => tracing::warn!("browser: {text}"),
                        Level::Info => tracing::info!("browser: {text}"),
                        Level::Debug => tracing::debug!("browser: {text}"),
                    }
                } else if lines == MOST_LOG_LINES + 1 {
                    tracing::warn!("the browser helper writes too much; the rest is left out");
                }
            }
            Ok(Some(FromHelper::Report(report))) => {
                if commands.send(Command::Report { helper, report }).is_err() {
                    return;
                }
            }
            Ok(None) | Err(_) => {
                let _ = commands.send(Command::Lost { helper });
                return;
            }
        }
    }
}

/// One line of at most [`MOST_LOG_TEXT`] characters.
fn log_text(text: &str) -> String {
    text.chars()
        .take(MOST_LOG_TEXT)
        .map(|character| if character.is_control() { ' ' } else { character })
        .collect()
}

// ------------------------------------------------------------------------------------------------
// The browser thread.

enum Phase {
    /// Waits for its turn after a failure, or for the verdict on the engine. The status says
    /// `Starting`.
    Waiting,
    /// Opened in the helper. `DOMContentLoaded` has not come.
    Loading,
    /// On air.
    Live,
    /// Left the air. Only its close is left.
    Failed,
}

/// A reload that has not reached `DOMContentLoaded`.
struct ReloadWait {
    /// Documents up to this number are older than the reload.
    floor: u64,
    deadline: Instant,
}

struct Page {
    key: BrowserKey,
    handle: Arc<PageHandle>,
    phase: Phase,
    /// When `Waiting` ends.
    start_at: Instant,
    /// When `Loading` runs out.
    deadline: Instant,
    /// The helper this page is open in.
    helper: u64,
    consumers: usize,
    life: PageLife,
    reload: Option<ReloadWait>,
    /// The document is ready and the block stays until it painted, or until this time.
    painting: Option<Instant>,
    /// When `painting` is asked again, after a question that failed.
    paint_retry_at: Option<Instant>,
    /// The newest document seen.
    latest_navigation: u64,
    script: ScriptPing,
    /// The helper was told that the mix listens to this page.
    heard: bool,
}

struct Engine {
    settings: BrowserSettings,
    timing: Timing,
    commands: mpsc::Sender<Command>,
    helper: Option<Helper>,
    helpers: u64,
    /// Since when the helper has no page.
    idle_since: Option<Instant>,
    /// Whether [`Engine::warm_up`] had its turn.
    warmed_up: bool,
    pages: HashMap<PageId, Page>,
    waits: Waits<BrowserKey>,
}

fn run(settings: BrowserSettings, timing: Timing, commands: mpsc::Sender<Command>, receiver: &mpsc::Receiver<Command>) {
    let mut engine = Engine {
        settings,
        timing,
        commands,
        helper: None,
        helpers: 0,
        idle_since: None,
        warmed_up: false,
        pages: HashMap::new(),
        waits: Waits::default(),
    };
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.run(receiver)));
    if outcome.is_err() {
        tracing::error!("the browser thread failed; its pages fail and Bridge goes on");
        let why = failure(BROWSER_CRASHED, "the browser thread failed");
        for page in engine.pages.values() {
            page.handle.fail(&why);
        }
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(engine)));
        // Every page that arrives from now on fails.
        while let Ok(command) = receiver.recv() {
            match command {
                Command::Open { handle, .. } => {
                    handle.fail(&why);
                }
                Command::Shutdown => return,
                _ => {}
            }
        }
    }
}

impl Engine {
    fn run(&mut self, receiver: &mpsc::Receiver<Command>) {
        let mut next_tick = Instant::now();
        loop {
            let wait = next_tick.saturating_duration_since(Instant::now());
            match receiver.recv_timeout(wait) {
                Ok(Command::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Ok(command) => self.command(command),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            let now = Instant::now();
            if now >= next_tick {
                self.tick(now);
                next_tick = now + if self.pages.is_empty() { IDLE_TICK } else { TICK };
            }
        }
        for page in self.pages.values() {
            page.handle.close();
        }
        self.pages.clear();
        if let Some(mut helper) = self.helper.take() {
            let _ = helper.end(END_WAIT);
        }
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Open { id, key, handle } => self.open_page(id, key, handle),
            Command::Consumers { id, count } => self.consumers(id, count),
            Command::Close { id } => self.close_page(id),
            Command::Report { helper, report } => {
                // A late word of a helper that is gone means nothing.
                if self.helper.as_ref().is_some_and(|current| current.number == helper) {
                    self.report(report);
                }
            }
            Command::Lost { helper } => {
                if self.helper.as_ref().is_some_and(|current| current.number == helper) {
                    self.helper_lost("the browser process stopped");
                }
            }
            Command::Shutdown => {}
            #[cfg(test)]
            Command::Helper(reply) => {
                let _ = reply.send(self.helper.as_ref().map(|helper| helper.child.id()));
            }
            #[cfg(test)]
            Command::Panic => panic!("a fault on the browser thread, on purpose"),
        }
    }

    fn send(&self, order: &Order) {
        if let Some(helper) = &self.helper {
            helper.send(order);
        }
    }

    // ---- the helper

    /// The running helper, or a new one.
    fn helper(&mut self) -> Result<&Helper, LiveError> {
        if self.helper.is_none() {
            // Nothing of an earlier run stays, and nothing of a helper that crashed.
            if let Err(error) = prepare_data_folder(&self.settings.data_folder) {
                tracing::warn!(%error, "the browser data folder was not emptied");
                return Err(failure(PAGE_FAILED, "the browser data folder cannot be emptied"));
            }
            self.helpers += 1;
            let helper =
                Helper::start(&self.settings, self.timing.switches, self.helpers, &self.commands).map_err(|error| {
                    tracing::warn!(%error, "the browser helper did not start");
                    failure(PAGE_FAILED, format!("the browser helper did not start: {error}"))
                })?;
            self.helper = Some(helper);
        }
        self.idle_since = None;
        self.helper
            .as_ref()
            .ok_or_else(|| failure(PAGE_FAILED, "the browser helper is not there"))
    }

    /// Starts an engine that never ran here before the first page needs it: its first start can take
    /// many seconds ([`START_LIMIT`]). A page that opens meanwhile gets this helper, and without one it
    /// ends as after any page. A failure is only logged: the first page tries again and says why.
    fn warm_up(&mut self) {
        if self.warmed_up || !self.settings.verdict.is_good() {
            return;
        }
        self.warmed_up = true;
        if self.helper.is_none() && !self.ran_before() {
            tracing::info!("the browser engine is new here; it starts once before the first page");
            // `helper` logs what went wrong.
            let _ = self.helper();
        }
    }

    /// The file that names the engine that last became ready. It stands beside the data folder, which is
    /// emptied at every start.
    fn ran_file(&self) -> PathBuf {
        self.settings.data_folder.with_extension("engine")
    }

    fn ran_before(&self) -> bool {
        std::fs::read(self.ran_file()).is_ok_and(|engine| engine == self.settings.engine.get().as_os_str().as_bytes())
    }

    /// Writes down that this engine became ready here.
    fn remember_run(&self) {
        if !self.ran_before()
            && let Err(error) = std::fs::write(self.ran_file(), self.settings.engine.get().as_os_str().as_bytes())
        {
            tracing::debug!(%error, "the start of the browser engine was not written down");
        }
    }

    /// The helper is gone, or must go: every page it had fails, and the next page starts a new one.
    fn helper_lost(&mut self, why: &str) {
        let Some(mut helper) = self.helper.take() else {
            return;
        };
        let (number, ready) = (helper.number, helper.ready);
        match helper.end(Duration::ZERO) {
            Ok(status) => tracing::warn!(code = ?status.code(), signal = ?status.signal(), ready, "{why}"),
            Err(error) => tracing::warn!(%error, ready, "{why}"),
        }
        let error = if ready {
            failure(BROWSER_CRASHED, why)
        } else if self.settings.program.was_replaced() {
            failure(
                PAGE_FAILED,
                "the browser engine did not start; Bridge was updated, so restart it",
            )
        } else {
            failure(PAGE_FAILED, "the browser engine did not start")
        };
        let lost: Vec<PageId> = self
            .pages
            .iter()
            .filter(|(_, page)| page.helper == number)
            .map(|(&id, _)| id)
            .collect();
        for id in lost {
            self.fail_page(id, &error);
        }
    }

    /// Bridge moved to another engine: the helper of the old one ends, and its pages load in the new
    /// one. Their last picture stays until then.
    fn change_engine(&mut self, now: Instant) {
        let engine = self.settings.engine.get();
        let Some(mut helper) = self.helper.take_if(|helper| helper.engine != engine) else {
            return;
        };
        tracing::info!(
            pages = self.pages.len(),
            "the browser engine changes; its pages load again"
        );
        let _ = helper.end(END_WAIT);
        for page in self.pages.values_mut() {
            if page.helper != helper.number || matches!(page.phase, Phase::Failed) {
                continue;
            }
            page.handle.block(false);
            page.phase = Phase::Waiting;
            page.start_at = now;
            page.life = PageLife::new(&page.key);
            let _ = page.life.consumers(page.consumers, now);
            page.reload = None;
            page.painting = None;
            page.paint_retry_at = None;
            page.latest_navigation = 0;
            page.script = ScriptPing::new(now, self.timing.script_every, self.timing.script_limit);
        }
    }

    fn tick_helper(&mut self, now: Instant) {
        let Some(helper) = &mut self.helper else {
            return;
        };
        if !helper.ready {
            if now.duration_since(helper.started) >= self.timing.start_limit {
                self.helper_lost("the browser engine did not start in time");
            }
            return;
        }
        if now.duration_since(helper.answered) >= self.timing.silence_limit {
            tracing::error!("the browser process does not answer; its pages fail");
            self.helper_lost("the browser process does not answer");
            return;
        }
        if now.duration_since(helper.pinged) >= self.timing.ping_every {
            // Bridge itself may have stood still, with the computer asleep: silence counts from a
            // ping that was sent in time.
            if now.duration_since(helper.pinged) >= self.timing.silence_limit {
                helper.answered = now;
            }
            helper.pinged = now;
            helper.send(&Order::Ping);
        }
        if self.pages.is_empty() {
            let since = *self.idle_since.get_or_insert(now);
            if now.duration_since(since) >= self.timing.idle_helper
                && let Some(mut helper) = self.helper.take()
            {
                let _ = helper.end(END_WAIT);
                tracing::info!("the browser helper ended: no page needs it");
            }
        } else {
            self.idle_since = None;
        }
    }

    fn report(&mut self, report: Report) {
        let now = Instant::now();
        match report {
            Report::Ready => {
                if let Some(helper) = &mut self.helper {
                    helper.ready = true;
                    helper.answered = now;
                    let took = now.duration_since(helper.started);
                    tracing::info!(?took, "the browser engine is ready");
                }
                // The time of the pages that waited for it begins now.
                let deadline = now + self.timing.load_timeout;
                for page in self.pages.values_mut() {
                    if matches!(page.phase, Phase::Loading) {
                        page.deadline = deadline;
                    }
                }
                self.remember_run();
            }
            Report::StartFailed { why } => {
                tracing::warn!("the browser engine did not start: {why}");
                self.helper_lost("the browser engine did not start");
            }
            Report::Pong => {
                if let Some(helper) = &mut self.helper {
                    helper.answered = now;
                }
            }
            Report::Navigated { page, navigation } => {
                if let Some(page) = self.pages.get_mut(&page) {
                    page.latest_navigation = page.latest_navigation.max(navigation);
                }
            }
            Report::DomLoaded { page, navigation } => self.dom_loaded(page, navigation, now),
            Report::LoadFailed { page: id, why } => {
                let loading = self
                    .pages
                    .get(&id)
                    .is_some_and(|page| matches!(page.phase, Phase::Loading) || page.reload.is_some());
                let message = match why {
                    LoadFailure::Create => "the page could not be created",
                    LoadFailure::ErrorPage => "the browser shows an error page for this address",
                    LoadFailure::Blocked | LoadFailure::Network => "the page could not be loaded",
                };
                if loading || matches!(why, LoadFailure::Create | LoadFailure::ErrorPage) {
                    self.fail_page(id, &failure(PAGE_FAILED, message));
                }
            }
            Report::PageGone { page } => {
                self.fail_page(page, &failure(BROWSER_CRASHED, "the page's process stopped"));
            }
            Report::Answer { page, question, done } => {
                let Some(page) = self.pages.get_mut(&page) else {
                    return;
                };
                match question {
                    Question::Script => page.script.answered(now),
                    // `tick` lifts the block at this time.
                    Question::Painted if page.painting.is_some() && done => page.painting = Some(now + PAINT_SETTLE),
                    Question::Painted if page.painting.is_some() => page.paint_retry_at = Some(now + PAINT_RETRY),
                    Question::Painted => {}
                }
            }
            // The reader keeps these.
            Report::Frame { .. } | Report::Log { .. } => {}
        }
    }

    // ---- consumers and reloads

    fn consumers(&mut self, id: PageId, count: usize) {
        let now = Instant::now();
        let Some(page) = self.pages.get_mut(&id) else {
            return;
        };
        page.consumers = count;
        tracing::debug!(page = ?page.key, count, "consumers of a page changed");
        let reload = page.life.consumers(count, now);
        if page.life.hidden() && !page.handle.is_held() {
            // A document that arrived after the block of `consumers_changed` ended it.
            page.handle.block(true);
        }
        if let Some(kind) = reload {
            self.reload(id, kind);
        } else if count > 0
            && page.reload.is_none()
            && page.painting.is_none()
            && matches!(page.phase, Phase::Live)
            && page.handle.is_held()
        {
            // Back with nothing to reload: the block of `consumers_changed` ends. A reload under way,
            // or a page still loading its first document, lifts it itself.
            self.lift(id);
        }
    }

    /// Lets frames through, and asks for one: a page that stands still would send none. A hidden page
    /// stays dark: it reloads when it comes back.
    fn lift(&self, id: PageId) {
        if let Some(page) = self.pages.get(&id)
            && !page.life.hidden()
        {
            page.handle.lift();
            self.send(&Order::Repaint { page: id });
        }
    }

    /// Reloads a live page. Frames are blocked until the new document has painted; a return also
    /// clears the picture.
    fn reload(&mut self, id: PageId, kind: Reload) {
        let now = Instant::now();
        let Some(page) = self.pages.get_mut(&id) else {
            return;
        };
        if !matches!(page.phase, Phase::Live) || page.reload.is_some() {
            return;
        }
        page.handle.block(kind == Reload::OnReturn);
        // A question about the document before, or its time, must not lift the block of this reload.
        page.painting = None;
        page.paint_retry_at = None;
        page.reload = Some(ReloadWait {
            floor: page.latest_navigation,
            deadline: now + self.timing.load_timeout,
        });
        page.life.reload_started();
        tracing::debug!(page = ?page.key, ?kind, "a browser page reloads");
        let bypass_cache = page.key.bypass_cache;
        self.send(&Order::Reload { page: id, bypass_cache });
    }

    fn dom_loaded(&mut self, id: PageId, navigation: u64, now: Instant) {
        let Some(page) = self.pages.get_mut(&id) else {
            return;
        };
        page.latest_navigation = page.latest_navigation.max(navigation);
        match page.phase {
            Phase::Loading => {
                page.phase = Phase::Live;
                page.life.document_ready(now);
                page.script = ScriptPing::new(now, self.timing.script_every, self.timing.script_limit);
                self.waits.live(page.key.clone(), now);
                tracing::info!(page = ?page.key, "a browser page is captured");
                // The first picture of the engine is white, also of a page that is transparent.
                self.lift_when_painted(id, now);
            }
            Phase::Live => {
                // Only the document of the reload ends it: the old one is older than the floor.
                if page.reload.as_ref().is_some_and(|wait| navigation > wait.floor) {
                    page.reload = None;
                    page.life.document_ready(now);
                    tracing::debug!(page = ?page.key, "a reloaded page is ready");
                    // The engine hands over the old document until the new one painted.
                    self.lift_when_painted(id, now);
                }
            }
            Phase::Waiting | Phase::Failed => {}
        }
    }

    /// Lets frames through when the page says that it drew its document, or after [`PAINT_WAIT`].
    fn lift_when_painted(&mut self, id: PageId, now: Instant) {
        if let Some(page) = self.pages.get_mut(&id) {
            page.painting = Some(now + PAINT_WAIT);
            self.send(&Order::Ask {
                page: id,
                question: Question::Painted,
            });
        }
    }

    // ---- opening and closing

    fn open_page(&mut self, id: PageId, key: BrowserKey, handle: Arc<PageHandle>) {
        let now = Instant::now();
        // A page that failed lately waits before it opens again, and says `Starting` meanwhile.
        let turn = self.waits.due(&key, now);
        let start_at = turn.unwrap_or(now);
        tracing::info!(page = ?key, waits = turn.is_some(), "opening a browser page");
        self.pages.insert(
            id,
            Page {
                life: PageLife::new(&key),
                key,
                handle,
                phase: Phase::Waiting,
                start_at,
                deadline: start_at + self.timing.load_timeout,
                helper: 0,
                consumers: 0,
                reload: None,
                painting: None,
                paint_retry_at: None,
                latest_navigation: 0,
                script: ScriptPing::new(now, self.timing.script_every, self.timing.script_limit),
                heard: false,
            },
        );
        // Else `tick` starts it.
        if turn.is_none() && self.settings.verdict.is_good() {
            self.start_page(id, now);
        }
    }

    fn start_page(&mut self, id: PageId, now: Instant) {
        if let Err(error) = self.start_in_helper(id, now) {
            self.fail_page(id, &error);
        }
    }

    fn start_in_helper(&mut self, id: PageId, now: Instant) -> Result<(), LiveError> {
        let deadline = now + self.timing.load_timeout;
        let Some(page) = self.pages.get_mut(&id) else {
            return Ok(());
        };
        page.phase = Phase::Loading;
        page.deadline = deadline;
        let (handle, (width, height)) = (Arc::clone(&page.handle), (page.key.width, page.key.height));
        let url = page.key.url.as_str().to_owned();
        let no_memory = |error: io::Error| {
            tracing::warn!(%error, "no shared memory for a page");
            failure(PAGE_FAILED, "the page could not be set up")
        };
        let store = Arc::new(FrameStore::create(width, height).map_err(no_memory)?);
        let helper = self.helper()?;
        let number = helper.number;
        lock(&helper.stores).insert(id, (handle, Arc::clone(&store)));
        // A helper that starts reads its orders when the engine is ready.
        let sent = helper.channel.send(
            &Order::Open {
                page: id,
                url,
                width,
                height,
            },
            Some(store.as_fd()),
        );
        // Until the engine is ready its own limit counts, and `Report::Ready` sets the page's.
        let ready = helper.ready;
        if let Some(page) = self.pages.get_mut(&id) {
            page.helper = number;
            page.heard = false;
            if !ready {
                page.deadline = deadline + self.timing.start_limit;
            }
        }
        sent.map_err(|error| {
            tracing::warn!(%error, "the browser helper did not take a page");
            failure(BROWSER_CRASHED, "the browser process does not answer")
        })
    }

    /// Takes a page off the air, and out of the helper.
    fn fail_page(&mut self, id: PageId, error: &LiveError) {
        let Some(page) = self.pages.get_mut(&id) else {
            return;
        };
        if matches!(page.phase, Phase::Failed) {
            return;
        }
        page.phase = Phase::Failed;
        page.handle.fail(error);
        tracing::warn!(page = ?page.key, code = error.code, "{}", error.message);
        let wait = self.waits.failed(page.key.clone(), Instant::now());
        tracing::debug!(page = ?page.key, ?wait, "the page waits before it opens again");
        self.leave_helper(id);
    }

    fn close_page(&mut self, id: PageId) {
        if let Some(page) = self.pages.remove(&id) {
            page.handle.close();
            tracing::debug!(page = ?page.key, "a browser page is closed");
            self.leave_helper(id);
        }
    }

    fn leave_helper(&self, id: PageId) {
        if let Some(helper) = &self.helper
            && lock(&helper.stores).remove(&id).is_some()
        {
            helper.send(&Order::Close { page: id });
        }
    }

    // ---- ticks

    fn tick(&mut self, now: Instant) {
        self.change_engine(now);
        self.warm_up();
        self.tick_helper(now);
        let mut late = Vec::new();
        let mut start = Vec::new();
        let mut lift = Vec::new();
        let mut reloads = Vec::new();
        let mut ask = Vec::new();
        let mut listen = Vec::new();
        let verdict = self.settings.verdict.get();
        for (&id, page) in &mut self.pages {
            if matches!(page.phase, Phase::Loading | Phase::Live) {
                let heard = self.settings.sounds.page_target(&page.key).is_some();
                if std::mem::replace(&mut page.heard, heard) != heard {
                    listen.push(Order::Listen { page: id, on: heard });
                }
            }
            match page.phase {
                Phase::Waiting if now >= page.start_at => match &verdict {
                    Some(Ok(())) => start.push(id),
                    Some(Err(error)) => late.push((id, error.clone())),
                    None => {}
                },
                Phase::Loading if now >= page.deadline => {
                    late.push((id, failure(PAGE_FAILED, "the page did not finish loading in time")));
                }
                Phase::Live => {
                    page.handle.flush_preview();
                    if let Some(wait) = &page.reload {
                        if now >= wait.deadline {
                            late.push((id, failure(PAGE_FAILED, "the page did not finish reloading in time")));
                        }
                        // A question to a document that was replaced may never be answered.
                        page.script.answered(now);
                    } else if let Some(at) = page.painting {
                        page.script.answered(now);
                        if now >= at {
                            page.painting = None;
                            page.paint_retry_at = None;
                            lift.push(id);
                        } else if page.paint_retry_at.take_if(|at| now >= *at).is_some() {
                            ask.push((id, Question::Painted));
                        }
                    } else {
                        if let Some(kind) = page.life.tick(now) {
                            reloads.push((id, kind));
                        }
                        match page.script.tick(now, page.consumers) {
                            Some(Ping::Send) => ask.push((id, Question::Script)),
                            Some(Ping::Fail) => {
                                late.push((id, failure(BROWSER_CRASHED, "the page's script does not answer")));
                            }
                            None => {}
                        }
                    }
                }
                Phase::Waiting | Phase::Loading | Phase::Failed => {}
            }
        }
        for id in start {
            self.start_page(id, now);
        }
        for id in lift {
            self.lift(id);
        }
        for order in listen {
            self.send(&order);
        }
        for (id, question) in ask {
            self.send(&Order::Ask { page: id, question });
        }
        for (id, kind) in reloads {
            self.reload(id, kind);
        }
        for (id, error) in late {
            self.fail_page(id, &error);
        }
    }
}

/// What needs no engine. The rest is in `browser_tests.rs` and `browser_rules_tests.rs`.
#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::os::unix::fs::PermissionsExt;

    use super::super::browser_rig::{collect_log, log, wait};
    use super::*;
    use crate::live::LiveSource;

    /// A page of 4 by 2 pixels.
    fn page() -> (Arc<PageHandle>, LiveSource) {
        let (sink, source) = LiveSink::new();
        let handle = PageHandle::new(sink, any_key());
        handle.lift();
        (handle, source)
    }

    /// A picture that is being scaled for a preview must not hold up the renderer, and must not come
    /// out after the page was hidden.
    #[test]
    fn hiding_a_page_does_not_wait_for_a_preview() {
        let (handle, source) = page();
        let _watcher = source.lease_preview(4, 30);
        let blocks = handle.open_for().unwrap();
        // As if the scaling took long.
        let scaling = lock(&handle.preview);
        let publishing = {
            let handle = Arc::clone(&handle);
            std::thread::spawn(move || handle.publish(blocks, 1, vec![9; 32]))
        };
        assert!(wait(Duration::from_secs(5), || source.frames.borrow().is_some()));
        let began = Instant::now();
        handle.block(true);
        assert!(began.elapsed() < Duration::from_millis(100), "{:?}", began.elapsed());
        assert!(source.frames.borrow().is_none());
        drop(scaling);
        publishing.join().unwrap();
        assert!(source.latest_preview().is_none(), "a preview of a hidden page");

        handle.lift();
        handle.publish(handle.open_for().unwrap(), 2, vec![9; 32]);
        assert!(source.latest_preview().is_some());
    }

    #[test]
    fn a_helper_cannot_fill_the_log_or_send_a_slot_it_does_not_have() {
        collect_log();
        let (ours, theirs) = Channel::pair().unwrap();
        let (handle, source) = page();
        let store = Arc::new(FrameStore::create(4, 2).unwrap());
        let stores: Stores = Arc::new(Mutex::new(HashMap::from([(1, (handle, store))])));
        let (commands, received) = mpsc::channel();
        let reader = std::thread::spawn(move || read_reports(1, &ours, &stores, VisualSounds::default(), &commands));

        for number in 0..1000 {
            let text = format!("line {number}\nsecond {}", "x".repeat(2000));
            theirs
                .send_waiting(&Report::Log {
                    level: Level::Info,
                    text,
                })
                .unwrap();
        }
        // The releases are not read, so after a while they do not arrive, and the slot stays taken.
        let first = SEQUENCE.load(Ordering::Relaxed);
        for _ in 0..5000 {
            theirs.send_waiting(&Report::Frame { page: 1, slot: 0 }).unwrap();
        }
        theirs.send_waiting(&Report::Pong).unwrap();
        assert!(matches!(
            received.recv_timeout(Duration::from_secs(20)),
            Ok(Command::Report {
                report: Report::Pong,
                ..
            })
        ));
        let shown = SEQUENCE.load(Ordering::Relaxed) - first;
        assert!(shown > 0 && source.frames.borrow().is_some());
        assert!(shown < 4000, "{shown} pictures of a slot the helper did not get back");
        drop(theirs);
        reader.join().unwrap();

        let log = log();
        assert_eq!(log.matches("browser: line").count(), MOST_LOG_LINES);
        assert_eq!(log.matches("writes too much").count(), 1);
        assert!(log.lines().all(|line| line.len() < MOST_LOG_TEXT + 200));
        assert!(
            !log.lines().any(|line| line.starts_with("second")),
            "a line of the helper's own"
        );
    }

    /// Sound passes the gate of the pictures: none of a page that is hidden, reloads or has failed.
    #[test]
    fn a_page_off_the_air_is_not_heard() {
        let (ours, theirs) = Channel::pair().unwrap();
        let (handle, _source) = page();
        let store = Arc::new(FrameStore::create(4, 2).unwrap());
        let stores: Stores = Arc::new(Mutex::new(HashMap::from([(1, (Arc::clone(&handle), store))])));
        let sounds = VisualSounds::default();
        let (sink, live) = crate::AudioSink::new();
        let _attachment = sounds.attach(crate::SessionKey::Browser(any_key()), sink);
        let (commands, received) = mpsc::channel();
        let reader = std::thread::spawn(move || read_reports(1, &ours, &stores, sounds, &commands));
        let play = || {
            let sound = bridge_pages::wire::Sound {
                page: 1,
                played_ns: monotonic_ns(),
                samples: vec![0.5; 960],
            };
            theirs.send_sound(&sound).unwrap();
            // Of a page nobody opened.
            theirs
                .send_sound(&bridge_pages::wire::Sound { page: 9, ..sound })
                .unwrap();
            theirs.send_waiting(&Report::Pong).unwrap();
            received.recv_timeout(Duration::from_secs(20)).unwrap();
        };
        play();
        let heard = live.take_reader().unwrap();
        assert_eq!(heard.available_frames(), 480);
        handle.block(false);
        play();
        assert_eq!(heard.available_frames(), 480, "a page that reloads");
        handle.lift();
        play();
        assert_eq!(heard.available_frames(), 960);
        handle.fail(&failure(PAGE_FAILED, "gone"));
        play();
        assert_eq!(heard.available_frames(), 960, "a page that failed");
        drop(theirs);
        reader.join().unwrap();
    }

    fn any_key() -> BrowserKey {
        BrowserKey {
            url: crate::check_address("http://127.0.0.1:2/", 1).unwrap(),
            width: 4,
            height: 2,
            refresh_on_activate: false,
            interval_ms: None,
            bypass_cache: false,
        }
    }

    /// The check of the engine runs beside the start of Bridge.
    #[test]
    fn a_page_waits_for_the_verdict_on_the_engine_and_gives_its_reason() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join(ENGINE_LIBRARY), "").unwrap();
        let verdict = EngineVerdict::default();
        let settings = BrowserSettings {
            program: crate::HelperProgram::open("/bin/false").unwrap(),
            engine: EngineFolder::new(folder.path()),
            verdict: verdict.clone(),
            data_folder: folder.path().join("data"),
            bridge_port: 1,
            sounds: VisualSounds::default(),
        };
        let host = BrowserHost::start(settings, Timing::default()).unwrap();
        let key = any_key();
        let (sink, source) = LiveSink::new();
        let _page = host.open(&key, sink).unwrap();
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(*source.status.borrow(), LiveStatus::Starting);
        assert_eq!(host.helper(), None);

        verdict.fails("a library is missing");
        let why = failure(UNSUPPORTED, "a library is missing");
        assert!(wait(Duration::from_secs(5), || {
            *source.status.borrow() == LiveStatus::Failed(why.clone())
        }));
        assert_eq!(host.open(&key, LiveSink::new().0).err(), Some(why));
        assert_eq!(host.helper(), None);
        // The package was repaired: the next try opens the page.
        verdict.runs();
        assert!(host.open(&key, LiveSink::new().0).is_ok());
    }

    /// A browser thread whose helper is a script: it runs `script` and then waits. `$READY` there is the
    /// word that the engine runs.
    fn scripted(script: &str, timing: Timing) -> (tempfile::TempDir, BrowserHost) {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join(ENGINE_LIBRARY), "").unwrap();
        let ready = serde_json::to_string(&Report::Ready).unwrap();
        let helper = folder.path().join("helper");
        let script = format!("#!/bin/sh\nREADY='{ready}'\n{script}\nexec sleep 60\n");
        std::fs::write(&helper, script).unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        let verdict = EngineVerdict::default();
        verdict.runs();
        let settings = BrowserSettings {
            program: crate::HelperProgram::open_script(&helper).unwrap(),
            engine: EngineFolder::new(folder.path()),
            verdict,
            data_folder: folder.path().join("data"),
            bridge_port: 1,
            sounds: VisualSounds::default(),
        };
        let host = BrowserHost::start(settings, timing).unwrap();
        (folder, host)
    }

    /// Opens a page and says after how long it failed, and why.
    fn time_to_fail(host: &BrowserHost) -> (Duration, LiveError) {
        let (sink, source) = LiveSink::new();
        let began = Instant::now();
        let _page = host.open(&any_key(), sink).unwrap();
        let failed = || match &*source.status.borrow() {
            LiveStatus::Failed(error) => Some(error.clone()),
            _ => None,
        };
        assert!(wait(Duration::from_secs(20), || failed().is_some()));
        (began.elapsed(), failed().unwrap())
    }

    /// The first start of the engine on a computer with many fonts takes longer than a page may.
    #[test]
    fn a_slow_start_of_the_engine_does_not_count_as_the_time_of_a_page() {
        let timing = Timing {
            start_limit: Duration::from_secs(15),
            load_timeout: Duration::from_millis(500),
            ..Timing::default()
        };
        let (_folder, host) = scripted("sleep 2\nprintf %s \"$READY\" >&0", timing);
        let (after, error) = time_to_fail(&host);
        assert_eq!(error.message, "the page did not finish loading in time");
        // The helper may have started a moment before the page.
        assert!(after >= Duration::from_millis(2300), "{after:?}");
    }

    #[test]
    fn an_engine_that_never_starts_is_ended_and_one_that_stops_is_noticed_at_once() {
        let timing = Timing {
            start_limit: Duration::from_millis(700),
            ..Timing::default()
        };
        let (_folder, host) = scripted("", timing);
        let (after, error) = time_to_fail(&host);
        assert_eq!(error.message, "the browser engine did not start");
        assert!(after < Duration::from_secs(10), "{after:?}");

        let (_folder, host) = scripted("exit 1", Timing::default());
        let (after, error) = time_to_fail(&host);
        assert_eq!(error.message, "the browser engine did not start");
        assert!(after < Duration::from_secs(10), "{after:?}");
    }

    /// The first start happens before a page needs it, and once for each engine.
    #[test]
    fn a_new_engine_starts_once_before_the_first_page() {
        let timing = Timing {
            idle_helper: Duration::from_millis(500),
            ..Timing::default()
        };
        let (folder, host) = scripted("printf %s \"$READY\" >&0", timing);
        let (settings, ran) = (host.settings.clone(), folder.path().join("data.engine"));
        assert!(wait(Duration::from_secs(10), || ran.exists()), "it did not start");
        assert!(
            wait(Duration::from_secs(10), || host.helper().is_none()),
            "no page needs it"
        );
        drop(host);

        let data = settings.data_folder.clone();
        std::fs::remove_dir_all(&data).unwrap();
        let host = BrowserHost::start(settings.clone(), timing).unwrap();
        std::thread::sleep(Duration::from_millis(1000));
        assert!(!data.exists(), "an engine that ran here started again without a page");
        drop(host);

        std::fs::write(&ran, "another version").unwrap();
        let _host = BrowserHost::start(settings, timing).unwrap();
        assert!(
            wait(Duration::from_secs(10), || data.exists()),
            "a new version did not start"
        );
    }

    /// Bridge moves to another version while a page is open.
    #[test]
    fn a_new_folder_moves_the_pages_to_a_new_helper() {
        let (_folder, host) = scripted("printf %s \"$READY\" >&0", Timing::default());
        let (sink, source) = LiveSink::new();
        let _page = host.open(&any_key(), sink).unwrap();
        assert!(wait(Duration::from_secs(10), || host.helper().is_some()));
        let first = host.helper();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(host.helper(), first, "the same engine keeps its helper");

        let other = tempfile::tempdir().unwrap();
        std::fs::write(other.path().join(ENGINE_LIBRARY), "").unwrap();
        host.settings.engine.set(other.path());
        assert!(wait(Duration::from_secs(10), || {
            host.helper().is_some_and(|helper| Some(helper) != first)
        }));
        assert!(matches!(*source.status.borrow(), LiveStatus::Starting));
    }

    #[test]
    fn a_trial_says_whether_an_engine_becomes_ready() {
        let timing = Timing {
            start_limit: Duration::from_millis(1500),
            ..Timing::default()
        };
        let answers = |script: &str| {
            let script = format!("[ \"$1\" = --check ] && exit 0\n{script}");
            let (folder, host) = scripted(&script, timing);
            let result = try_engine_in(&host.settings, folder.path(), timing.start_limit);
            assert!(!folder.path().join("data-trial").exists(), "the trial leaves nothing");
            result.map_err(|error| error.message)
        };
        assert_eq!(answers("printf %s \"$READY\" >&0"), Ok(()));
        let failed = answers("exit 1").unwrap_err();
        assert!(failed.contains("stopped"), "{failed}");
        let failed = answers("").unwrap_err();
        assert!(failed.contains("in time"), "{failed}");
    }

    #[test]
    fn a_check_that_hangs_is_ended() {
        let shell = |script: &str| {
            let mut program = Program::new("/bin/sh");
            program.args(["-c", script]);
            program
        };
        let ended = output_in_time(shell("echo why >&2; exit 3"), Duration::from_secs(20)).unwrap();
        assert_eq!(ended.status.code(), Some(3));
        assert_eq!(ended.stderr, b"why\n");
        let began = Instant::now();
        let error = output_in_time(shell("exec sleep 30"), Duration::from_millis(200)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(began.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn the_helper_gets_the_proxy_and_not_the_desktop() {
        let environment = environment_of(Path::new("/engine"), |name| Some(format!("own {name}").into()));
        let value = |name: &str| {
            let mut found = environment.iter().filter(|(key, _)| key == name);
            let value = found.next().map(|(_, value)| value.to_string_lossy().into_owned());
            assert!(found.next().is_none(), "{name} twice");
            value
        };
        for name in ["http_proxy", "https_proxy", "all_proxy", "no_proxy"] {
            for name in [name.to_owned(), name.to_uppercase()] {
                assert_eq!(value(&name), Some(format!("own {name}")));
            }
        }
        assert_eq!(value("LD_LIBRARY_PATH").as_deref(), Some("/engine"));
        assert_eq!(
            value("DBUS_SESSION_BUS_ADDRESS").as_deref(),
            Some("unix:path=/dev/null")
        );
        for name in ["DISPLAY", "WAYLAND_DISPLAY", "XDG_RUNTIME_DIR", "PULSE_SERVER"] {
            assert_eq!(value(name), None);
        }
    }
}
