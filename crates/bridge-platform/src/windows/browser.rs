//! Web pages as sources: `WebView2` drawn into a `Windows.UI.Composition` visual that is never shown,
//! and captured with the same code as a display (`capture::start_gated`).
//!
//! **One thread, and nobody waits for it.** All browser objects live on the STA thread `browser`
//! (message loop, dispatcher queue, compositor, one environment, one top level window that is never
//! shown). [`BrowserHost::open`], [`Session::consumers_changed`] and dropping a session only post a
//! command and return: they run under the manager lock or on the render thread. Only the end of
//! the host waits, for two seconds at most.
//!
//! **A page that fails** leaves the air in one order: block new frames, close the capture, take the
//! copier's lock once so no frame is in flight, clear the frame, set `Failed`. A late frame would
//! otherwise put the dead page back on air. The steps that need no `WebView2` object are
//! [`PageHandle::fail`], so the watch thread can take a page off the air when the browser thread
//! does not answer, and `Failed` is published once.
//!
//! **A page that reloads** (back on screen with `refreshOnActivate`, or `intervalMs`) blocks frames
//! first (`hold`), reloads, and lets frames through when the new document has drawn two frames: right
//! after `DOMContentLoaded` of the new navigation the browser still shows the old document. Frames
//! captured before the block ended are dropped even when they arrive later. A page that must not show
//! its old picture is cleared as well: directly in [`Session::consumers_changed`] when the last
//! consumer leaves, because the next tick of the renderer would take the old frame before a command
//! reached this thread, and again here after the copier's lock.
//!
//! **A page that stands still** sends no frames. Cases that need one anyway, and the thread asks for
//! it by nudging the opacity of the root visual (0.99, then back): the copier dropped the last
//! frame because the renderer held every slot, the renderer gave up the shared texture (which the
//! copier only learns from the next frame), and the block was lifted. The page paints a little
//! after `DOMContentLoaded`, so a series of nudges follows each lift: the painted page always
//! arrives in the end.
//!
//! **Failures:** a page that failed waits before it opens again (2 s, doubling to 60 s, per key),
//! and says `Starting` meanwhile. A lost browser process fails every page of its environment and
//! the next page makes a new one; an event of an older environment does not drop the newer. A panic
//! on this thread fails all pages and not Bridge. A watch thread pings this thread, and when it
//! is silent for too long it fails all pages and ends the browser process. A page whose script
//! never returns is found by a script that gets no answer.
//!
//! The address of a page never reaches a log or an error: only scheme and host do.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_COLOR, COREWEBVIEW2_PROCESS_FAILED_KIND, COREWEBVIEW2_WEB_ERROR_STATUS,
    CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2, ICoreWebView2_2, ICoreWebView2_8,
    ICoreWebView2CompositionController, ICoreWebView2Controller, ICoreWebView2Controller2, ICoreWebView2Controller3,
    ICoreWebView2Environment,
};
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, ContentLoadingEventHandler,
    CreateCoreWebView2CompositionControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    DOMContentLoadedEventHandler, ExecuteScriptCompletedHandler, NavigationCompletedEventHandler,
    NavigationStartingEventHandler, ProcessFailedEventHandler,
};
use windows::Graphics::Capture::GraphicsCaptureItem;
use windows::System::DispatcherQueueController;
use windows::UI::Composition::{Compositor, ContainerVisual, Visual};
use windows::Win32::Foundation::{CloseHandle, E_POINTER, HANDLE, HWND, RECT};
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::Threading::{GetCurrentThreadId, OpenProcess, PROCESS_TERMINATE, TerminateProcess};
use windows::Win32::System::WinRT::{
    CreateDispatcherQueueController, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT, DispatcherQueueOptions,
    RO_INIT_SINGLETHREADED, RoInitialize,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE,
    PeekMessageW, PostThreadMessageW, QS_ALLINPUT, TranslateMessage, WM_APP, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_OVERLAPPEDWINDOW,
};
use windows::core::{BOOL, HSTRING, Interface, PCWSTR};
use windows_numerics::Vector2;

use super::browser_guard::{self, Rules};
use super::capture::{FrameGate, Quiescer, Running, failure, start_gated};
use crate::browser::{BROWSER_CRASHED, BrowserKey, BrowserSettings, PAGE_FAILED, process_failure};
use crate::browser_data::prepare_data_folder;
use crate::browser_life::{Epoch, PageLife, Ping, Reload, ScriptPing, Waits};
use crate::frame::GpuShare;
use crate::live::{CapturePath, CpuReason, LiveError, LiveSink, LiveStatus};
use crate::manager::Session;

/// What `WebView2` is started with: pages play without a gesture. They are muted anyway.
const BROWSER_ARGUMENTS: &str = "--autoplay-policy=no-user-gesture-required";

/// How long a page may take, from its opening until `DOMContentLoaded`, before it fails with
/// `page_failed`. A browser that never makes the environment or the controller counts too. A reload
/// has the same time.
pub(crate) const LOAD_TIMEOUT: Duration = Duration::from_secs(20);

/// How often the thread looks at its pages while some are open, and while none is.
const TICK: Duration = Duration::from_millis(10);
const IDLE_TICK: Duration = Duration::from_millis(250);

/// A page without a picture this long after its capture started is nudged.
const FIRST_FRAME_WAIT: Duration = Duration::from_millis(300);
/// Nudges of one page are at least this far apart, and the root stays dimmed this long.
const NUDGE_EVERY: Duration = Duration::from_millis(100);
const NUDGE_HOLD: Duration = Duration::from_millis(30);
/// The opacity of a nudge: a change the compositor draws, and no one sees (trial P6).
const NUDGE_OPACITY: f32 = 0.99;
/// Nudges after a page became ready or a block was lifted, counted from then: the page paints a
/// little after `DOMContentLoaded`, and a page that stands still sends no frame for it.
const SETTLE: [Duration; 5] = [
    Duration::ZERO,
    Duration::from_millis(150),
    Duration::from_millis(400),
    Duration::from_millis(1000),
    Duration::from_millis(2500),
];

/// How long the end of the host waits for the thread.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(2);

/// How often the watch thread pings the browser thread, and how long silence may last.
const PING_EVERY: Duration = Duration::from_secs(2);
const SILENCE_LIMIT: Duration = Duration::from_secs(10);
/// How long the start of a capture may keep the thread from answering. Its Direct3D device is the
/// first of the process when nothing else holds the graphics adapter open, and the driver can take
/// seconds for that on a busy PC. A call that never returns is still found, after this.
const LONG_CALL_LIMIT: Duration = Duration::from_secs(60);
/// How often a page with consumers is asked to run a script, and how long it may not answer.
const SCRIPT_EVERY: Duration = Duration::from_secs(3);
const SCRIPT_LIMIT: Duration = Duration::from_secs(10);

/// What a test can change.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Timing {
    /// See [`LOAD_TIMEOUT`].
    pub(crate) load_timeout: Duration,
    /// See [`PING_EVERY`].
    pub(crate) ping_every: Duration,
    /// See [`SILENCE_LIMIT`].
    pub(crate) silence_limit: Duration,
    /// See [`LONG_CALL_LIMIT`].
    pub(crate) long_call_limit: Duration,
    /// See [`SCRIPT_EVERY`].
    pub(crate) script_every: Duration,
    /// See [`SCRIPT_LIMIT`].
    pub(crate) script_limit: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            load_timeout: LOAD_TIMEOUT,
            ping_every: PING_EVERY,
            silence_limit: SILENCE_LIMIT,
            long_call_limit: LONG_CALL_LIMIT,
            script_every: SCRIPT_EVERY,
            script_limit: SCRIPT_LIMIT,
        }
    }
}

/// What every thread that touches a page shares with it.
pub(crate) struct PageHandle {
    sink: LiveSink,
    /// Blocks every frame of the page for good once set. Shared with its capture.
    gone: Arc<AtomicBool>,
    /// Drops the frames of the page while set. Shared with its capture.
    hold: Arc<FrameGate>,
    /// Waits for the frame in flight, once the capture exists.
    quiescer: Mutex<Option<Quiescer>>,
    /// `Failed` was published.
    failed: AtomicBool,
}

impl PageHandle {
    fn new(sink: LiveSink) -> Arc<Self> {
        Arc::new(Self {
            sink,
            gone: Arc::new(AtomicBool::new(false)),
            hold: Arc::new(FrameGate::default()),
            quiescer: Mutex::new(None),
            failed: AtomicBool::new(false),
        })
    }

    /// Waits until no frame is being copied.
    fn quiesce(&self) {
        if let Some(quiescer) = self.quiescer.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            quiescer.wait();
        }
    }

    /// Blocks frames, clears the picture, and clears it again after the frame that was in flight.
    /// The page stays blocked until [`PageHandle::lift`].
    fn block_and_clear(&self) {
        self.hold.block();
        self.sink.clear_frame();
        self.quiesce();
        self.sink.clear_frame();
    }

    fn lift(&self) {
        self.hold.lift();
    }

    /// The last steps of a failure, from any thread: no new frames, none in flight, no picture, the
    /// reason. `false` when the page had failed already: it is said once.
    fn fail(&self, error: &LiveError) -> bool {
        if self.failed.swap(true, Ordering::AcqRel) {
            return false;
        }
        self.gone.store(true, Ordering::Release);
        self.quiesce();
        self.sink.clear_frame();
        self.sink.set_status(LiveStatus::Failed(error.clone()));
        true
    }

    fn is_failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }
}

/// The browser process, opened when its environment came up, so that it can be ended without a
/// search by process number.
struct BrowserProcess {
    epoch: u64,
    handle: HANDLE,
}

// SAFETY: a process handle may be used from any thread.
unsafe impl Send for BrowserProcess {}

impl Drop for BrowserProcess {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by this value and is closed once.
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

/// What the host, the browser thread and the watch thread share.
struct Shared {
    pages: Mutex<HashMap<u64, Arc<PageHandle>>>,
    started: Instant,
    /// When the browser thread answered last, in milliseconds after `started`.
    pong_ms: AtomicU64,
    /// The browser thread did not answer for too long. New pages fail at once.
    silent: AtomicBool,
    /// When the long call under way began, in milliseconds after `started`, plus one; 0 for none.
    long_call_ms: AtomicU64,
    process: Mutex<Option<BrowserProcess>>,
}

impl Shared {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            pages: Mutex::new(HashMap::new()),
            started: Instant::now(),
            pong_ms: AtomicU64::new(0),
            silent: AtomicBool::new(false),
            long_call_ms: AtomicU64::new(0),
            process: Mutex::new(None),
        })
    }

    fn pong(&self) {
        let ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.pong_ms.store(ms, Ordering::Release);
    }

    /// Runs a call that may take seconds on a busy PC. The watch thread does not count it as
    /// silence, up to the long call limit.
    fn long_call<T>(&self, call: impl FnOnce() -> T) -> T {
        self.pong();
        let ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.long_call_ms.store(ms.saturating_add(1), Ordering::Release);
        let result = call();
        self.long_call_ms.store(0, Ordering::Release);
        self.pong();
        result
    }

    /// How long the long call under way has run, if one is.
    fn long_call_running(&self) -> Option<Duration> {
        match self.long_call_ms.load(Ordering::Acquire) {
            0 => None,
            ms => Some(self.started.elapsed().saturating_sub(Duration::from_millis(ms - 1))),
        }
    }

    fn silence(&self) -> Duration {
        let last = Duration::from_millis(self.pong_ms.load(Ordering::Acquire));
        self.started.elapsed().saturating_sub(last)
    }

    /// Takes every page off the air, from any thread.
    fn fail_all(&self, error: &LiveError) {
        let handles: Vec<Arc<PageHandle>> = self
            .pages
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        for handle in handles {
            handle.fail(error);
        }
    }

    /// Ends the browser process of the environment in use.
    fn end_browser_process(&self) {
        if let Some(process) = self.process.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            // SAFETY: plain call on the handle of a process of our own environment.
            let _ = unsafe { TerminateProcess(process.handle, 1) };
        }
    }
}

/// The page a session shows, as the browser thread is told.
struct OpenPage {
    id: u64,
    key: BrowserKey,
    handle: Arc<PageHandle>,
    share: Option<Arc<GpuShare>>,
    no_share: CpuReason,
}

enum Command {
    Open(Box<OpenPage>),
    Consumers {
        id: u64,
        count: usize,
    },
    Close {
        id: u64,
    },
    /// From the watch thread: answer by [`Shared::pong`].
    Ping,
    Shutdown,
    /// The process ids of the page renderers, for tests.
    #[cfg(test)]
    Renderers(mpsc::Sender<Vec<u32>>),
    /// A fault on the browser thread, for tests.
    #[cfg(test)]
    Panic,
    /// A thread that does not answer, for tests.
    #[cfg(test)]
    Hang(Duration),
}

/// The way to the browser thread. Posting never waits.
#[derive(Clone)]
struct Link {
    commands: mpsc::Sender<Command>,
    thread_id: Arc<AtomicU32>,
}

impl Link {
    /// Whether the thread is still there to read it.
    fn post(&self, command: Command) -> bool {
        let sent = self.commands.send(command).is_ok();
        let thread = self.thread_id.load(Ordering::Acquire);
        if thread != 0 {
            // SAFETY: plain call. A thread without a queue, or one that ended, is an error that
            // does not matter: the thread also looks at its commands every tick.
            let _ = unsafe {
                PostThreadMessageW(
                    thread,
                    WM_APP,
                    windows::Win32::Foundation::WPARAM(0),
                    windows::Win32::Foundation::LPARAM(0),
                )
            };
        }
        sent
    }
}

/// The browser thread and the way to it.
pub(crate) struct BrowserHost {
    link: Link,
    shared: Arc<Shared>,
    thread: Mutex<Option<JoinHandle<()>>>,
    watcher: Mutex<Option<(mpsc::Sender<()>, JoinHandle<()>)>>,
    next_id: AtomicU64,
}

impl std::fmt::Debug for BrowserHost {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("BrowserHost").finish_non_exhaustive()
    }
}

impl BrowserHost {
    /// Starts the thread. The environment starts with the first page.
    pub(crate) fn start(settings: BrowserSettings, timing: Timing) -> std::io::Result<Self> {
        keep_com_loaded();
        let (commands, receiver) = mpsc::channel();
        let thread_id = Arc::new(AtomicU32::new(0));
        let link = Link {
            commands,
            thread_id: Arc::clone(&thread_id),
        };
        let shared = Shared::new();
        let engine_shared = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("browser".to_owned())
            .spawn(move || run(&settings, timing, &receiver, &thread_id, &engine_shared))?;
        let (stop, stopped) = mpsc::channel();
        let (watch_link, watch_shared) = (link.clone(), Arc::clone(&shared));
        let watcher = std::thread::Builder::new()
            .name("browser-watch".to_owned())
            .spawn(move || watch_thread(&watch_shared, &watch_link, timing, &stopped))?;
        Ok(Self {
            link,
            shared,
            thread: Mutex::new(Some(thread)),
            watcher: Mutex::new(Some((stop, watcher))),
            next_id: AtomicU64::new(1),
        })
    }

    /// Opens a page. The status is `Starting` and the call returns at once: the page is made on the
    /// browser thread, and its failures arrive as `Failed` on `sink`.
    pub(crate) fn open(
        &self,
        key: &BrowserKey,
        sink: LiveSink,
        share: Option<Arc<GpuShare>>,
        no_share: CpuReason,
    ) -> Result<Box<dyn Session>, LiveError> {
        key.check_size()?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let handle = PageHandle::new(sink);
        // Before the post: the thread may fail the page before this returns.
        handle.sink.set_status(LiveStatus::Starting);
        let session = Box::new(PageSession {
            id,
            link: self.link.clone(),
            shared: Arc::clone(&self.shared),
            handle: Arc::clone(&handle),
            refresh_on_activate: key.refresh_on_activate,
        });
        if self.shared.silent.load(Ordering::Acquire) {
            // Nobody reads the queue: the page is failed at once, and the manager tries again.
            handle.fail(&failure(BROWSER_CRASHED, "the browser thread does not answer"));
            return Ok(session);
        }
        self.shared
            .pages
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id, Arc::clone(&handle));
        let page = OpenPage {
            id,
            key: key.clone(),
            handle,
            share,
            no_share,
        };
        if !self.link.post(Command::Open(Box::new(page))) {
            return Err(failure(PAGE_FAILED, "the browser thread is not running"));
        }
        Ok(session)
    }

    /// The process ids of the page renderers of the environment.
    #[cfg(test)]
    pub(crate) fn renderers(&self) -> Vec<u32> {
        let (sender, receiver) = mpsc::channel();
        if !self.link.post(Command::Renderers(sender)) {
            return Vec::new();
        }
        receiver.recv_timeout(Duration::from_secs(5)).unwrap_or_default()
    }

    /// Makes the browser thread fail, or stop answering.
    #[cfg(test)]
    pub(crate) fn break_thread(&self, hang: Option<Duration>) {
        self.link.post(hang.map_or(Command::Panic, Command::Hang));
    }
}

impl Drop for BrowserHost {
    fn drop(&mut self) {
        if let Some((stop, watcher)) = self.watcher.lock().unwrap_or_else(PoisonError::into_inner).take() {
            drop(stop);
            let _ = watcher.join();
        }
        self.link.post(Command::Shutdown);
        let Some(thread) = self.thread.lock().unwrap_or_else(PoisonError::into_inner).take() else {
            return;
        };
        let end = Instant::now() + SHUTDOWN_WAIT;
        while !thread.is_finished() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        if thread.is_finished() {
            let _ = thread.join();
        } else {
            tracing::warn!("the browser thread did not end in time; Bridge leaves without it");
        }
    }
}

/// Keeps COM of the process up for good, once. `windows` caches agile activation factories
/// (`Compositor`, `GraphicsCaptureItem`) in statics; when the browser thread is the last COM
/// apartment of the process, its end unloads `dcomp.dll`, and the next host's `Compositor::new`
/// calls into the unloaded library (0xc0000005).
fn keep_com_loaded() {
    static KEEP: std::sync::Once = std::sync::Once::new();
    KEEP.call_once(|| {
        // SAFETY: plain call; the cookie is never given back, so the MTA stays for the process.
        if let Err(error) = unsafe { CoIncrementMTAUsage() } {
            tracing::warn!(%error, "COM is not kept loaded for the browser");
        }
    });
}

/// Pings the browser thread, and when it is silent for too long fails every page and ends the
/// browser process. It never touches a `WebView2` object.
fn watch_thread(shared: &Shared, link: &Link, timing: Timing, stopped: &mpsc::Receiver<()>) {
    loop {
        if !matches!(
            stopped.recv_timeout(timing.ping_every),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            return;
        }
        link.post(Command::Ping);
        // A known slow call is no silence, until it runs too long.
        if shared
            .long_call_running()
            .is_some_and(|running| running < timing.long_call_limit)
        {
            continue;
        }
        let silence = shared.silence();
        if silence >= timing.silence_limit {
            if !shared.silent.swap(true, Ordering::AcqRel) {
                tracing::error!(?silence, "the browser thread does not answer; its pages fail");
                shared.fail_all(&failure(BROWSER_CRASHED, "the browser thread does not answer"));
                shared.end_browser_process();
            }
        } else if shared.silent.swap(false, Ordering::AcqRel) {
            tracing::warn!("the browser thread answers again");
        }
    }
}

/// A page held by the manager. Dropping it blocks the page's frames at once and posts its close.
struct PageSession {
    id: u64,
    link: Link,
    shared: Arc<Shared>,
    handle: Arc<PageHandle>,
    refresh_on_activate: bool,
}

impl Session for PageSession {
    fn consumers_changed(&self, count: usize) {
        if count == 0 && self.refresh_on_activate && !self.handle.is_failed() {
            // The renderer takes the newest frame in the tick that follows, and a command to the
            // browser thread would come after it: the old picture goes away here, without a wait
            // for the browser thread. The thread does it once more after the copier's lock.
            self.handle.hold.block();
            self.handle.sink.clear_frame();
        }
        self.link.post(Command::Consumers { id: self.id, count });
    }
}

impl Drop for PageSession {
    fn drop(&mut self) {
        self.handle.gone.store(true, Ordering::Release);
        self.shared
            .pages
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.id);
        self.link.post(Command::Close { id: self.id });
    }
}

// ------------------------------------------------------------------------------------------------
// The browser thread.

/// What a handler saw. Handlers run on the browser thread while it pumps messages; they only
/// note it here, and the loop acts after the pump.
enum Event {
    Environment(windows::core::Result<ICoreWebView2Environment>),
    Controller {
        id: u64,
        result: windows::core::Result<ICoreWebView2CompositionController>,
    },
    ErrorPage {
        id: u64,
    },
    NavigationStarted {
        id: u64,
        navigation: u64,
    },
    DomLoaded {
        id: u64,
        navigation: u64,
    },
    NavigationFailed {
        id: u64,
    },
    ProcessFailed {
        id: u64,
        kind: i32,
        epoch: u64,
    },
    /// A script of the page's check ran, or could not.
    ScriptAnswered {
        id: u64,
    },
    /// The page of a reload drew two frames since its document was ready, or could not say.
    Painted {
        id: u64,
        /// The page said so. Otherwise the check failed and is made again.
        done: bool,
    },
}

type Events = Rc<RefCell<VecDeque<Event>>>;

enum EnvState {
    /// Not asked for yet, or lost with the browser process.
    None,
    Creating,
    Ready(ICoreWebView2Environment),
}

/// The `WebView2` objects of one page.
struct Controls {
    controller: ICoreWebView2Controller,
    webview: ICoreWebView2,
}

enum Phase {
    /// Failed before, so it waits for its turn. The status says `Starting`.
    Waiting,
    /// Waiting for the environment or the controller.
    Creating,
    /// Navigating. `DOMContentLoaded` has not come.
    Loading,
    /// Captured.
    Live,
    /// Left the air. Only its close is left.
    Failed,
}

/// How long the block stays after `DOMContentLoaded` of a reload, when the page does not say that it
/// painted.
const PAINT_WAIT: Duration = Duration::from_secs(5);
/// A check that failed (the script context was replaced) is made again after this.
const PAINT_RETRY: Duration = Duration::from_millis(50);
/// How long the block stays after the page said it drew two frames: the renderer has drawn them,
/// but the compositor can still show the old document for a frame.
const PAINT_SETTLE: Duration = Duration::from_millis(100);

/// A reload that has not reached `DOMContentLoaded`.
struct ReloadWait {
    /// Navigations up to this number are older than the reload.
    floor: u64,
    deadline: Instant,
}

struct Page {
    key: BrowserKey,
    handle: Arc<PageHandle>,
    share: Option<Arc<GpuShare>>,
    no_share: CpuReason,
    phase: Phase,
    /// When `Waiting` ends.
    start_at: Instant,
    /// When `Creating` and `Loading` run out, counted from the opening of the page.
    deadline: Instant,
    root: ContainerVisual,
    web_visual: ContainerVisual,
    controls: Option<Controls>,
    /// The environment the controller of this page came from.
    epoch: u64,
    capture: Option<Running>,
    captured_at: Option<Instant>,
    consumers: usize,
    life: PageLife,
    reload: Option<ReloadWait>,
    /// The document of a reload is ready and the block stays until it painted, or until this time.
    painting: Option<Instant>,
    /// When the check of `painting` is made again, after a failed one.
    paint_retry_at: Option<Instant>,
    /// The newest navigation number seen.
    latest_navigation: u64,
    script: ScriptPing,
    /// Forced frames still to come, after a lift.
    settle: VecDeque<Instant>,
    /// When the root goes back to full opacity, while a nudge is on.
    restore_at: Option<Instant>,
    last_nudge: Option<Instant>,
    live_since: Option<Instant>,
}

struct Engine {
    settings: BrowserSettings,
    timing: Timing,
    shared: Arc<Shared>,
    hwnd: HWND,
    compositor: Compositor,
    _dispatcher: DispatcherQueueController,
    env: EnvState,
    epoch: Epoch,
    /// The number of the environment in use.
    env_epoch: u64,
    waiting_for_env: Vec<u64>,
    pages: HashMap<u64, Page>,
    waits: Waits<BrowserKey>,
    events: Events,
}

fn run(
    settings: &BrowserSettings,
    timing: Timing,
    commands: &mpsc::Receiver<Command>,
    thread_id: &AtomicU32,
    shared: &Arc<Shared>,
) {
    shared.pong();
    match Engine::new(settings, timing, Arc::clone(shared)) {
        Ok(mut engine) => {
            // The queue exists from here on, so a post always reaches the thread.
            pump_messages();
            shared.pong();
            // SAFETY: plain call.
            thread_id.store(unsafe { GetCurrentThreadId() }, Ordering::Release);
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.run(commands)));
            if outcome.is_err() {
                tracing::error!("the browser thread failed; its pages fail and Bridge goes on");
                let why = failure(BROWSER_CRASHED, "the browser thread failed");
                shared.fail_all(&why);
                // What it holds may be in any state: let it go without letting a second fault out.
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(engine)));
                answer_failed(commands, shared, &why);
            }
        }
        Err(error) => {
            tracing::warn!(%error, "the browser thread could not start");
            let why = failure(PAGE_FAILED, format!("the browser engine could not start: {error}"));
            answer_failed(commands, shared, &why);
        }
    }
}

/// What the thread does when it cannot run pages: every page that arrives fails.
fn answer_failed(commands: &mpsc::Receiver<Command>, shared: &Shared, why: &LiveError) {
    while let Ok(command) = commands.recv() {
        match command {
            Command::Open(page) => {
                page.handle.fail(why);
            }
            Command::Ping => shared.pong(),
            Command::Shutdown => return,
            _ => {}
        }
    }
}

fn pump_messages() {
    let mut message = MSG::default();
    // SAFETY: `message` is valid for writes; messages of this thread are dispatched on it.
    while unsafe { PeekMessageW(&raw mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
        // SAFETY: the message came from the queue of this thread.
        unsafe {
            let _ = TranslateMessage(&raw const message);
            DispatchMessageW(&raw const message);
        }
    }
}

impl Engine {
    fn new(settings: &BrowserSettings, timing: Timing, shared: Arc<Shared>) -> windows::core::Result<Self> {
        // Before anything of the browser exists: nothing of an earlier run stays.
        if let Err(error) = prepare_data_folder(&settings.data_folder) {
            tracing::warn!(%error, "the browser data folder was not emptied");
            return Err(windows::core::Error::new(
                windows::Win32::Foundation::E_ACCESSDENIED,
                "the browser data folder cannot be emptied",
            ));
        }
        // SAFETY: plain initialization of this new thread.
        unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }?;
        // SAFETY: the options are valid; the controller lives as long as the thread.
        let dispatcher = unsafe {
            CreateDispatcherQueueController(DispatcherQueueOptions {
                dwSize: u32::try_from(std::mem::size_of::<DispatcherQueueOptions>()).unwrap_or_default(),
                threadType: DQTYPE_THREAD_CURRENT,
                apartmentType: DQTAT_COM_NONE,
            })
        }?;
        let compositor = Compositor::new()?;
        // A normal top level window that is never shown: visual hosting does not take a message
        // only window.
        // SAFETY: plain call with the system class STATIC.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                windows::core::w!("STATIC"),
                windows::core::w!("moonbase-browser"),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                1920,
                1080,
                None,
                None,
                None,
                None,
            )
        }?;
        Ok(Self {
            settings: settings.clone(),
            timing,
            shared,
            hwnd,
            compositor,
            _dispatcher: dispatcher,
            env: EnvState::None,
            epoch: Epoch::default(),
            env_epoch: 0,
            waiting_for_env: Vec::new(),
            pages: HashMap::new(),
            waits: Waits::default(),
            events: Rc::new(RefCell::new(VecDeque::new())),
        })
    }

    fn run(&mut self, commands: &mpsc::Receiver<Command>) {
        loop {
            while let Ok(command) = commands.try_recv() {
                if !self.command(command) {
                    self.shut_all();
                    return;
                }
            }
            pump_messages();
            loop {
                let event = self.events.borrow_mut().pop_front();
                let Some(event) = event else {
                    break;
                };
                self.event(event);
            }
            self.tick(Instant::now());
            let wait = if self.pages.is_empty() { IDLE_TICK } else { TICK };
            // SAFETY: plain wait on the queue of this thread, with no handles.
            let _ = unsafe {
                MsgWaitForMultipleObjectsEx(
                    None,
                    u32::try_from(wait.as_millis()).unwrap_or(u32::MAX),
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                )
            };
        }
    }

    /// `false` at the end of the host.
    fn command(&mut self, command: Command) -> bool {
        match command {
            Command::Open(page) => self.open_page(*page),
            Command::Consumers { id, count } => self.consumers(id, count),
            Command::Close { id } => self.close_page(id),
            Command::Ping => self.shared.pong(),
            Command::Shutdown => return false,
            #[cfg(test)]
            Command::Renderers(reply) => {
                let _ = reply.send(self.renderer_pids());
            }
            #[cfg(test)]
            Command::Panic => panic!("a fault on the browser thread, on purpose"),
            #[cfg(test)]
            Command::Hang(time) => std::thread::sleep(time),
        }
        true
    }

    fn shut_all(&mut self) {
        let ids: Vec<u64> = self.pages.keys().copied().collect();
        for id in ids {
            self.close_page(id);
        }
        // SAFETY: the window was created by this thread.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }

    // ---- consumers and reloads

    fn consumers(&mut self, id: u64, count: usize) {
        let now = Instant::now();
        let Some(page) = self.pages.get_mut(&id) else {
            return;
        };
        page.consumers = count;
        tracing::debug!(page = ?page.key, count, "consumers of a page changed");
        if count == 0 && page.key.refresh_on_activate {
            // Again, after the copier's lock: a frame that was being copied may have come in after
            // the clear of `consumers_changed`.
            page.handle.block_and_clear();
        }
        let reload = page.life.consumers(count, now);
        match reload {
            Some(kind) => self.reload(id, kind),
            None => {
                // Back with nothing to reload: the block of `consumers_changed` ends. A reload under
                // way, or a page still loading its first document, lifts it itself.
                if count > 0
                    && page.reload.is_none()
                    && page.painting.is_none()
                    && matches!(page.phase, Phase::Live)
                    && page.handle.hold.is_blocked()
                {
                    page.lift(now);
                }
            }
        }
    }

    /// Reloads a live page. Frames are blocked until `DOMContentLoaded` of the new navigation, so
    /// neither the old document nor the empty new one is on air; a return also clears the picture.
    fn reload(&mut self, id: u64, kind: Reload) {
        let now = Instant::now();
        let events = Rc::clone(&self.events);
        let load_timeout = self.timing.load_timeout;
        let Some(page) = self.pages.get_mut(&id) else {
            return;
        };
        if !matches!(page.phase, Phase::Live) || page.reload.is_some() {
            return;
        }
        match kind {
            Reload::OnReturn => page.handle.block_and_clear(),
            Reload::Interval => page.handle.hold.block(),
        }
        // A check of the document before, or its time, must not lift the block of this reload.
        page.painting = None;
        page.paint_retry_at = None;
        page.reload = Some(ReloadWait {
            floor: page.latest_navigation,
            deadline: now + load_timeout,
        });
        page.life.reload_started();
        tracing::debug!(page = ?page.key, ?kind, "a browser page reloads");
        let Some(controls) = &page.controls else {
            return;
        };
        if let Err(error) = reload_now(&controls.webview, page.key.bypass_cache, id, &events) {
            tracing::warn!(page = ?page.key, %error, "a page could not be reloaded");
            self.fail_page(id, &failure(PAGE_FAILED, "the page could not be reloaded"));
        }
    }

    // ---- opening

    fn open_page(&mut self, open: OpenPage) {
        let OpenPage {
            id,
            key,
            handle,
            share,
            no_share,
        } = open;
        let now = Instant::now();
        let size = Vector2 {
            // At most 4096, so exact.
            X: f32::from(u16::try_from(key.width).unwrap_or(u16::MAX)),
            Y: f32::from(u16::try_from(key.height).unwrap_or(u16::MAX)),
        };
        let visuals = (|| -> windows::core::Result<(ContainerVisual, ContainerVisual)> {
            let root = self.compositor.CreateContainerVisual()?;
            root.SetSize(size)?;
            let web_visual = self.compositor.CreateContainerVisual()?;
            web_visual.SetSize(size)?;
            root.Children()?.InsertAtTop(&web_visual)?;
            Ok((root, web_visual))
        })();
        let (root, web_visual) = match visuals {
            Ok(visuals) => visuals,
            Err(error) => {
                tracing::warn!(page = ?key, %error, "no visual for a page");
                handle.fail(&failure(PAGE_FAILED, "the page could not be set up"));
                return;
            }
        };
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
                share,
                no_share,
                phase: if turn.is_some() {
                    Phase::Waiting
                } else {
                    Phase::Creating
                },
                start_at,
                deadline: start_at + self.timing.load_timeout,
                root,
                web_visual,
                controls: None,
                epoch: 0,
                capture: None,
                captured_at: None,
                consumers: 0,
                reload: None,
                painting: None,
                paint_retry_at: None,
                latest_navigation: 0,
                script: ScriptPing::new(now, self.timing.script_every, self.timing.script_limit),
                settle: VecDeque::new(),
                restore_at: None,
                last_nudge: None,
                live_since: None,
            },
        );
        if turn.is_none() {
            self.start_page(id);
        }
    }

    /// The page may be made now: it asks for the environment or the controller.
    fn start_page(&mut self, id: u64) {
        match &self.env {
            EnvState::Ready(_) => self.create_controller(id),
            EnvState::Creating => self.waiting_for_env.push(id),
            EnvState::None => {
                self.waiting_for_env.push(id);
                self.create_environment();
            }
        }
    }

    fn create_environment(&mut self) {
        match request_environment(&self.settings, &self.events) {
            Ok(()) => {
                self.env = EnvState::Creating;
                self.env_epoch = self.epoch.created();
            }
            Err(error) => self.environment_failed(&error),
        }
    }

    fn environment_failed(&mut self, error: &windows::core::Error) {
        self.env = EnvState::None;
        self.epoch.lost(self.env_epoch);
        tracing::warn!(%error, "the browser environment did not start");
        // ERROR_FILE_NOT_FOUND: no WebView2 runtime.
        let missing = error.code().0 == 0x8007_0002_u32.cast_signed();
        let why = if missing {
            failure(
                bridge_contract::source_error_code::UNSUPPORTED,
                "the WebView2 runtime is not installed",
            )
        } else {
            failure(PAGE_FAILED, format!("the browser engine did not start: {error}"))
        };
        for id in std::mem::take(&mut self.waiting_for_env) {
            self.fail_page(id, &why);
        }
    }

    fn create_controller(&mut self, id: u64) {
        let EnvState::Ready(environment) = &self.env else {
            return;
        };
        let events = Rc::clone(&self.events);
        let hwnd = self.hwnd;
        if let Some(page) = self.pages.get_mut(&id) {
            page.epoch = self.env_epoch;
            page.phase = Phase::Creating;
        }
        let handler =
            CreateCoreWebView2CompositionControllerCompletedHandler::create(Box::new(move |result, controller| {
                let result = result.and_then(|()| controller.ok_or_else(|| E_POINTER.into()));
                events.borrow_mut().push_back(Event::Controller { id, result });
                Ok(())
            }));
        let started = browser_guard::request_controller(environment, hwnd, &handler);
        if let Err(error) = started {
            tracing::warn!(%error, "a page controller was not requested");
            self.fail_page(id, &failure(PAGE_FAILED, "the page could not be created"));
        }
    }

    // ---- events

    fn event(&mut self, event: Event) {
        match event {
            Event::Environment(Ok(environment)) => {
                tracing::info!("the browser environment is ready");
                self.env = EnvState::Ready(environment);
                for id in std::mem::take(&mut self.waiting_for_env) {
                    if self
                        .pages
                        .get(&id)
                        .is_some_and(|page| !matches!(page.phase, Phase::Failed))
                    {
                        self.create_controller(id);
                    }
                }
            }
            Event::Environment(Err(error)) => self.environment_failed(&error),
            Event::Controller { id, result } => self.controller_ready(id, result),
            Event::ErrorPage { id } => {
                self.fail_page(
                    id,
                    &failure(PAGE_FAILED, "the browser shows an error page for this address"),
                );
            }
            Event::NavigationFailed { id } => {
                let loading = self
                    .pages
                    .get(&id)
                    .is_some_and(|page| matches!(page.phase, Phase::Loading) || page.reload.is_some());
                if loading {
                    self.fail_page(id, &failure(PAGE_FAILED, "the page could not be loaded"));
                }
            }
            Event::NavigationStarted { id, navigation } => {
                if let Some(page) = self.pages.get_mut(&id) {
                    page.latest_navigation = page.latest_navigation.max(navigation);
                }
            }
            Event::DomLoaded { id, navigation } => self.dom_loaded(id, navigation),
            Event::ProcessFailed { id, kind, epoch } => self.process_failed(id, kind, epoch),
            Event::Painted { id, done } => {
                if let Some(page) = self.pages.get_mut(&id)
                    && page.painting.is_some()
                {
                    if done {
                        // `tick` lifts the block at this time.
                        page.painting = Some(Instant::now() + PAINT_SETTLE);
                    } else {
                        page.paint_retry_at = Some(Instant::now() + PAINT_RETRY);
                    }
                }
            }
            Event::ScriptAnswered { id } => {
                if let Some(page) = self.pages.get_mut(&id) {
                    page.script.answered(Instant::now());
                }
            }
        }
    }

    fn process_failed(&mut self, id: u64, kind: i32, epoch: u64) {
        let Some(error) = process_failure(kind) else {
            tracing::debug!(kind, "a browser helper process stopped; the page goes on");
            return;
        };
        if kind == COREWEBVIEW2_PROCESS_FAILED_KIND(0).0 && self.epoch.lost(epoch) {
            // The browser process is gone, and every page of its environment with it. The next page
            // makes one new environment for all. A late event of an older environment does not get
            // here: it is not the one in use.
            self.env = EnvState::None;
            let ids: Vec<u64> = self
                .pages
                .iter()
                .filter(|(_, page)| page.epoch == epoch)
                .map(|(&id, _)| id)
                .collect();
            for id in ids {
                self.fail_page(id, &error);
            }
        }
        if self.pages.get(&id).is_some_and(|page| page.epoch == epoch) {
            self.fail_page(id, &error);
        }
    }

    fn controller_ready(&mut self, id: u64, result: windows::core::Result<ICoreWebView2CompositionController>) {
        let EnvState::Ready(environment) = &self.env else {
            self.fail_page(
                id,
                &failure(PAGE_FAILED, "the browser went away while the page was made"),
            );
            return;
        };
        let environment = environment.clone();
        let composition = match result {
            Ok(composition) => composition,
            Err(error) => {
                tracing::warn!(%error, "a page controller was not made");
                self.fail_page(id, &failure(PAGE_FAILED, "the page could not be created"));
                return;
            }
        };
        let Some(page) = self
            .pages
            .get_mut(&id)
            .filter(|page| !matches!(page.phase, Phase::Failed))
        else {
            // The page was closed, or failed, while its controller was being made.
            if let Ok(controller) = composition.cast::<ICoreWebView2Controller>() {
                // SAFETY: plain call.
                let _ = unsafe { controller.Close() };
            }
            return;
        };
        let epoch = page.epoch;
        match configure(
            page,
            &composition,
            id,
            &self.events,
            &environment,
            self.settings.bridge_port,
        ) {
            Ok(()) => {
                if let Some(controls) = &page.controls {
                    note_browser_process(&self.shared, &controls.webview, epoch);
                }
            }
            Err(error) => {
                tracing::warn!(page = ?page.key, %error, "a page could not be set up");
                self.fail_page(id, &failure(PAGE_FAILED, "the page could not be set up"));
            }
        }
    }

    fn dom_loaded(&mut self, id: u64, navigation: u64) {
        let now = Instant::now();
        let Some(page) = self.pages.get_mut(&id) else {
            return;
        };
        page.latest_navigation = page.latest_navigation.max(navigation);
        match page.phase {
            Phase::Loading => match self.shared.long_call(|| start_capture(page)) {
                Ok(running) => {
                    *page.handle.quiescer.lock().unwrap_or_else(PoisonError::into_inner) = Some(running.quiescer());
                    page.capture = Some(running);
                    page.captured_at = Some(now);
                    page.live_since = Some(now);
                    page.phase = Phase::Live;
                    page.life.document_ready(now);
                    page.lift(now);
                    self.waits.live(page.key.clone(), now);
                    tracing::info!(page = ?page.key, "a browser page is captured");
                }
                Err(error) => self.fail_page(id, &error),
            },
            Phase::Live => {
                // Only the document of the reload ends it: the old one is older than the floor.
                if page.reload.as_ref().is_some_and(|wait| navigation > wait.floor) {
                    page.reload = None;
                    page.life.document_ready(now);
                    // The browser shows the old document until the new one painted: right after
                    // `DOMContentLoaded` a frame can still be the old picture. The block stays until
                    // the page has drawn two frames.
                    page.painting = Some(now + PAINT_WAIT);
                    if let Err(error) = page.ask_if_painted(id, &self.events) {
                        tracing::debug!(page = ?page.key, %error, "no way to ask a page if it painted");
                        page.painting = None;
                        page.lift(now);
                    }
                    tracing::debug!(page = ?page.key, "a reloaded page is ready");
                }
            }
            Phase::Waiting | Phase::Creating | Phase::Failed => {}
        }
    }

    // ---- ticks

    fn tick(&mut self, now: Instant) {
        let mut late = Vec::new();
        let mut start = Vec::new();
        let mut reloads = Vec::new();
        for (&id, page) in &mut self.pages {
            if page.handle.is_failed() && !matches!(page.phase, Phase::Failed) {
                // The watch thread took it off the air.
                late.push((id, failure(BROWSER_CRASHED, "the browser thread did not answer")));
                continue;
            }
            match page.phase {
                Phase::Waiting if now >= page.start_at => start.push(id),
                Phase::Creating if now >= page.deadline => {
                    late.push((id, failure(PAGE_FAILED, "the browser did not open the page in time")));
                }
                Phase::Loading if now >= page.deadline => {
                    late.push((id, failure(PAGE_FAILED, "the page did not finish loading in time")));
                }
                Phase::Live => {
                    page.tick_nudge(now);
                    if let Some(at) = page.painting
                        && now >= at
                    {
                        page.painting = None;
                        page.lift(now);
                    }
                    if page.paint_retry_at.is_some_and(|at| now >= at) {
                        page.paint_retry_at = None;
                        if page.painting.is_some() && page.ask_if_painted(id, &self.events).is_err() {
                            page.painting = None;
                            page.lift(now);
                        }
                    }
                    if let Some(wait) = &page.reload {
                        if now >= wait.deadline {
                            late.push((id, failure(PAGE_FAILED, "the page did not finish reloading in time")));
                        }
                        // A script of a navigation that was replaced may never answer.
                        page.script.answered(now);
                    } else if page.painting.is_some() {
                        page.script.answered(now);
                    } else {
                        if let Some(kind) = page.life.tick(now) {
                            reloads.push((id, kind));
                        }
                        match page.script.tick(now, page.consumers) {
                            Some(Ping::Send) => page.send_script_check(id, &self.events),
                            Some(Ping::Fail) => {
                                late.push((id, failure(BROWSER_CRASHED, "the page's script does not answer")));
                            }
                            None => {}
                        }
                    }
                }
                Phase::Waiting | Phase::Creating | Phase::Loading | Phase::Failed => {}
            }
        }
        for id in start {
            if let Some(page) = self.pages.get_mut(&id) {
                page.deadline = now + self.timing.load_timeout;
            }
            self.start_page(id);
        }
        for (id, kind) in reloads {
            self.reload(id, kind);
        }
        for (id, error) in late {
            self.fail_page(id, &error);
        }
    }

    // ---- leaving

    /// Takes a page off the air, in the order that keeps a late frame from bringing it back.
    fn fail_page(&mut self, id: u64, error: &LiveError) {
        let Some(page) = self.pages.get_mut(&id) else {
            return;
        };
        if matches!(page.phase, Phase::Failed) {
            return;
        }
        page.phase = Phase::Failed;
        // 1. No new frames. 2. Close the capture. 3. Take the copier's lock once: a frame that was
        // being copied is out. All three are `Running::shut`; without a capture only the flag.
        page.handle.gone.store(true, Ordering::Release);
        if let Some(running) = page.capture.take() {
            running.shut();
        }
        // 4. Clear the frame, 5. say why: once, also when the watch thread said it first.
        let first = page.handle.fail(error);
        tracing::warn!(page = ?page.key, code = error.code, reported = first, "{}", error.message);
        let wait = self.waits.failed(page.key.clone(), Instant::now());
        tracing::debug!(page = ?page.key, ?wait, "the page waits before it opens again");
    }

    fn close_page(&mut self, id: u64) {
        self.waiting_for_env.retain(|waiting| *waiting != id);
        let Some(mut page) = self.pages.remove(&id) else {
            return;
        };
        page.handle.gone.store(true, Ordering::Release);
        if let Some(running) = page.capture.take() {
            running.shut();
        }
        if let Some(controls) = page.controls.take() {
            // SAFETY: plain call; closing ends the page's renderer.
            let _ = unsafe { controls.controller.Close() };
        }
        tracing::debug!(page = ?page.key, "a browser page is closed");
    }

    #[cfg(test)]
    fn renderer_pids(&self) -> Vec<u32> {
        use webview2_com::Microsoft::Web::WebView2::Win32::{COREWEBVIEW2_PROCESS_KIND, ICoreWebView2Environment8};
        let EnvState::Ready(environment) = &self.env else {
            return Vec::new();
        };
        let Ok(environment) = environment.cast::<ICoreWebView2Environment8>() else {
            return Vec::new();
        };
        let mut found = Vec::new();
        // SAFETY: out parameters are valid for writes; the collection is read on this thread.
        unsafe {
            let Ok(infos) = environment.GetProcessInfos() else {
                return found;
            };
            let mut count = 0_u32;
            let _ = infos.Count(&raw mut count);
            for index in 0..count {
                let Ok(info) = infos.GetValueAtIndex(index) else {
                    continue;
                };
                let (mut pid, mut kind) = (0_i32, COREWEBVIEW2_PROCESS_KIND::default());
                let _ = info.ProcessId(&raw mut pid);
                let _ = info.Kind(&raw mut kind);
                // Kind 1 is a renderer.
                if kind.0 == 1 {
                    found.push(pid.cast_unsigned());
                }
            }
        }
        found
    }
}

impl Page {
    fn sink(&self) -> &LiveSink {
        &self.handle.sink
    }

    /// Lets frames through again and asks for a series of frames: the page may stand still, and
    /// paints a little after `DOMContentLoaded`. A hidden page stays dark: it reloads when it comes back.
    fn lift(&mut self, now: Instant) {
        if self.life.hidden() {
            return;
        }
        self.handle.lift();
        self.settle = SETTLE.iter().map(|after| now + *after).collect();
    }

    /// Asks the page to say when it has drawn two frames. `Runtime.evaluate` waits for the promise,
    /// which `ExecuteScript` does not.
    fn ask_if_painted(&self, id: u64, events: &Events) -> windows::core::Result<()> {
        let Some(controls) = &self.controls else {
            return Err(E_POINTER.into());
        };
        let events = Rc::clone(events);
        let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |result, json| {
            // An error, or an exception in the page, means that the check did not run where the new
            // document is: it is made again.
            let done = result.is_ok() && !json.contains("exceptionDetails");
            events.borrow_mut().push_back(Event::Painted { id, done });
            Ok(())
        }));
        // SAFETY: plain call on the page's own object, on its thread.
        unsafe {
            controls.webview.CallDevToolsProtocolMethod(
                windows::core::w!("Runtime.evaluate"),
                windows::core::w!(
                    r#"{"expression":"new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(()=>r(0))))","awaitPromise":true}"#
                ),
                &handler,
            )
        }
    }

    /// Asks the page to run a script that does nothing. Any answer, also an error, counts.
    fn send_script_check(&self, id: u64, events: &Events) {
        let Some(controls) = &self.controls else {
            return;
        };
        let events = Rc::clone(events);
        let handler = ExecuteScriptCompletedHandler::create(Box::new(move |_, _| {
            events.borrow_mut().push_back(Event::ScriptAnswered { id });
            Ok(())
        }));
        // SAFETY: plain call on the page's own object, on its thread.
        if let Err(error) = unsafe { controls.webview.ExecuteScript(windows::core::w!("0"), &handler) } {
            tracing::debug!(%error, "the script check could not be sent");
        }
    }

    /// Asks for a frame of a page that stands still, when one is wanted: the picture is missing, the
    /// copier dropped the last frame, the renderer gave up the shared texture, or a block was just
    /// lifted.
    fn tick_nudge(&mut self, now: Instant) {
        if let Some(at) = self.restore_at {
            if now >= at {
                self.restore_at = None;
                self.last_nudge = Some(now);
                self.set_root_opacity(1.0);
            }
            return;
        }
        let Some(running) = &self.capture else {
            return;
        };
        // Frames are dropped while blocked: nothing to ask for.
        if self.handle.hold.is_blocked() {
            return;
        }
        let missing = !self.sink().has_frame()
            && self
                .captured_at
                .is_some_and(|at| now.duration_since(at) >= FIRST_FRAME_WAIT);
        let dropped = running.redraw.load(Ordering::Acquire);
        let share_given_up = self.sink().gpu_failed() && self.sink().path() == CapturePath::Gpu;
        let settling = self.settle.front().is_some_and(|at| *at <= now);
        if !(missing || dropped || share_given_up || settling) {
            return;
        }
        if self.last_nudge.is_some_and(|at| now.duration_since(at) < NUDGE_EVERY) {
            return;
        }
        while self.settle.front().is_some_and(|at| *at <= now) {
            self.settle.pop_front();
        }
        self.set_root_opacity(NUDGE_OPACITY);
        self.restore_at = Some(now + NUDGE_HOLD);
    }

    fn set_root_opacity(&self, opacity: f32) {
        if let Err(error) = self.root.SetOpacity(opacity) {
            tracing::debug!(%error, "a forced frame could not be asked for");
        }
    }
}

/// Reloads the page of `webview`. `bypass_cache` asks the browser to skip its cache, as the
/// shortcut Ctrl+F5 does: only the protocol of the dev tools has it.
fn reload_now(webview: &ICoreWebView2, bypass_cache: bool, id: u64, events: &Events) -> windows::core::Result<()> {
    if !bypass_cache {
        // SAFETY: plain call on the page's own object, on its thread.
        return unsafe { webview.Reload() };
    }
    let events = Rc::clone(events);
    let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |result, _| {
        if result.is_err() {
            events.borrow_mut().push_back(Event::NavigationFailed { id });
        }
        Ok(())
    }));
    // SAFETY: plain call on the page's own object, on its thread.
    unsafe {
        webview.CallDevToolsProtocolMethod(
            windows::core::w!("Page.reload"),
            windows::core::w!(r#"{"ignoreCache":true}"#),
            &handler,
        )
    }
}

/// Keeps a handle of the browser process, opened now, for the watch thread.
fn note_browser_process(shared: &Shared, webview: &ICoreWebView2, epoch: u64) {
    let mut process = shared.process.lock().unwrap_or_else(PoisonError::into_inner);
    if process.as_ref().is_some_and(|known| known.epoch == epoch) {
        return;
    }
    let mut pid = 0_u32;
    // SAFETY: `pid` is valid for writes.
    if unsafe { webview.BrowserProcessId(&raw mut pid) }.is_err() {
        return;
    }
    // SAFETY: plain call; the process is a child of this one, made by our environment.
    match unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) } {
        Ok(handle) => *process = Some(BrowserProcess { epoch, handle }),
        Err(error) => tracing::debug!(%error, "the browser process could not be opened"),
    }
}

/// Asks the runtime for the environment. The answer comes as [`Event::Environment`].
fn request_environment(settings: &BrowserSettings, events: &Events) -> windows::core::Result<()> {
    let events = Rc::clone(events);
    let options = browser_guard::environment_options(BROWSER_ARGUMENTS);
    let data = HSTRING::from(settings.data_folder.to_string_lossy().as_ref());
    let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |result, environment| {
        let result = result.and_then(|()| environment.ok_or_else(|| E_POINTER.into()));
        events.borrow_mut().push_back(Event::Environment(result));
        Ok(())
    }));
    // SAFETY: all arguments live through the call; the handler is kept by the runtime.
    unsafe { CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &data, &options, &handler) }
}

/// Sets up the controller of a page and starts the navigation.
fn configure(
    page: &mut Page,
    composition: &ICoreWebView2CompositionController,
    id: u64,
    events: &Events,
    environment: &ICoreWebView2Environment,
    bridge_port: u16,
) -> windows::core::Result<()> {
    let controller: ICoreWebView2Controller = composition.cast()?;
    // Kept first, so that a failure below still closes the page.
    let epoch = page.epoch;
    let width = i32::try_from(page.key.width).unwrap_or(i32::MAX);
    let height = i32::try_from(page.key.height).unwrap_or(i32::MAX);
    // SAFETY: plain calls on the objects of this page, on the thread that made them.
    let webview: ICoreWebView2 = unsafe {
        controller.SetBounds(RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        })?;
        controller.SetIsVisible(true)?;
        // A transparent page: nothing is drawn behind it.
        controller
            .cast::<ICoreWebView2Controller2>()?
            .SetDefaultBackgroundColor(COREWEBVIEW2_COLOR { A: 0, R: 0, G: 0, B: 0 })?;
        // One page pixel is one frame pixel, whatever the monitor's scaling.
        let scaling: ICoreWebView2Controller3 = controller.cast()?;
        scaling.SetShouldDetectMonitorScaleChanges(false)?;
        scaling.SetRasterizationScale(1.0)?;
        let target: windows::core::IUnknown = page.web_visual.cast()?;
        composition.SetRootVisualTarget(&target)?;
        controller.CoreWebView2()?
    };
    // Always muted: page sound is not part of this step.
    // SAFETY: plain call.
    unsafe { webview.cast::<ICoreWebView2_8>()?.SetIsMuted(true)? };
    // Kept before the rules: a failure below still closes the page.
    page.controls = Some(Controls {
        controller: controller.clone(),
        webview: webview.clone(),
    });
    let main_blocked = {
        let events = Rc::clone(events);
        Rc::new(move || events.borrow_mut().push_back(Event::NavigationFailed { id }))
    };
    browser_guard::protect(
        &webview,
        environment,
        &Rules {
            bridge_port,
            main_blocked,
        },
    )?;
    #[cfg(test)]
    browser_guard::backstop(&webview)?;
    watch(&webview, id, epoch, events)?;
    let address = HSTRING::from(page.key.url.as_str());
    // SAFETY: plain call.
    unsafe { webview.Navigate(&address)? };
    page.phase = Phase::Loading;
    Ok(())
}

/// Hooks the events the thread acts on.
fn watch(webview: &ICoreWebView2, id: u64, epoch: u64, events: &Events) -> windows::core::Result<()> {
    let mut token = 0_i64;
    let queue = Rc::clone(events);
    let content_loading = ContentLoadingEventHandler::create(Box::new(move |_, args| {
        let mut error_page = BOOL::default();
        if let Some(args) = args {
            // SAFETY: `error_page` is valid for writes.
            let _ = unsafe { args.IsErrorPage(&raw mut error_page) };
        }
        if error_page.as_bool() {
            queue.borrow_mut().push_back(Event::ErrorPage { id });
        }
        Ok(())
    }));
    let queue = Rc::clone(events);
    let dom_loaded = DOMContentLoadedEventHandler::create(Box::new(move |_, args| {
        let mut navigation = 0_u64;
        if let Some(args) = args {
            // SAFETY: `navigation` is valid for writes.
            let _ = unsafe { args.NavigationId(&raw mut navigation) };
        }
        queue.borrow_mut().push_back(Event::DomLoaded { id, navigation });
        Ok(())
    }));
    let queue = Rc::clone(events);
    let started = NavigationStartingEventHandler::create(Box::new(move |_, args| {
        let mut navigation = 0_u64;
        if let Some(args) = args {
            // SAFETY: `navigation` is valid for writes.
            let _ = unsafe { args.NavigationId(&raw mut navigation) };
        }
        queue
            .borrow_mut()
            .push_back(Event::NavigationStarted { id, navigation });
        Ok(())
    }));
    let queue = Rc::clone(events);
    let navigated = NavigationCompletedEventHandler::create(Box::new(move |_, args| {
        let mut success = BOOL::default();
        let mut status = COREWEBVIEW2_WEB_ERROR_STATUS::default();
        if let Some(args) = args {
            // SAFETY: both are valid for writes.
            unsafe {
                let _ = args.IsSuccess(&raw mut success);
                let _ = args.WebErrorStatus(&raw mut status);
            }
        }
        // A navigation that another one replaced is cancelled, and no failure.
        let cancelled = status == COREWEBVIEW2_WEB_ERROR_STATUS(11);
        if !success.as_bool() && !cancelled {
            queue.borrow_mut().push_back(Event::NavigationFailed { id });
        }
        Ok(())
    }));
    let queue = Rc::clone(events);
    let failed = ProcessFailedEventHandler::create(Box::new(move |_, args| {
        let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
        if let Some(args) = args {
            // SAFETY: `kind` is valid for writes.
            let _ = unsafe { args.ProcessFailedKind(&raw mut kind) };
        }
        queue.borrow_mut().push_back(Event::ProcessFailed {
            id,
            kind: kind.0,
            epoch,
        });
        Ok(())
    }));
    // SAFETY: the handlers are kept by the runtime, and the token is valid for writes.
    unsafe {
        webview.add_ContentLoading(&content_loading, &raw mut token)?;
        webview
            .cast::<ICoreWebView2_2>()?
            .add_DOMContentLoaded(&dom_loaded, &raw mut token)?;
        webview.add_NavigationStarting(&started, &raw mut token)?;
        webview.add_NavigationCompleted(&navigated, &raw mut token)?;
        webview.add_ProcessFailed(&failed, &raw mut token)?;
    }
    Ok(())
}

/// Starts capturing the root visual of a page.
fn start_capture(page: &Page) -> Result<Running, LiveError> {
    let lost = |error: windows::core::Error| {
        tracing::warn!(page = ?page.key, %error, "a page could not be captured");
        failure(PAGE_FAILED, "the page could not be captured")
    };
    let visual: Visual = page.root.cast().map_err(lost)?;
    let item = GraphicsCaptureItem::CreateFromVisual(&visual).map_err(lost)?;
    let luid = page
        .share
        .as_ref()
        .map(|share| (share.luid_low, share.luid_high))
        .unwrap_or_default();
    start_gated(
        &item,
        luid,
        false,
        page.sink(),
        page.share.as_ref(),
        page.no_share,
        "the page was closed",
        Arc::clone(&page.handle.gone),
        Arc::clone(&page.handle.hold),
    )
}
