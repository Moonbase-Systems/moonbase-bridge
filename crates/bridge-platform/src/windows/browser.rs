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
//! otherwise put the dead page back on air.
//!
//! **A page that stands still** sends no frames. Two cases need one anyway, and the thread asks for
//! it by nudging the opacity of the root visual (0.99, then back): the copier dropped the last
//! frame because the renderer held every slot, and the renderer gave up the shared texture, which
//! the copier only learns from the next frame.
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
    ContentLoadingEventHandler, CreateCoreWebView2CompositionControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, DOMContentLoadedEventHandler, NavigationCompletedEventHandler,
    ProcessFailedEventHandler,
};
use windows::Graphics::Capture::GraphicsCaptureItem;
use windows::System::DispatcherQueueController;
use windows::UI::Composition::{Compositor, ContainerVisual, Visual};
use windows::Win32::Foundation::{E_POINTER, HWND, RECT};
use windows::Win32::System::Threading::GetCurrentThreadId;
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
use super::capture::{Running, failure, start_gated};
use crate::browser::{BrowserKey, BrowserSettings, PAGE_FAILED, process_failure};
use crate::frame::GpuShare;
use crate::live::{CapturePath, CpuReason, LiveError, LiveSink, LiveStatus};
use crate::manager::Session;

/// What `WebView2` is started with: pages play without a gesture. They are muted anyway.
const BROWSER_ARGUMENTS: &str = "--autoplay-policy=no-user-gesture-required";

/// How long a page may take, from its opening until `DOMContentLoaded`, before it fails with
/// `page_failed`. A browser that never makes the environment or the controller counts too.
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

/// How long the end of the host waits for the thread.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(2);

/// What a test can change.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Timing {
    /// See [`LOAD_TIMEOUT`].
    pub(crate) load_timeout: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            load_timeout: LOAD_TIMEOUT,
        }
    }
}

/// The page a session shows, as the browser thread is told.
struct OpenPage {
    id: u64,
    key: BrowserKey,
    sink: LiveSink,
    share: Option<Arc<GpuShare>>,
    no_share: CpuReason,
    /// Blocks every frame of the page once set. Shared with its capture.
    gone: Arc<AtomicBool>,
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
    Shutdown,
    /// The process ids of the page renderers, for tests.
    #[cfg(test)]
    Renderers(mpsc::Sender<Vec<u32>>),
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
    thread: Mutex<Option<JoinHandle<()>>>,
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
        let (commands, receiver) = mpsc::channel();
        let thread_id = Arc::new(AtomicU32::new(0));
        let link = Link {
            commands,
            thread_id: Arc::clone(&thread_id),
        };
        let thread = std::thread::Builder::new()
            .name("browser".to_owned())
            .spawn(move || run(&settings, timing, &receiver, &thread_id))?;
        Ok(Self {
            link,
            thread: Mutex::new(Some(thread)),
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
        let gone = Arc::new(AtomicBool::new(false));
        // Before the post: the thread may fail the page before this returns.
        sink.set_status(LiveStatus::Starting);
        let page = OpenPage {
            id,
            key: key.clone(),
            sink,
            share,
            no_share,
            gone: Arc::clone(&gone),
        };
        if !self.link.post(Command::Open(Box::new(page))) {
            return Err(failure(PAGE_FAILED, "the browser thread is not running"));
        }
        Ok(Box::new(PageSession {
            id,
            link: self.link.clone(),
            gone,
        }))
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
}

impl Drop for BrowserHost {
    fn drop(&mut self) {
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

/// A page held by the manager. Dropping it blocks the page's frames at once and posts its close.
struct PageSession {
    id: u64,
    link: Link,
    gone: Arc<AtomicBool>,
}

impl Session for PageSession {
    fn consumers_changed(&self, count: usize) {
        self.link.post(Command::Consumers { id: self.id, count });
    }
}

impl Drop for PageSession {
    fn drop(&mut self) {
        self.gone.store(true, Ordering::Release);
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
    DomLoaded {
        id: u64,
    },
    NavigationFailed {
        id: u64,
    },
    ProcessFailed {
        id: u64,
        kind: i32,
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
}

enum Phase {
    /// Waiting for the environment or the controller.
    Creating,
    /// Navigating. `DOMContentLoaded` has not come.
    Loading,
    /// Captured.
    Live,
    /// Left the air. Only its close is left.
    Failed,
}

struct Page {
    key: BrowserKey,
    sink: LiveSink,
    share: Option<Arc<GpuShare>>,
    no_share: CpuReason,
    gone: Arc<AtomicBool>,
    phase: Phase,
    /// When `Creating` and `Loading` run out, counted from the opening of the page.
    deadline: Instant,
    root: ContainerVisual,
    web_visual: ContainerVisual,
    controls: Option<Controls>,
    capture: Option<Running>,
    captured_at: Option<Instant>,
    consumers: usize,
    /// When the root goes back to full opacity, while a nudge is on.
    restore_at: Option<Instant>,
    last_nudge: Option<Instant>,
}

struct Engine {
    settings: BrowserSettings,
    timing: Timing,
    hwnd: HWND,
    compositor: Compositor,
    _dispatcher: DispatcherQueueController,
    env: EnvState,
    waiting_for_env: Vec<u64>,
    pages: HashMap<u64, Page>,
    events: Events,
}

fn run(settings: &BrowserSettings, timing: Timing, commands: &mpsc::Receiver<Command>, thread_id: &AtomicU32) {
    match Engine::new(settings, timing) {
        Ok(mut engine) => {
            // The queue exists from here on, so a post always reaches the thread.
            pump_messages();
            // SAFETY: plain call.
            thread_id.store(unsafe { GetCurrentThreadId() }, Ordering::Release);
            engine.run(commands);
        }
        Err(error) => {
            tracing::warn!(%error, "the browser thread could not start");
            let why = failure(PAGE_FAILED, format!("the browser engine could not start: {error}"));
            while let Ok(command) = commands.recv() {
                match command {
                    Command::Open(page) => {
                        page.sink.set_status(LiveStatus::Failed(why.clone()));
                    }
                    Command::Shutdown => return,
                    _ => {}
                }
            }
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
    fn new(settings: &BrowserSettings, timing: Timing) -> windows::core::Result<Self> {
        // Before anything of the browser exists: nothing of an earlier run stays.
        if let Err(error) = browser_guard::prepare_data_folder(&settings.data_folder) {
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
            hwnd,
            compositor,
            _dispatcher: dispatcher,
            env: EnvState::None,
            waiting_for_env: Vec::new(),
            pages: HashMap::new(),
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
            Command::Consumers { id, count } => {
                if let Some(page) = self.pages.get_mut(&id) {
                    page.consumers = count;
                    tracing::debug!(page = ?page.key, count, "consumers of a page changed");
                }
            }
            Command::Close { id } => self.close_page(id),
            Command::Shutdown => return false,
            #[cfg(test)]
            Command::Renderers(reply) => {
                let _ = reply.send(self.renderer_pids());
            }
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

    // ---- opening

    fn open_page(&mut self, open: OpenPage) {
        let OpenPage {
            id,
            key,
            sink,
            share,
            no_share,
            gone,
        } = open;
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
                sink.set_status(LiveStatus::Failed(failure(PAGE_FAILED, "the page could not be set up")));
                return;
            }
        };
        tracing::info!(page = ?key, "opening a browser page");
        self.pages.insert(
            id,
            Page {
                key,
                sink,
                share,
                no_share,
                gone,
                phase: Phase::Creating,
                deadline: Instant::now() + self.timing.load_timeout,
                root,
                web_visual,
                controls: None,
                capture: None,
                captured_at: None,
                consumers: 0,
                restore_at: None,
                last_nudge: None,
            },
        );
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
            Ok(()) => self.env = EnvState::Creating,
            Err(error) => self.environment_failed(&error),
        }
    }

    fn environment_failed(&mut self, error: &windows::core::Error) {
        self.env = EnvState::None;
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
            self.fail_page(id, why.clone());
        }
    }

    fn create_controller(&mut self, id: u64) {
        let EnvState::Ready(environment) = &self.env else {
            return;
        };
        let events = Rc::clone(&self.events);
        let hwnd = self.hwnd;
        let handler =
            CreateCoreWebView2CompositionControllerCompletedHandler::create(Box::new(move |result, controller| {
                let result = result.and_then(|()| controller.ok_or_else(|| E_POINTER.into()));
                events.borrow_mut().push_back(Event::Controller { id, result });
                Ok(())
            }));
        let started = browser_guard::request_controller(environment, hwnd, &handler);
        if let Err(error) = started {
            tracing::warn!(%error, "a page controller was not requested");
            self.fail_page(id, failure(PAGE_FAILED, "the page could not be created"));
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
                    failure(PAGE_FAILED, "the browser shows an error page for this address"),
                );
            }
            Event::NavigationFailed { id } => {
                if matches!(self.pages.get(&id).map(|page| &page.phase), Some(Phase::Loading)) {
                    self.fail_page(id, failure(PAGE_FAILED, "the page could not be loaded"));
                }
            }
            Event::DomLoaded { id } => self.dom_loaded(id),
            Event::ProcessFailed { id, kind } => {
                let Some(error) = process_failure(kind) else {
                    tracing::debug!(kind, "a browser helper process stopped; the page goes on");
                    return;
                };
                if kind == COREWEBVIEW2_PROCESS_FAILED_KIND(0).0 {
                    // The next page makes a new environment (S9 does the same for every page).
                    self.env = EnvState::None;
                }
                self.fail_page(id, error);
            }
        }
    }

    fn controller_ready(&mut self, id: u64, result: windows::core::Result<ICoreWebView2CompositionController>) {
        let EnvState::Ready(environment) = &self.env else {
            self.fail_page(
                id,
                failure(PAGE_FAILED, "the browser went away while the page was made"),
            );
            return;
        };
        let environment = environment.clone();
        let composition = match result {
            Ok(composition) => composition,
            Err(error) => {
                tracing::warn!(%error, "a page controller was not made");
                self.fail_page(id, failure(PAGE_FAILED, "the page could not be created"));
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
        match configure(
            page,
            &composition,
            id,
            &self.events,
            &environment,
            self.settings.bridge_port,
        ) {
            Ok(()) => {}
            Err(error) => {
                tracing::warn!(page = ?page.key, %error, "a page could not be set up");
                self.fail_page(id, failure(PAGE_FAILED, "the page could not be set up"));
            }
        }
    }

    fn dom_loaded(&mut self, id: u64) {
        let Some(page) = self.pages.get_mut(&id) else {
            return;
        };
        if !matches!(page.phase, Phase::Loading) {
            return;
        }
        match start_capture(page) {
            Ok(running) => {
                page.capture = Some(running);
                page.captured_at = Some(Instant::now());
                page.phase = Phase::Live;
                tracing::info!(page = ?page.key, "a browser page is captured");
            }
            Err(error) => self.fail_page(id, error),
        }
    }

    // ---- ticks

    fn tick(&mut self, now: Instant) {
        let mut late = Vec::new();
        for (&id, page) in &mut self.pages {
            match page.phase {
                Phase::Creating if now >= page.deadline => late.push((id, "the browser did not open the page in time")),
                Phase::Loading if now >= page.deadline => late.push((id, "the page did not finish loading in time")),
                Phase::Live => page.tick_nudge(now),
                Phase::Creating | Phase::Loading | Phase::Failed => {}
            }
        }
        for (id, message) in late {
            self.fail_page(id, failure(PAGE_FAILED, message));
        }
    }

    // ---- leaving

    /// Takes a page off the air, in the order that keeps a late frame from bringing it back.
    fn fail_page(&mut self, id: u64, error: LiveError) {
        let Some(page) = self.pages.get_mut(&id) else {
            return;
        };
        if matches!(page.phase, Phase::Failed) {
            return;
        }
        page.phase = Phase::Failed;
        // 1. No new frames. 2. Close the capture. 3. Take the copier's lock once: a frame that was
        // being copied is out. All three are `Running::shut`; without a capture only the flag.
        page.gone.store(true, Ordering::Release);
        if let Some(running) = page.capture.take() {
            running.shut();
        }
        // 4. Clear the frame, 5. say why.
        page.sink.clear_frame();
        tracing::warn!(page = ?page.key, code = error.code, "{}", error.message);
        page.sink.set_status(LiveStatus::Failed(error));
    }

    fn close_page(&mut self, id: u64) {
        self.waiting_for_env.retain(|waiting| *waiting != id);
        let Some(mut page) = self.pages.remove(&id) else {
            return;
        };
        page.gone.store(true, Ordering::Release);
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
    /// Asks for a frame of a page that stands still, when one is wanted: the picture is missing, the
    /// copier dropped the last frame, or the renderer gave up the shared texture.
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
        let missing = !self.sink.has_frame()
            && self
                .captured_at
                .is_some_and(|at| now.duration_since(at) >= FIRST_FRAME_WAIT);
        let dropped = running.redraw.load(Ordering::Acquire);
        let share_given_up = self.sink.gpu_failed() && self.sink.path() == CapturePath::Gpu;
        if !(missing || dropped || share_given_up) {
            return;
        }
        if self.last_nudge.is_some_and(|at| now.duration_since(at) < NUDGE_EVERY) {
            return;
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
    page.controls = Some(Controls {
        controller: controller.clone(),
    });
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
    watch(&webview, id, events)?;
    let address = HSTRING::from(page.key.url.as_str());
    // SAFETY: plain call.
    unsafe { webview.Navigate(&address)? };
    page.phase = Phase::Loading;
    Ok(())
}

/// Hooks the events the thread acts on.
fn watch(webview: &ICoreWebView2, id: u64, events: &Events) -> windows::core::Result<()> {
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
    let dom_loaded = DOMContentLoadedEventHandler::create(Box::new(move |_, _| {
        queue.borrow_mut().push_back(Event::DomLoaded { id });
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
        queue.borrow_mut().push_back(Event::ProcessFailed { id, kind: kind.0 });
        Ok(())
    }));
    // SAFETY: the handlers are kept by the runtime, and the token is valid for writes.
    unsafe {
        webview.add_ContentLoading(&content_loading, &raw mut token)?;
        webview
            .cast::<ICoreWebView2_2>()?
            .add_DOMContentLoaded(&dom_loaded, &raw mut token)?;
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
        &page.sink,
        page.share.as_ref(),
        page.no_share,
        "the page was closed",
        Arc::clone(&page.gone),
    )
}
