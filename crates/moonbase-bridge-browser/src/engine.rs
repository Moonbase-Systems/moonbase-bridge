//! The start of CEF, its main thread, and the orders of Bridge.
//!
//! Three threads matter. The main thread is CEF's UI thread: every page lives on it. The thread
//! `orders` reads the socket and only passes messages on, so it also sees the end of Bridge when the
//! main thread hangs. CEF's IO thread runs the checks of single requests ([`crate::rules`]).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bridge_pages::frames::FrameStore;
use bridge_pages::wire::{Channel, Level, LoadFailure, Order, PageId, Report, Sound};
use bridge_project::address_origin;
use cef::rc::Rc as _;
use cef::{
    App, BrowserProcessHandler, CefString, CommandLine, ImplApp, ImplBrowserProcessHandler, ImplCommandLine, ImplTask,
    LogSeverity, MainArgs, RequestContext, RequestContextHandler, RequestContextSettings, Settings, Task, ThreadId,
    WrapApp, WrapBrowserProcessHandler, WrapTask, wrap_app, wrap_browser_process_handler, wrap_task,
};

use crate::page::OpenPage;
use crate::rules;

/// How long the end of the engine may take before the process ends itself.
const END_WAIT: Duration = Duration::from_millis(1500);
/// How many different refusals one run of the helper writes to Bridge's log.
const MOST_REFUSALS: usize = 64;

/// The way back to Bridge, from any thread.
#[derive(Debug)]
pub(crate) struct Outbox(Channel);

impl Outbox {
    /// Tells Bridge. When Bridge is gone the thread `orders` sees it too, so nothing is done here.
    pub(crate) fn tell(&self, report: &Report) {
        let _ = self.0.send_waiting(report);
    }

    /// Tells Bridge without waiting for it. `false` when there is no room.
    pub(crate) fn try_tell(&self, report: &Report) -> bool {
        self.0.send(report, None).is_ok()
    }

    /// Hands over what a page plays. Lost when there is no room: sound that is late is of no use.
    pub(crate) fn sound(&self, sound: &Sound) {
        let _ = self.0.send_sound(sound);
    }

    pub(crate) fn log(&self, level: Level, text: impl Into<String>) {
        self.tell(&Report::Log {
            level,
            text: text.into(),
        });
    }
}

/// What every page needs to know.
#[derive(Debug, Clone)]
pub(crate) struct Shared {
    pub(crate) out: Arc<Outbox>,
    pub(crate) bridge_port: u16,
    /// What was refused so far, for [`Shared::refused`].
    refusals: Arc<Mutex<HashSet<String>>>,
}

impl Shared {
    fn new(out: Outbox, bridge_port: u16) -> Self {
        Self {
            out: Arc::new(out),
            bridge_port,
            refusals: Arc::default(),
        }
    }

    /// Says in Bridge's log that a page tried something it may not do: once for each kind and origin,
    /// because a page can try a thousand times a second.
    pub(crate) fn refused(&self, what: &str, address: &str) {
        let line = format!("{what} was refused: {}", address_origin(address));
        let new = {
            let mut refusals = self.refusals.lock().unwrap_or_else(PoisonError::into_inner);
            refusals.len() < MOST_REFUSALS && refusals.insert(line.clone())
        };
        if new {
            self.out.log(Level::Warn, line);
        }
    }
}

thread_local! {
    /// The pages, on the main thread.
    static PAGES: RefCell<HashMap<PageId, OpenPage>> = RefCell::new(HashMap::new());
    /// The private profile of the pages: it lives in memory. Without one the engine would give them its
    /// profile on disk, which writes down each address with its token.
    static PROFILE: RefCell<Option<RequestContext>> = const { RefCell::new(None) };
    /// Bridge asked for the end: the last page to close ends the main loop.
    static ENDING: RefCell<bool> = const { RefCell::new(false) };
}

/// Returns the exit code of the process.
pub(crate) fn main(args: &MainArgs) -> i32 {
    // Before any other call: it says which version of the interface this program was built for.
    let _ = cef::api_hash(cef::sys::CEF_API_VERSION_LAST, 0);
    if std::env::args().nth(1).as_deref() == Some("--check") {
        return crate::check::main();
    }
    let code = cef::execute_process(Some(args), Some(&mut ChildApp::new()), std::ptr::null_mut());
    if code >= 0 {
        // One of the engine's own processes, and its work is done.
        return code;
    }
    i32::from(run(args).is_err())
}

fn run(args: &MainArgs) -> io::Result<()> {
    let channel = take_socket()?;
    // The end of Bridge also ends this process when it hangs. The thread of Bridge that started it
    // waits for it, so only the end of Bridge counts.
    let _ = rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::KILL));
    // A crash leaves no picture of the memory on disk: it would hold the pages, tokens included. The
    // engine's own processes inherit this.
    let none = rustix::process::Rlimit {
        current: Some(0),
        maximum: Some(0),
    };
    let _ = rustix::process::setrlimit(rustix::process::Resource::Core, none);
    let Some((
        Order::Start {
            engine,
            data,
            bridge_port,
        },
        _,
    )) = channel.receive::<Order>()?
    else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    let shared = Shared::new(Outbox(channel.try_clone()?), bridge_port);
    let settings = settings(&engine, &data)?;
    let mut app = HelperApp::new(shared.clone());
    if cef::initialize(Some(args), Some(&settings), Some(&mut app), std::ptr::null_mut()) != 1 {
        shared.out.tell(&Report::StartFailed {
            why: format!("the engine gave the code {}", cef::get_exit_code()),
        });
        return Err(io::ErrorKind::Other.into());
    }
    let orders = shared.clone();
    std::thread::Builder::new()
        .name("orders".to_owned())
        .spawn(move || read_orders(&channel, &orders))?;
    cef::run_message_loop();
    cef::shutdown();
    Ok(())
}

/// The socket arrives as standard input. It moves to a number the engine's own processes do not get.
fn take_socket() -> io::Result<Channel> {
    let socket = rustix::io::fcntl_dupfd_cloexec(rustix::stdio::stdin(), 3)?;
    let nothing = std::fs::File::open("/dev/null")?;
    rustix::stdio::dup2_stdin(&nothing)?;
    Ok(Channel::from(socket))
}

fn settings(engine: &Path, data: &Path) -> io::Result<Settings> {
    let text = |path: &Path| path.to_str().map(CefString::from).ok_or(io::ErrorKind::InvalidInput);
    Ok(Settings {
        // The sandbox stays on.
        no_sandbox: 0,
        windowless_rendering_enabled: 1,
        // Nothing on the command line of this process reaches the engine.
        command_line_args_disabled: 1,
        // This very file, also when an upgrade put another one in its place.
        browser_subprocess_path: CefString::from("/proc/self/exe"),
        root_cache_path: text(data)?,
        resources_dir_path: text(engine)?,
        locales_dir_path: text(&engine.join("locales"))?,
        locale: CefString::from("en-US"),
        // The engine's own log holds whole addresses.
        log_severity: if engine_log() {
            LogSeverity::INFO
        } else {
            LogSeverity::DISABLE
        },
        ..Default::default()
    })
}

/// A developer can turn the engine's own log on, in a debug build. It goes to standard error.
fn engine_log() -> bool {
    cfg!(debug_assertions) && std::env::var_os("MOONBASE_BROWSER_LOG").is_some()
}

/// Passes the orders on to the main thread. When Bridge is gone, or asked for the end, the process
/// ends, whatever the main thread does.
fn read_orders(channel: &Channel, shared: &Shared) {
    loop {
        let (order, memory) = match channel.receive::<Order>() {
            Ok(Some(message)) => message,
            Ok(None) | Err(_) => (Order::Quit, None),
        };
        let last = order == Order::Quit;
        let message = Arc::new(Mutex::new(Some((order, memory))));
        cef::post_task(ThreadId::UI, Some(&mut Obey::new(message, shared.clone())));
        if last {
            std::thread::sleep(END_WAIT);
            let _ = rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::KILL);
            return;
        }
    }
}

type Message = Arc<Mutex<Option<(Order, Option<OwnedFd>)>>>;

// One order, on the main thread.
wrap_task! {
    struct Obey {
        message: Message,
        shared: Shared,
    }

    impl Task {
        fn execute(&self) {
            let message = self.message.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some((order, memory)) = message {
                obey(order, memory, &self.shared);
            }
        }
    }
}

/// The private profile, for a page that opens.
pub(crate) fn private_profile() -> Option<RequestContext> {
    PROFILE.with_borrow(Clone::clone)
}

fn obey(order: Order, memory: Option<OwnedFd>, shared: &Shared) {
    match order {
        // Only the first message.
        Order::Start { .. } => {}
        Order::Open {
            page,
            url,
            width,
            height,
        } => {
            let opened = memory
                .ok_or(io::ErrorKind::InvalidData.into())
                .and_then(|memory| FrameStore::adopt(memory, width, height))
                .ok()
                .and_then(|store| OpenPage::open(page, url, (width, height), store, shared));
            match opened {
                Some(opened) => PAGES.with_borrow_mut(|pages| {
                    pages.insert(page, opened);
                }),
                None => shared.out.tell(&Report::LoadFailed {
                    page,
                    why: LoadFailure::Create,
                }),
            }
        }
        Order::Reload { page, bypass_cache } => with_page(page, |page| page.reload(bypass_cache)),
        Order::Close { page } => with_page(page, OpenPage::close),
        Order::Release { page, slot } => with_page(page, |page| page.release(slot)),
        Order::Repaint { page } => with_page(page, OpenPage::repaint),
        Order::Listen { page, on } => with_page(page, |page| page.listen(on)),
        Order::Ask { page, question } => with_page(page, |page| page.ask(question)),
        Order::Ping => shared.out.tell(&Report::Pong),
        Order::Quit => {
            ENDING.set(true);
            PROFILE.set(None);
            let open: Vec<OpenPage> = PAGES.with_borrow(|pages| pages.values().cloned().collect());
            for page in &open {
                page.close();
            }
            if open.is_empty() {
                cef::quit_message_loop();
            }
        }
    }
}

/// Calls into the engine can come back into a handler of this program, so the page is taken out of
/// the borrow first.
fn with_page(id: PageId, act: impl FnOnce(&OpenPage)) {
    if let Some(page) = PAGES.with_borrow(|pages| pages.get(&id).cloned()) {
        act(&page);
    }
}

/// The page is closed for good. On the main thread.
pub(crate) fn page_closed(id: PageId) {
    let left = PAGES.with_borrow_mut(|pages| {
        pages.remove(&id);
        pages.len()
    });
    if left == 0 && ENDING.with_borrow(|ending| *ending) {
        cef::quit_message_loop();
    }
}

// ------------------------------------------------------------------------------------------------
// The application, as CEF sees it.

// The application of the engine's own processes. It changes nothing.
wrap_app! {
    struct ChildApp;

    impl App {}
}

wrap_app! {
    struct HelperApp {
        shared: Shared,
    }

    impl App {
        fn on_before_command_line_processing(
            &self,
            process_type: Option<&CefString>,
            command_line: Option<&mut CommandLine>,
        ) {
            // Only this process has no type; the engine hands on what its children need.
            if process_type.is_none_or(|kind| kind.to_string().is_empty())
                && let Some(line) = command_line
            {
                for (name, value) in rules::switches(self.shared.bridge_port) {
                    match value {
                        Some(value) => line.append_switch_with_value(
                            Some(&CefString::from(name)),
                            Some(&CefString::from(value.as_str())),
                        ),
                        None => line.append_switch(Some(&CefString::from(name))),
                    }
                }
                for name in rules::test_switches() {
                    line.append_switch(Some(&CefString::from(name.as_str())));
                }
            }
        }

        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(ProcessHandler::new(self.shared.clone()))
        }
    }
}

wrap_browser_process_handler! {
    struct ProcessHandler {
        shared: Shared,
    }

    impl BrowserProcessHandler {
        fn on_context_initialized(&self) {
            // No `cache_path`: cookies, storage, history and logins stay in memory, as in a private
            // window.
            let settings = RequestContextSettings::default();
            let mut rules = rules::ContextRules::new(self.shared.clone(), true);
            let profile = cef::request_context_create_context(Some(&settings), Some(&mut rules));
            if profile.is_none() {
                self.shared.out.tell(&Report::StartFailed {
                    why: "no private profile".to_owned(),
                });
            }
            PROFILE.set(profile);
        }

        /// The profile on disk. No page uses it.
        fn default_request_context_handler(&self) -> Option<RequestContextHandler> {
            Some(rules::ContextRules::new(self.shared.clone(), false))
        }
    }
}
