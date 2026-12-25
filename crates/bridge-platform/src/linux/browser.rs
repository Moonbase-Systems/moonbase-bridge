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
//! **A page that fails** leaves the air under the lock of its gate, which publishing takes too: no
//! new frames, no picture, then `Failed`, once. No late frame can bring it back.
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
//! The address of a page never reaches a log or an error: only scheme and host do.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command as Program, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bridge_contract::source_error_code::UNSUPPORTED;
use bridge_pages::frames::FrameStore;
use bridge_pages::wire::{Channel, Level, LoadFailure, Order, PageId, Question, Report};
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions};

use crate::browser::{BROWSER_CRASHED, BrowserKey, BrowserSettings, PAGE_FAILED};
use crate::browser_data::prepare_data_folder;
use crate::browser_life::{PageLife, Ping, Reload, ScriptPing, Waits};
use crate::clock::MediaClock;
use crate::frame::VideoFrame;
use crate::live::{CapturePath, CpuReason, LiveError, LiveSink, LiveStatus};
use crate::manager::Session;
use crate::preview::CpuPreview;

/// The library of the engine, in its folder.
const ENGINE_LIBRARY: &str = "libcef.so";

/// How long a page may take, from its opening until `DOMContentLoaded`, before it fails with
/// `page_failed`. The start of the helper counts too. A reload has the same time.
const LOAD_TIMEOUT: Duration = Duration::from_secs(20);
/// How often the thread looks at its pages while some are open, and while none is.
const TICK: Duration = Duration::from_millis(20);
const IDLE_TICK: Duration = Duration::from_millis(250);
/// How often the helper is pinged, and how long silence may last.
const PING_EVERY: Duration = Duration::from_secs(2);
const SILENCE_LIMIT: Duration = Duration::from_secs(10);
/// How often a page with consumers is asked to run a script, and how long it may not answer.
const SCRIPT_EVERY: Duration = Duration::from_secs(3);
const SCRIPT_LIMIT: Duration = Duration::from_secs(10);
/// How long the block stays after `DOMContentLoaded` of a reload, when the page does not say that it
/// painted.
const PAINT_WAIT: Duration = Duration::from_secs(5);
/// A question that failed (the document was replaced) is asked again after this.
const PAINT_RETRY: Duration = Duration::from_millis(50);
/// How long the block stays after the page said it drew two frames: its process has drawn them, but
/// the engine can still hand over the old document for a frame.
const PAINT_SETTLE: Duration = Duration::from_millis(100);
/// A helper without pages ends after this: it holds a few hundred megabytes.
const IDLE_HELPER: Duration = Duration::from_secs(30);
/// How long a helper that was asked to end may take.
const END_WAIT: Duration = Duration::from_secs(2);

/// Counts the frames of all pages, so a session that takes over never repeats one.
static SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// What a test can change.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Timing {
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

// ------------------------------------------------------------------------------------------------
// The picture of a page.

/// What every thread that touches a page shares with it.
struct PageHandle {
    sink: LiveSink,
    size: (u32, u32),
    gate: Mutex<Gate>,
}

/// Whether frames of the page go on air. Publishing holds the lock, so a change is exact.
struct Gate {
    /// For good: the page failed or was closed.
    gone: bool,
    /// Until [`PageHandle::lift`].
    held: bool,
    /// Counts the blocks. A picture that was being copied when one began belongs to the past.
    blocks: u64,
    failed: bool,
    preview: CpuPreview,
}

impl PageHandle {
    /// Held until the first document is there.
    fn new(sink: LiveSink, size: (u32, u32)) -> Arc<Self> {
        Arc::new(Self {
            sink,
            size,
            gate: Mutex::new(Gate {
                gone: false,
                held: true,
                blocks: 0,
                failed: false,
                preview: CpuPreview::default(),
            }),
        })
    }

    /// The number of the block a picture must be published under, or `None` when it would be dropped.
    fn open_for(&self) -> Option<u64> {
        let gate = lock(&self.gate);
        (!gate.gone && !gate.held).then_some(gate.blocks)
    }

    fn publish(&self, blocks: u64, captured_ns: u64, picture: Vec<u8>) {
        let mut gate = lock(&self.gate);
        if gate.gone || gate.held || gate.blocks != blocks {
            return;
        }
        let (width, height) = self.size;
        let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let frame = VideoFrame::bgra(seq, captured_ns, width, height, width as usize * 4, picture);
        gate.preview.offer(&self.sink, &frame);
        self.sink.publish(frame);
    }

    /// Makes the preview picture a page that stands still owes.
    fn flush_preview(&self) {
        let mut gate = lock(&self.gate);
        if !gate.gone
            && !gate.held
            && let Some(frame) = self.sink.frame()
        {
            gate.preview.offer(&self.sink, &frame);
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
    /// Starts the thread. The helper starts with the first page.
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
        if !self.settings.engine.join(ENGINE_LIBRARY).is_file() {
            return Err(failure(UNSUPPORTED, "the browser engine is not downloaded"));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        sink.set_path(CapturePath::Cpu(CpuReason::GpuPathDisabled));
        sink.set_status(LiveStatus::Starting);
        let handle = PageHandle::new(sink, (key.width, key.height));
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
    const KEPT: [&str; 20] = [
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
        "MOONBASE_BROWSER_LOG",
    ];
    let mut kept: Vec<(OsString, OsString)> = KEPT
        .iter()
        .filter_map(|name| Some((OsString::from(name), std::env::var_os(name)?)))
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
    if !settings.engine.join(ENGINE_LIBRARY).is_file() {
        return unsupported("the browser engine is not downloaded".to_owned());
    }
    let output = Program::new(&settings.program)
        .arg("--check")
        .env_clear()
        .envs(environment(&settings.engine))
        .stdin(Stdio::null())
        .output();
    match output {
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
        let child = Program::new(&settings.program)
            .env_clear()
            .envs(environment(&settings.engine))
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
        helper.reader = Some(
            std::thread::Builder::new()
                .name("browser-frames".to_owned())
                .spawn(move || read_reports(number, &channel, &stores, &commands))?,
        );
        helper.channel.send(
            &Order::Start {
                engine: settings.engine.clone(),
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
fn read_reports(helper: u64, channel: &Channel, stores: &Stores, commands: &mpsc::Sender<Command>) {
    loop {
        match channel.receive::<Report>() {
            Ok(Some((Report::Frame { page, slot }, _))) => {
                let captured_ns = MediaClock::now_ns();
                let entry = lock(stores).get(&page).cloned();
                let Some((handle, store)) = entry else {
                    continue;
                };
                if let Some(blocks) = handle.open_for()
                    && let Ok(picture) = store.read(slot)
                {
                    handle.publish(blocks, captured_ns, picture);
                }
                let _ = channel.send(&Order::Release { page, slot }, None);
            }
            Ok(Some((Report::Log { level, text }, _))) => match level {
                Level::Warn => tracing::warn!("browser: {text}"),
                Level::Info => tracing::info!("browser: {text}"),
                Level::Debug => tracing::debug!("browser: {text}"),
            },
            Ok(Some((report, _))) => {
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

// ------------------------------------------------------------------------------------------------
// The browser thread.

enum Phase {
    /// Failed before, so it waits for its turn. The status says `Starting`.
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
    /// The document of a reload is ready and the block stays until it painted, or until this time.
    painting: Option<Instant>,
    /// When `painting` is asked again, after a question that failed.
    paint_retry_at: Option<Instant>,
    /// The newest document seen.
    latest_navigation: u64,
    script: ScriptPing,
}

struct Engine {
    settings: BrowserSettings,
    timing: Timing,
    commands: mpsc::Sender<Command>,
    helper: Option<Helper>,
    helpers: u64,
    /// Since when the helper has no page.
    idle_since: Option<Instant>,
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

    fn tick_helper(&mut self, now: Instant) {
        let Some(helper) = &mut self.helper else {
            return;
        };
        if !helper.ready {
            if now.duration_since(helper.started) >= self.timing.load_timeout {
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
        if let Some(kind) = page.life.consumers(count, now) {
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

    /// Lets frames through, and asks for one: a page that stands still would send none.
    fn lift(&self, id: PageId) {
        if let Some(page) = self.pages.get(&id) {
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
                self.lift(id);
            }
            Phase::Live => {
                // Only the document of the reload ends it: the old one is older than the floor.
                if page.reload.as_ref().is_some_and(|wait| navigation > wait.floor) {
                    page.reload = None;
                    page.life.document_ready(now);
                    // The engine hands over the old document until the new one painted.
                    page.painting = Some(now + PAINT_WAIT);
                    tracing::debug!(page = ?page.key, "a reloaded page is ready");
                    self.send(&Order::Ask {
                        page: id,
                        question: Question::Painted,
                    });
                }
            }
            Phase::Waiting | Phase::Failed => {}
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
            },
        );
        if turn.is_none() {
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
        let (handle, (width, height)) = (Arc::clone(&page.handle), page.handle.size);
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
        if let Some(page) = self.pages.get_mut(&id) {
            page.helper = number;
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
        self.tick_helper(now);
        let mut late = Vec::new();
        let mut start = Vec::new();
        let mut lift = Vec::new();
        let mut reloads = Vec::new();
        let mut ask = Vec::new();
        for (&id, page) in &mut self.pages {
            match page.phase {
                Phase::Waiting if now >= page.start_at => start.push(id),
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
            // A page that must not show its old picture stays dark while nobody shows it.
            if self
                .pages
                .get(&id)
                .is_some_and(|page| page.consumers > 0 || !page.key.refresh_on_activate)
            {
                self.lift(id);
            }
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
