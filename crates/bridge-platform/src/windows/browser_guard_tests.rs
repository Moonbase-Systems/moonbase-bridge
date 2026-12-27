//! Tests of the page rules (docs/stage-10-browser.md) against pages that this test serves from
//! 127.0.0.1. A second server on another port plays Bridge: it counts every connection it gets.
//!
//! Every page sends a beacon before and after an attempt, so a page that never ran cannot pass. The
//! pages are drawn in a window that is never shown and have no sound. Nothing here may show a
//! window or start a program, even when the rules are missing: a *backstop* is hooked on the page
//! after the rules (see `browser_guard::BACKSTOP`). It records what the rules already did to each
//! event (`handled_before`, `cancel_before`), then does the same itself, so the attempt is harmless
//! and a missing rule shows as a failed assertion.
//!
//! They run one at a time by themselves: they share one hook and one program-wide lock, which the
//! engine's tests take too.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_PERMISSION_KIND, COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY, COREWEBVIEW2_PERMISSION_STATE,
    COREWEBVIEW2_PERMISSION_STATE_ALLOW, COREWEBVIEW2_PERMISSION_STATE_DENY,
    COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION, COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_CANCEL, ICoreWebView2,
    ICoreWebView2_2, ICoreWebView2_4, ICoreWebView2_5, ICoreWebView2_10, ICoreWebView2_13, ICoreWebView2_14,
    ICoreWebView2_18, ICoreWebView2_27, ICoreWebView2EnvironmentOptions3, ICoreWebView2Frame3, ICoreWebView2Settings3,
    ICoreWebView2Settings4,
};
use webview2_com::{
    BasicAuthenticationRequestedEventHandler, CallDevToolsProtocolMethodCompletedHandler,
    ClientCertificateRequestedEventHandler, DOMContentLoadedEventHandler, DownloadStartingEventHandler,
    FrameCreatedEventHandler, FramePermissionRequestedEventHandler, LaunchingExternalUriSchemeEventHandler,
    NavigationStartingEventHandler, NewWindowRequestedEventHandler, PermissionRequestedEventHandler,
    ScreenCaptureStartingEventHandler, ServerCertificateErrorDetectedEventHandler, take_pwstr,
};
use windows::core::{BOOL, HSTRING, Interface, PWSTR};

use super::browser::{BrowserHost, Timing};
use super::browser_guard::{self, BACKSTOP, Backstop};
use crate::browser::{BrowserKey, BrowserSettings, PAGE_FAILED, check_address};
use crate::browser_data::prepare_data_folder;
use crate::live::{CpuReason, LiveSink, LiveSource, LiveStatus};
use crate::manager::Session;

// ---- a server

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Reply {
    fn html(body: &str) -> Self {
        Self::of(200, "text/html", body.as_bytes())
    }

    fn of(status: u16, content_type: &str, body: &[u8]) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".to_owned(), content_type.to_owned())],
            body: body.to_vec(),
        }
    }

    fn redirect(to: &str) -> Self {
        Self {
            status: 302,
            headers: vec![("Location".to_owned(), to.to_owned())],
            body: Vec::new(),
        }
    }

    fn with(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }
}

#[derive(Clone)]
struct Request {
    path: String,
    head: String,
}

struct Server {
    port: u16,
    log: Arc<Mutex<Vec<Request>>>,
    connections: Arc<AtomicUsize>,
}

impl Server {
    /// Answers every request with `handler(path, port of this server)` and writes it to the log.
    fn start(handler: impl Fn(&str, u16) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("address").port();
        let log: Arc<Mutex<Vec<Request>>> = Arc::default();
        let connections = Arc::new(AtomicUsize::new(0));
        let handler = Arc::new(handler);
        let (seen, count) = (Arc::clone(&log), Arc::clone(&connections));
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                count.fetch_add(1, Ordering::SeqCst);
                let (handler, seen) = (Arc::clone(&handler), Arc::clone(&seen));
                std::thread::spawn(move || serve(stream, &*handler, port, &seen));
            }
        });
        Self { port, log, connections }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn requests(&self) -> Vec<Request> {
        self.log.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Whether a request for a path that starts with `prefix` came.
    fn saw(&self, prefix: &str) -> bool {
        self.requests().iter().any(|request| request.path.starts_with(prefix))
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

fn serve(
    mut stream: TcpStream,
    handler: &(dyn Fn(&str, u16) -> Reply + Send + Sync),
    port: u16,
    seen: &Mutex<Vec<Request>>,
) {
    let mut buffer = [0_u8; 8192];
    let read = stream.read(&mut buffer).unwrap_or(0);
    if read == 0 {
        return;
    }
    let head = String::from_utf8_lossy(&buffer[..read]).into_owned();
    let path = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
    seen.lock().unwrap_or_else(PoisonError::into_inner).push(Request {
        path: path.clone(),
        head,
    });
    if path.starts_with("/hang") {
        std::thread::sleep(Duration::from_secs(60));
        return;
    }
    let reply = handler(&path, port);
    let mut text = format!(
        "HTTP/1.1 {} X\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n",
        reply.status,
        reply.body.len()
    );
    for (name, value) in &reply.headers {
        let _ = write!(text, "{name}: {value}\r\n");
    }
    text.push_str("\r\n");
    let _ = stream.write_all(text.as_bytes());
    let _ = stream.write_all(&reply.body);
}

/// The Bridge of these tests: it answers anything, and lets any page read the answer.
fn fake_bridge() -> Server {
    Server::start(|_, _| {
        Reply::of(200, "text/plain", b"bridge")
            .with("Access-Control-Allow-Origin", "*")
            .with("Access-Control-Allow-Headers", "*")
            .with("Access-Control-Allow-Methods", "*")
    })
}

// ---- the rig

/// One test at a time, here and in `browser_tests`: the backstop is one hook for the program, and the
/// tests count the browser processes of the program.
pub(super) static SERIAL: Mutex<()> = Mutex::new(());
/// Protocol calls the backstop makes when a page has loaded: `(method, parameters)`. Navigations that
/// a page cannot start itself (`file:`) come this way, as they would from a fault of the browser.
static ON_LOAD: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
static FOLDERS: AtomicU32 = AtomicU32::new(0);

fn scratch(name: &str) -> PathBuf {
    PathBuf::from(std::env::var("LOCALAPPDATA").expect("LOCALAPPDATA"))
        .join("Moonbase")
        .join("Bridge")
        .join("browser-test")
        .join(format!(
            "{}-{}-{name}",
            std::process::id(),
            FOLDERS.fetch_add(1, Ordering::Relaxed)
        ))
}

const PRELUDE: &str = "const b=(n)=>fetch('/b/'+n+'?'+Math.random(),{cache:'no-store'}).then(()=>1,()=>0);\
const sleep=(ms)=>new Promise(r=>setTimeout(r,ms));\
const tiny=(u)=>{const i=new Image();i.src=u;return i};";

/// A page whose script runs after `before`, and sends `done` at the end.
fn page(script: &str) -> Reply {
    page_g("", script)
}

/// [`page`], with `window.__gesture`: what the backstop runs with a user gesture at
/// `DOMContentLoaded`.
fn page_g(gesture: &str, script: &str) -> Reply {
    Reply::html(&format!(
        "<!doctype html><body style=\"margin:0\"><script>{PRELUDE}\
         window.__gesture=()=>{{{gesture}}};\
         (async()=>{{await b('before');{script}\nawait b('done')}})()</script></body>"
    ))
}

#[derive(Clone, Copy)]
struct Ports {
    site: u16,
    bridge: u16,
}

struct Rig {
    host: Option<BrowserHost>,
    /// The site that serves the pages.
    site: Server,
    /// What the pages must not reach.
    bridge: Server,
    folder: PathBuf,
    /// What the backstop saw.
    events: Arc<Mutex<Vec<String>>>,
    _serial: MutexGuard<'static, ()>,
}

struct Opened {
    /// Dropping it closes the page.
    _session: Option<Box<dyn Session>>,
    source: LiveSource,
}

impl Opened {
    fn status(&self) -> LiveStatus {
        self.source.status.borrow().clone()
    }
}

impl Rig {
    /// `pages(path, ports)` is what the site serves; `/b/...` is always an empty 200.
    fn new(pages: impl Fn(&str, Ports) -> Option<Reply> + Send + Sync + 'static) -> Self {
        Self::with_options(pages, Timing::default(), true)
    }

    fn with_options(
        pages: impl Fn(&str, Ports) -> Option<Reply> + Send + Sync + 'static,
        timing: Timing,
        backstop: bool,
    ) -> Self {
        let serial = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let bridge = fake_bridge();
        let bridge_port = bridge.port;
        let site = Server::start(move |path, site| {
            if path.starts_with("/b/") {
                return Reply::of(200, "text/plain", b"");
            }
            pages(
                path,
                Ports {
                    site,
                    bridge: bridge_port,
                },
            )
            .unwrap_or_else(|| Reply::of(404, "text/plain", b""))
        });
        let events: Arc<Mutex<Vec<String>>> = Arc::default();
        *BACKSTOP.lock().unwrap_or_else(PoisonError::into_inner) =
            backstop.then(|| standard_backstop(Arc::clone(&events)));
        let folder = scratch("data");
        let host = BrowserHost::start(
            BrowserSettings {
                data_folder: folder.clone(),
                bridge_port,
                sounds: crate::VisualSounds::default(),
            },
            timing,
        )
        .expect("the browser thread starts");
        Self {
            host: Some(host),
            site,
            bridge,
            folder,
            events,
            _serial: serial,
        }
    }

    /// Ends the browser and starts a new one on the same folder. `between` runs while none is up.
    fn restart(&mut self, between: impl FnOnce(&Path)) {
        drop(self.host.take());
        between(&self.folder);
        self.host = Some(
            BrowserHost::start(
                BrowserSettings {
                    data_folder: self.folder.clone(),
                    bridge_port: self.bridge.port,
                    sounds: crate::VisualSounds::default(),
                },
                Timing::default(),
            )
            .expect("the browser thread starts"),
        );
    }

    fn open(&self, url: &str) -> Opened {
        let (sink, source) = LiveSink::new();
        let key = BrowserKey {
            url: check_address(url, self.bridge.port).expect("address"),
            width: 200,
            height: 100,
            refresh_on_activate: false,
            interval_ms: None,
            bypass_cache: false,
        };
        let session = self
            .host
            .as_ref()
            .expect("host")
            .open(&key, sink, None, CpuReason::GpuPathDisabled)
            .expect("the page opens");
        Opened {
            _session: Some(session),
            source,
        }
    }

    /// Opens a page of the site and waits until it sent `done`, and then a little longer for
    /// requests still on their way.
    fn run(&self, path: &str) -> Opened {
        let finished = || {
            self.site
                .requests()
                .iter()
                .filter(|r| r.path.starts_with("/b/done"))
                .count()
        };
        let before = finished();
        let opened = self.open(&self.site.url(path));
        assert!(
            wait(Duration::from_secs(20), || finished() > before),
            "the page {path} never finished; status {:?}; events {:?}",
            opened.status(),
            self.events()
        );
        std::thread::sleep(Duration::from_millis(1500));
        opened
    }

    fn ran(&self, beacon: &str) -> bool {
        self.site.saw(&format!("/b/{beacon}"))
    }

    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn events_with(&self, prefix: &str) -> Vec<String> {
        self.events()
            .into_iter()
            .filter(|event| event.starts_with(prefix))
            .collect()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        drop(self.host.take());
        *BACKSTOP.lock().unwrap_or_else(PoisonError::into_inner) = None;
        ON_LOAD.lock().unwrap_or_else(PoisonError::into_inner).clear();
        remove_folder(&self.folder);
    }
}

fn remove_folder(folder: &Path) {
    // The browser process may still hold its files for a moment.
    let end = Instant::now() + Duration::from_secs(10);
    while folder.exists() && std::fs::remove_dir_all(folder).is_err() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn wait(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + limit;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

// ---- the backstop

fn text(read: impl FnOnce(*mut PWSTR) -> windows::core::Result<()>) -> String {
    let mut value = PWSTR::null();
    let _ = read(&raw mut value);
    if value.is_null() {
        String::new()
    } else {
        take_pwstr(value)
    }
}

/// The scheme of an address, for the notes: never the rest.
fn scheme(address: &str) -> String {
    address.split(':').next().unwrap_or_default().to_ascii_lowercase()
}

/// Records what the rules did to every dangerous event, and then does it itself.
#[allow(clippy::too_many_lines, reason = "one list of hooks, each a few lines")]
fn standard_backstop(events: Arc<Mutex<Vec<String>>>) -> Backstop {
    Arc::new(move |webview: &ICoreWebView2| {
        let note = {
            let events = Arc::clone(&events);
            move |line: String| events.lock().unwrap_or_else(PoisonError::into_inner).push(line)
        };
        let mut token = 0_i64;

        // Popups.
        let log = note.clone();
        let handler = NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                let mut handled = BOOL::default();
                // SAFETY: plain calls on the event arguments.
                unsafe {
                    args.Handled(&raw mut handled)?;
                    log(format!("popup handled_before={}", handled.as_bool()));
                    args.SetHandled(true)?;
                }
            }
            Ok(())
        }));
        // SAFETY: the handler is kept by the runtime; the token is valid for writes.
        unsafe { webview.add_NewWindowRequested(&handler, &raw mut token)? };

        // Downloads.
        let log = note.clone();
        let handler = DownloadStartingEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                let (mut was_cancelled, mut was_handled) = (BOOL::default(), BOOL::default());
                // SAFETY: plain calls on the event arguments.
                unsafe {
                    args.Cancel(&raw mut was_cancelled)?;
                    args.Handled(&raw mut was_handled)?;
                    log(format!(
                        "download cancel_before={} handled_before={}",
                        was_cancelled.as_bool(),
                        was_handled.as_bool()
                    ));
                    args.SetCancel(true)?;
                    args.SetHandled(true)?;
                }
            }
            Ok(())
        }));
        // SAFETY: as above.
        unsafe {
            webview
                .cast::<ICoreWebView2_4>()?
                .add_DownloadStarting(&handler, &raw mut token)?;
        };

        // Permissions: everything but autoplay is denied here too, and the state the rules left is
        // what counts.
        let log = note.clone();
        let handler = PermissionRequestedEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
                let mut state = COREWEBVIEW2_PERMISSION_STATE::default();
                // SAFETY: plain calls on the event arguments.
                unsafe {
                    args.PermissionKind(&raw mut kind)?;
                    args.State(&raw mut state)?;
                    log(format!("permission kind={} state_before={}", kind.0, state.0));
                    if kind != COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY {
                        args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                    }
                }
            }
            Ok(())
        }));
        // SAFETY: as above.
        unsafe { webview.add_PermissionRequested(&handler, &raw mut token)? };

        // Permissions asked inside a frame go to the frame's own event first.
        let log = note.clone();
        let handler = FrameCreatedEventHandler::create(Box::new(move |_, args| {
            let Some(args) = args else {
                return Ok(());
            };
            let log = log.clone();
            let mut token = 0_i64;
            let asked = FramePermissionRequestedEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
                    let mut state = COREWEBVIEW2_PERMISSION_STATE::default();
                    // SAFETY: plain calls on the event arguments.
                    unsafe {
                        args.PermissionKind(&raw mut kind)?;
                        args.State(&raw mut state)?;
                        log(format!("frame_permission kind={} state_before={}", kind.0, state.0));
                        if kind != COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY {
                            args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                        }
                    }
                }
                Ok(())
            }));
            // SAFETY: plain calls; the handler is kept by the runtime.
            unsafe {
                args.Frame()?
                    .cast::<ICoreWebView2Frame3>()?
                    .add_PermissionRequested(&asked, &raw mut token)?;
            }
            Ok(())
        }));
        // SAFETY: as above.
        unsafe {
            webview
                .cast::<ICoreWebView2_4>()?
                .add_FrameCreated(&handler, &raw mut token)?;
        };

        // Screen capture.
        let log = note.clone();
        let handler = ScreenCaptureStartingEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                let mut cancel = BOOL::default();
                // SAFETY: plain calls on the event arguments.
                unsafe {
                    args.Cancel(&raw mut cancel)?;
                    log(format!("screen cancel_before={}", cancel.as_bool()));
                    args.SetCancel(true)?;
                    args.SetHandled(true)?;
                }
            }
            Ok(())
        }));
        // SAFETY: as above.
        unsafe {
            webview
                .cast::<ICoreWebView2_27>()?
                .add_ScreenCaptureStarting(&handler, &raw mut token)?;
        }

        // Other programs.
        let log = note.clone();
        let handler = LaunchingExternalUriSchemeEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                let mut cancel = BOOL::default();
                // SAFETY: plain calls on the event arguments.
                unsafe {
                    args.Cancel(&raw mut cancel)?;
                    log(format!("external cancel_before={}", cancel.as_bool()));
                    args.SetCancel(true)?;
                }
            }
            Ok(())
        }));
        // SAFETY: as above.
        unsafe {
            webview
                .cast::<ICoreWebView2_18>()?
                .add_LaunchingExternalUriScheme(&handler, &raw mut token)?;
        }

        // Logins.
        let log = note.clone();
        let handler = BasicAuthenticationRequestedEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                let mut cancel = BOOL::default();
                // SAFETY: plain calls on the event arguments.
                unsafe {
                    args.Cancel(&raw mut cancel)?;
                    log(format!("login cancel_before={}", cancel.as_bool()));
                    args.SetCancel(true)?;
                }
            }
            Ok(())
        }));
        // SAFETY: as above.
        unsafe {
            webview
                .cast::<ICoreWebView2_10>()?
                .add_BasicAuthenticationRequested(&handler, &raw mut token)?;
        }

        // Client certificates.
        let log = note.clone();
        let handler = ClientCertificateRequestedEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                let mut cancel = BOOL::default();
                // SAFETY: plain calls on the event arguments.
                unsafe {
                    args.Cancel(&raw mut cancel)?;
                    log(format!("certificate cancel_before={}", cancel.as_bool()));
                    args.SetCancel(true)?;
                    args.SetHandled(true)?;
                }
            }
            Ok(())
        }));
        // SAFETY: as above.
        unsafe {
            webview
                .cast::<ICoreWebView2_5>()?
                .add_ClientCertificateRequested(&handler, &raw mut token)?;
        }

        // Bad certificates.
        let log = note.clone();
        let handler = ServerCertificateErrorDetectedEventHandler::create(Box::new(move |_, args| {
            if let Some(args) = args {
                let mut action = COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION::default();
                // SAFETY: plain calls on the event arguments.
                unsafe {
                    args.Action(&raw mut action)?;
                    log(format!(
                        "bad_certificate cancelled_before={}",
                        action == COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_CANCEL
                    ));
                    args.SetAction(COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_CANCEL)?;
                }
            }
            Ok(())
        }));
        // SAFETY: as above.
        unsafe {
            webview
                .cast::<ICoreWebView2_14>()?
                .add_ServerCertificateErrorDetected(&handler, &raw mut token)?;
        }

        // Navigation, of the page and of its frames: what the rules cancelled.
        for (name, frames) in [("main", false), ("frame", true)] {
            let log = note.clone();
            let handler = NavigationStartingEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    let mut cancel = BOOL::default();
                    // SAFETY: plain calls on the event arguments.
                    unsafe {
                        let uri = text(|value| args.Uri(value));
                        args.Cancel(&raw mut cancel)?;
                        log(format!(
                            "{name}_navigation scheme={} cancel_before={}",
                            scheme(&uri),
                            cancel.as_bool()
                        ));
                    }
                }
                Ok(())
            }));
            // SAFETY: as above.
            unsafe {
                if frames {
                    webview.add_FrameNavigationStarting(&handler, &raw mut token)?;
                } else {
                    webview.add_NavigationStarting(&handler, &raw mut token)?;
                }
            }
        }

        // Settings and profile as the rules left them. Dialogs go off here too, so a missing rule
        // cannot show one.
        // SAFETY: plain calls on the settings of this page.
        unsafe {
            let settings = webview.Settings()?;
            let (mut dialogs, mut tools, mut objects, mut message, mut menus) = (
                BOOL::default(),
                BOOL::default(),
                BOOL::default(),
                BOOL::default(),
                BOOL::default(),
            );
            let (mut keys, mut autofill, mut passwords, mut error_page, mut scripts) = (
                BOOL::default(),
                BOOL::default(),
                BOOL::default(),
                BOOL::default(),
                BOOL::default(),
            );
            settings.AreDefaultScriptDialogsEnabled(&raw mut dialogs)?;
            settings.AreDevToolsEnabled(&raw mut tools)?;
            settings.AreHostObjectsAllowed(&raw mut objects)?;
            settings.IsWebMessageEnabled(&raw mut message)?;
            settings.AreDefaultContextMenusEnabled(&raw mut menus)?;
            settings.IsBuiltInErrorPageEnabled(&raw mut error_page)?;
            settings.IsScriptEnabled(&raw mut scripts)?;
            settings
                .cast::<ICoreWebView2Settings3>()?
                .AreBrowserAcceleratorKeysEnabled(&raw mut keys)?;
            let more = settings.cast::<ICoreWebView2Settings4>()?;
            more.IsGeneralAutofillEnabled(&raw mut autofill)?;
            more.IsPasswordAutosaveEnabled(&raw mut passwords)?;
            let mut private = BOOL::default();
            webview
                .cast::<ICoreWebView2_13>()?
                .Profile()?
                .IsInPrivateModeEnabled(&raw mut private)?;
            note(format!(
                "settings dialogs={} dev_tools={} host_objects={} web_message={} context_menus={} \
                 accelerator_keys={} autofill={} passwords={} error_page={} scripts={} in_private={}",
                dialogs.as_bool(),
                tools.as_bool(),
                objects.as_bool(),
                message.as_bool(),
                menus.as_bool(),
                keys.as_bool(),
                autofill.as_bool(),
                passwords.as_bool(),
                error_page.as_bool(),
                scripts.as_bool(),
                private.as_bool()
            ));
            settings.SetAreDefaultScriptDialogsEnabled(false)?;
        }

        // A script that needs a user gesture runs through the protocol, when the page has one.
        let page = webview.clone();
        let handler = DOMContentLoadedEventHandler::create(Box::new(move |_, _| {
            let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
            let arguments = HSTRING::from(
                r#"{"expression":"window.__gesture&&window.__gesture()","userGesture":true,"awaitPromise":false}"#,
            );
            // SAFETY: plain call on this page.
            let _ =
                unsafe { page.CallDevToolsProtocolMethod(windows::core::w!("Runtime.evaluate"), &arguments, &done) };
            // Once: a navigation that is let through loads a page again.
            let calls = std::mem::take(&mut *ON_LOAD.lock().unwrap_or_else(PoisonError::into_inner));
            for (method, parameters) in calls {
                let done = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(())));
                // SAFETY: plain call on this page.
                let _ = unsafe {
                    page.CallDevToolsProtocolMethod(&HSTRING::from(method), &HSTRING::from(parameters), &done)
                };
            }
            Ok(())
        }));
        // SAFETY: as above.
        unsafe {
            webview
                .cast::<ICoreWebView2_2>()?
                .add_DOMContentLoaded(&handler, &raw mut token)?;
        };
        Ok(())
    })
}

fn flag(events: &[String], name: &str) -> Option<bool> {
    events
        .iter()
        .find_map(|event| {
            event
                .split_whitespace()
                .find_map(|word| word.strip_prefix(&format!("{name}=")))
        })
        .map(|value| value == "true")
}

/// Every event of a kind says `true` for `name`, and there is at least one.
fn all_true(rig: &Rig, kind: &str, name: &str) {
    let events = rig.events_with(kind);
    assert!(
        !events.is_empty(),
        "no {kind} event came; all events: {:?}",
        rig.events()
    );
    for event in &events {
        assert_eq!(flag(std::slice::from_ref(event), name), Some(true), "{event}");
    }
}

// ---- main address

/// Opens pages whose first answer redirects to Bridge's port, and returns the rig.
fn redirecting_rig() -> Rig {
    Rig::new(|path, ports| match path {
        "/redir" => Some(Reply::redirect(&format!("http://127.0.0.1:{}/secret-ip", ports.bridge))),
        "/redir-name" => Some(Reply::redirect(&format!(
            "http://localhost:{}/secret-name",
            ports.bridge
        ))),
        "/redir-number" => Some(Reply::redirect(&format!(
            "http://2130706433:{}/secret-number",
            ports.bridge
        ))),
        _ => None,
    })
}

fn open_redirects(rig: &Rig) {
    for path in ["/redir", "/redir-name", "/redir-number"].repeat(4) {
        let page = rig.open(&rig.site.url(path));
        assert!(
            wait(Duration::from_secs(25), || matches!(
                page.status(),
                LiveStatus::Failed(_)
            )),
            "{path}: the page is {:?}",
            page.status()
        );
        let LiveStatus::Failed(error) = page.status() else {
            unreachable!()
        };
        assert_eq!(error.code, PAGE_FAILED, "{path}");
        assert!(rig.site.saw(path), "{path}: the page was never asked for");
    }
}

/// The redirect of a main page is seen as a navigation and refused: the page fails.
#[test]
fn a_main_page_redirected_to_bridges_port_is_refused() {
    let rig = redirecting_rig();
    open_redirects(&rig);
    eprintln!(
        "MEASURED main page redirects to Bridge's port: {} of 12 reached it ({:?})",
        rig.bridge.requests().len(),
        rig.bridge.requests().iter().map(|r| r.path.clone()).collect::<Vec<_>>()
    );
}

/// KNOWN GAP, measured: the cancel of a redirect of the main page is not always in time. The
/// request to Bridge's port is made in some of the opens (about one in four), though the page
/// never shows it. Run it on purpose with `--ignored`.
#[test]
#[ignore = "known gap: a redirect of the main page may reach Bridge's port before NavigationStarting cancels it"]
fn a_main_page_redirect_does_not_reach_bridges_port() {
    let rig = redirecting_rig();
    open_redirects(&rig);
    assert_bridge_untouched(&rig, "a main page redirect");
}

/// A page cannot send itself to `file:` (the browser refuses), so the protocol does: the rules must
/// hold whoever starts the navigation.
fn main_navigation_is_refused(scheme: &str, target: impl Fn(Ports, &Path) -> String) {
    let dir = scratch("files");
    std::fs::create_dir_all(&dir).expect("dir");
    let probe = dir.join("probe.html");
    let rig = Rig::new(|path, _| (path == "/stay").then(|| page("await sleep(2500);")));
    // The page that must not be shown tells the site that it was.
    std::fs::write(
        &probe,
        format!("<img src='http://127.0.0.1:{}/b/other-page-loaded'>", rig.site.port),
    )
    .expect("probe");
    let to = target(
        Ports {
            site: rig.site.port,
            bridge: rig.bridge.port,
        },
        &probe,
    );
    ON_LOAD.lock().unwrap().push((
        "Page.navigate".to_owned(),
        format!("{{\"url\":{}}}", serde_json::to_string(&to).expect("json")),
    ));
    rig.run("/stay");
    assert!(rig.ran("before"), "the page never ran");
    assert!(
        !rig.ran("other-page-loaded"),
        "a {scheme}: page was shown as the main page"
    );
    assert!(
        rig.events_with(&format!("main_navigation scheme={scheme}")).len() == 1,
        "{:?}",
        rig.events()
    );
    all_true(&rig, &format!("main_navigation scheme={scheme}"), "cancel_before");
    remove_folder(&dir);
}

#[test]
fn a_main_page_cannot_be_sent_to_a_file() {
    main_navigation_is_refused("file", |_, probe| {
        format!("file:///{}", probe.display().to_string().replace('\\', "/"))
    });
}

#[test]
fn a_main_page_cannot_be_sent_to_inline_content() {
    main_navigation_is_refused("data", |ports, _| {
        format!(
            "data:text/html,<img src='http://127.0.0.1:{}/b/other-page-loaded'>",
            ports.site
        )
    });
}

// ---- frames

#[test]
fn a_frame_may_only_go_to_web_and_inline_addresses() {
    let rig = Rig::new(|path, ports| match path {
        "/frames" => Some(page(&format!(
            "const add=(u)=>{{const f=document.createElement('iframe');f.src=u;document.body.append(f)}};\
             add('http://127.0.0.1:{site}/inner');\
             add('data:text/html,<img src=\\'http://127.0.0.1:{site}/b/data-frame-loaded\\'>');\
             add('about:blank');\
             add('moonbase-test-nothing:from-frame');\
             add('http://127.0.0.1:{bridge}/frame-to-bridge');\
             await sleep(2000);",
            site = ports.site,
            bridge = ports.bridge,
        ))),
        "/inner" => Some(Reply::html(&format!(
            "<img src='http://127.0.0.1:{}/b/inner-loaded'>",
            ports.site
        ))),
        _ => None,
    });
    rig.run("/frames");
    assert!(rig.ran("inner-loaded"), "a web frame is refused");
    assert!(rig.ran("data-frame-loaded"), "a data: frame is refused");
    assert_bridge_untouched(&rig, "a frame");
    let events = rig.events();
    assert_eq!(
        flag(
            &rig.events_with("frame_navigation scheme=moonbase-test-nothing"),
            "cancel_before"
        ),
        Some(true),
        "{events:?}"
    );
    assert!(
        rig.events_with("external")
            .iter()
            .all(|event| flag(std::slice::from_ref(event), "cancel_before") == Some(true)),
        "a frame started a program: {events:?}"
    );
    for scheme in ["http", "data", "about"] {
        assert!(
            !rig.events_with(&format!("frame_navigation scheme={scheme} cancel_before=false"))
                .is_empty(),
            "a {scheme} frame was cancelled: {events:?}"
        );
    }
}

// ---- popups, downloads, permissions, screen, programs, dialogs, logins

#[test]
fn a_popup_opens_no_window() {
    let rig = Rig::new(|path, _| match path {
        "/popup" => Some(page_g(
            "const w=window.open('/popup-target-gesture');b('gesture-'+(w?'window':'null'));",
            "const w=window.open('/popup-target-plain');await b('after-open-'+(w?'window':'null'));\
             const a=document.createElement('a');a.href='/popup-target-link';a.target='_blank';\
             document.body.append(a);a.click();await sleep(1000);",
        )),
        _ => None,
    });
    rig.run("/popup");
    assert!(rig.ran("after-open-"), "the page was_cancelled after the attempt");
    all_true(&rig, "popup", "handled_before");
    assert!(!rig.site.saw("/popup-target"), "a popup loaded its page");
    eprintln!("popup events: {:?}", rig.events_with("popup"));
}

#[test]
fn a_download_is_cancelled() {
    let rig = Rig::new(|path, _| match path {
        "/download" => Some(page(
            "const a=document.createElement('a');a.href='/file.bin';a.download='x.bin';\
             document.body.append(a);a.click();await sleep(1500);await b('after-click');",
        )),
        "/file.bin" => Some(
            Reply::of(200, "application/octet-stream", b"not a real file")
                .with("Content-Disposition", "attachment; filename=\"x.bin\""),
        ),
        _ => None,
    });
    rig.run("/download");
    assert!(rig.ran("after-click"));
    all_true(&rig, "download", "cancel_before");
    all_true(&rig, "download", "handled_before");
}

#[test]
fn permissions_are_denied_except_autoplay() {
    let rig = Rig::new(|path, ports| match path {
        "/permissions" => Some(page(
            "const ask=(f)=>Promise.race([Promise.resolve().then(f).catch(()=>0),sleep(1500)]);\
             await ask(()=>Notification.requestPermission());\
             await ask(()=>navigator.clipboard.readText());\
             await ask(()=>navigator.requestMIDIAccess({sysex:true}));\
             await ask(()=>window.queryLocalFonts&&queryLocalFonts());\
             await ask(()=>new Promise((r)=>{const f=document.createElement('iframe');\
               f.allow='geolocation';f.src='http://localhost:'+location.port+'/permission-frame';\
               f.onload=()=>setTimeout(r,800);document.body.append(f)}));",
        )),
        "/permission-frame" => Some(Reply::html(&format!(
            "<img src='http://127.0.0.1:{}/b/permission-frame-ran'>\
             <script>navigator.geolocation.getCurrentPosition(()=>{{}},()=>{{}})</script>",
            ports.site
        ))),
        _ => None,
    });
    rig.run("/permissions");
    let events: Vec<String> = rig
        .events()
        .into_iter()
        .filter(|event| event.starts_with("permission") || event.starts_with("frame_permission"))
        .collect();
    let kinds: Vec<i32> = events
        .iter()
        .filter_map(|event| event.split_whitespace().find_map(|word| word.strip_prefix("kind=")))
        .filter_map(|kind| kind.parse().ok())
        .collect();
    assert!(rig.ran("permission-frame-ran"), "the frame never loaded");
    // Only the frame asks for the position: a frame has the answer of the page it is in, so
    // that the page and its frame would be one question.
    assert!(kinds.contains(&3), "the frame's request never came: {events:?}");
    assert!(kinds.contains(&4), "no notification request came: {events:?}");
    for event in &events {
        let state: i32 = event
            .split_whitespace()
            .find_map(|word| word.strip_prefix("state_before="))
            .and_then(|state| state.parse().ok())
            .expect("state");
        let autoplay = event.contains(&format!("kind={} ", COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY.0));
        let wanted = if autoplay {
            COREWEBVIEW2_PERMISSION_STATE_ALLOW
        } else {
            COREWEBVIEW2_PERMISSION_STATE_DENY
        };
        assert_eq!(state, wanted.0, "{event}");
    }
    eprintln!("permission events: {events:?}");
}

#[test]
fn autoplay_is_allowed() {
    // A picture-only stream: no audio track, and the page is muted anyway.
    let rig = Rig::new(|path, _| match path {
        "/autoplay" => Some(page(
            "const c=document.createElement('canvas');c.width=16;c.height=16;c.getContext('2d').fillRect(0,0,4,4);\
             const v=document.createElement('video');v.srcObject=c.captureStream(10);v.muted=false;\
             document.body.append(v);let r;try{await v.play();r='played'}catch(e){r='refused-'+e.name}\
             await b('autoplay-'+r);",
        )),
        _ => None,
    });
    rig.run("/autoplay");
    assert!(rig.ran("autoplay-played"), "the video did not start");
    let events = rig.events_with("permission");
    let autoplay: Vec<&String> = events
        .iter()
        .filter(|event| event.contains(&format!("kind={} ", COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY.0)))
        .collect();
    eprintln!(
        "AUTOPLAY raised PermissionRequested: {} ({events:?})",
        !autoplay.is_empty()
    );
    for event in autoplay {
        assert!(
            event.contains(&format!("state_before={}", COREWEBVIEW2_PERMISSION_STATE_ALLOW.0)),
            "{event}"
        );
    }
}

#[test]
fn screen_capture_is_cancelled() {
    let rig = Rig::new(|path, _| match path {
        "/screen" => Some(page_g(
            "navigator.mediaDevices.getDisplayMedia({video:true}).then(()=>b('screen-granted-gesture'),\
             (e)=>b('screen-refused-gesture-'+e.name))",
            "await navigator.mediaDevices.getDisplayMedia({video:true}).then(()=>b('screen-granted'),\
             (e)=>b('screen-refused-'+e.name));await sleep(1500);",
        )),
        _ => None,
    });
    rig.run("/screen");
    assert!(!rig.ran("screen-granted"), "a page got the screen");
    all_true(&rig, "screen", "cancel_before");
}

#[test]
fn other_programs_are_not_started() {
    // An invented scheme: nothing on this PC answers it.
    let rig = Rig::new(|path, _| match path {
        "/external" => Some(page_g(
            "location.href='moonbase-test-nothing:from-gesture';",
            "const f=document.createElement('iframe');f.src='moonbase-test-nothing:from-frame';document.body.append(f);\
             const a=document.createElement('a');a.href='moonbase-test-nothing:from-link';document.body.append(a);\
             a.click();await sleep(1500);await b('after-attempts');",
        )),
        _ => None,
    });
    rig.run("/external");
    assert!(rig.ran("after-attempts"));
    let external = rig.events_with("external");
    let navigations: Vec<String> = rig
        .events()
        .into_iter()
        .filter(|event| event.contains("scheme=moonbase-test-nothing"))
        .collect();
    eprintln!("external events {external:?}, navigations {navigations:?}");
    assert!(
        !external.is_empty() || !navigations.is_empty(),
        "the attempt left no trace: {:?}",
        rig.events()
    );
    for event in external.iter().chain(&navigations) {
        assert_eq!(
            flag(std::slice::from_ref(event), "cancel_before"),
            Some(true),
            "{event}"
        );
    }
}

#[test]
fn script_dialogs_are_off() {
    let rig = Rig::new(|path, _| match path {
        "/dialogs" => Some(page(
            "alert('x');await b('after-alert');confirm('x');await b('after-confirm');prompt('x');",
        )),
        _ => None,
    });
    rig.run("/dialogs");
    assert!(
        rig.ran("after-alert") && rig.ran("after-confirm"),
        "a dialog held the page"
    );
    let settings = rig.events_with("settings");
    assert_eq!(flag(&settings, "dialogs"), Some(false), "{settings:?}");
}

#[test]
fn a_login_request_is_cancelled() {
    let rig = Rig::new(|path, _| match path {
        "/login" => Some(page(
            "const r=await fetch('/auth').then((x)=>x.status,()=>0);await b('after-fetch-'+r);\
             const f=document.createElement('iframe');f.src='/auth';document.body.append(f);await sleep(1500);",
        )),
        "/auth" => Some(Reply::of(401, "text/plain", b"no").with("WWW-Authenticate", "Basic realm=\"test\"")),
        _ => None,
    });
    rig.run("/login");
    assert!(rig.ran("after-fetch-"));
    all_true(&rig, "login", "cancel_before");
    assert!(
        rig.site
            .requests()
            .iter()
            .all(|request| !request.head.to_ascii_lowercase().contains("authorization:")),
        "an answer to a login request was sent"
    );
}

// ---- other features, private mode, crash reports

#[test]
fn the_other_features_are_off() {
    let rig = Rig::new(|path, _| match path {
        "/features" => Some(page(
            "const w=window.chrome&&window.chrome.webview;\
             await b('post-'+(w?typeof w.postMessage:'undefined'));\
             await b('host-'+(w?typeof w.hostObjects:'undefined'));",
        )),
        _ => None,
    });
    rig.run("/features");
    let settings = rig.events_with("settings");
    for off in [
        "dev_tools",
        "host_objects",
        "web_message",
        "context_menus",
        "accelerator_keys",
        "autofill",
        "passwords",
        "error_page",
        "dialogs",
    ] {
        assert_eq!(flag(&settings, off), Some(false), "{off} is on: {settings:?}");
    }
    assert_eq!(flag(&settings, "scripts"), Some(true), "scripts must stay on");
    // The page still sees `chrome.webview` and its two doors, but they lead nowhere: Bridge sets up
    // no host object and reads no message. The switches above are what the runtime reports.
    assert!(
        rig.ran("post-function") || rig.ran("post-undefined"),
        "the page never looked"
    );
}

#[test]
fn pages_are_private() {
    let rig = Rig::new(|_, _| None);
    // The page does not matter: the profile does.
    let _page = rig.open(&rig.site.url("/missing"));
    assert!(wait(Duration::from_secs(20), || !rig
        .events_with("settings")
        .is_empty()));
    assert_eq!(flag(&rig.events_with("settings"), "in_private"), Some(true));
}

#[test]
fn nothing_is_kept_between_runs() {
    let mut rig = Rig::new(|path, _| match path {
        "/set" => Some(page(
            "document.cookie='k=v;max-age=3600;path=/';localStorage.setItem('k','v');\
             await b('set-cookie-'+document.cookie.includes('k=v'));\
             await b('set-storage-'+(localStorage.getItem('k')==='v'));await sleep(500);",
        )),
        "/get" => Some(page(
            "await b('cookie-'+document.cookie.includes('k=v'));await b('storage-'+(localStorage.getItem('k')==='v'));",
        )),
        _ => None,
    });
    rig.run("/set");
    assert!(
        rig.ran("set-cookie-true") && rig.ran("set-storage-true"),
        "the page cannot keep anything at all"
    );
    rig.site.log.lock().unwrap().clear();
    rig.restart(|_| {});
    rig.run("/get");
    assert!(rig.ran("cookie-false"), "a cookie came back");
    assert!(rig.ran("storage-false"), "local storage came back");
}

#[test]
fn crash_reports_are_not_sent() {
    let options = browser_guard::environment_options("--x");
    let mut enabled = BOOL::default();
    // SAFETY: plain call; the flag is valid for writes.
    unsafe {
        options
            .cast::<ICoreWebView2EnvironmentOptions3>()
            .expect("options 3")
            .IsCustomCrashReportingEnabled(&raw mut enabled)
            .expect("read");
    }
    assert!(enabled.as_bool(), "the browser reports crashes to its maker");
}

// ---- the user data folder

#[test]
fn the_data_folder_is_emptied_at_start() {
    let mut rig = Rig::new(|_, _| None);
    // The first start made the folder.
    assert!(wait(Duration::from_secs(5), || rig
        .folder
        .join(".moonbase-browser-data")
        .exists()));
    rig.restart(|folder| {
        std::fs::create_dir_all(folder.join("old").join("deeper")).expect("dirs");
        std::fs::write(folder.join("old").join("deeper").join("kept.txt"), "x").expect("file");
        std::fs::write(folder.join("left-over.txt"), "x").expect("file");
    });
    assert!(
        wait(Duration::from_secs(10), || !rig.folder.join("left-over.txt").exists()
            && !rig.folder.join("old").exists()),
        "what an earlier run left is still there"
    );
}

#[test]
fn only_an_own_folder_is_emptied() {
    let base = scratch("own");
    // A folder that was never ours.
    let foreign = base.join("foreign");
    std::fs::create_dir_all(&foreign).expect("dir");
    std::fs::write(foreign.join("precious.txt"), "x").expect("file");
    let error = prepare_data_folder(&foreign).expect_err("a foreign folder is refused");
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    assert!(foreign.join("precious.txt").exists(), "a foreign file was removed");
    // A new folder, and an empty one, become ours.
    let fresh = base.join("fresh");
    prepare_data_folder(&fresh).expect("a new folder");
    assert!(fresh.join(".moonbase-browser-data").exists());
    let empty = base.join("empty");
    std::fs::create_dir_all(&empty).expect("dir");
    prepare_data_folder(&empty).expect("an empty folder");
    // Ours is emptied, the marker stays.
    std::fs::create_dir_all(fresh.join("a").join("b")).expect("dirs");
    std::fs::write(fresh.join("a").join("b").join("c.txt"), "x").expect("file");
    std::fs::write(fresh.join("d.txt"), "x").expect("file");
    prepare_data_folder(&fresh).expect("own folder");
    let left: Vec<String> = std::fs::read_dir(&fresh)
        .expect("read")
        .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left, [".moonbase-browser-data"]);
    // Paths that are never emptied.
    for bad in [
        "",
        "data",
        "relative\\folder",
        "C:\\",
        "\\",
        "C:",
        "C:\\..\\x",
        "C:\\a\\..\\b",
    ] {
        let error = prepare_data_folder(Path::new(bad)).expect_err(bad);
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{bad:?}");
    }
    remove_folder(&base);
}

/// `mklink /J`: a junction needs no privilege.
fn junction(link: &Path, target: &Path) {
    use std::os::windows::process::CommandExt;
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .current_dir(link.parent().expect("parent"))
        .creation_flags(0x0800_0000)
        .stdout(std::process::Stdio::null())
        .status()
        .expect("cmd");
    assert!(status.success(), "no junction");
}

#[test]
fn links_out_of_the_folder_are_not_followed() {
    let base = scratch("links");
    let outside = base.join("outside");
    std::fs::create_dir_all(outside.join("inner")).expect("dirs");
    std::fs::write(outside.join("precious.txt"), "x").expect("file");
    std::fs::write(outside.join("inner").join("precious2.txt"), "x").expect("file");
    // A link inside our folder: the link goes, what it points at stays.
    let own = base.join("own");
    std::fs::create_dir_all(&own).expect("dir");
    prepare_data_folder(&own).expect("own");
    junction(&own.join("link"), &outside);
    std::fs::write(own.join("plain.txt"), "x").expect("file");
    prepare_data_folder(&own).expect("emptied");
    assert!(!own.join("link").exists() && !own.join("plain.txt").exists());
    assert!(outside.join("precious.txt").exists(), "the link was followed");
    assert!(
        outside.join("inner").join("precious2.txt").exists(),
        "the link was followed"
    );
    // Our folder itself is a link to a place that holds the marker: nothing is touched.
    std::fs::write(outside.join(".moonbase-browser-data"), "").expect("marker");
    let linked = base.join("linked");
    junction(&linked, &outside);
    let error = prepare_data_folder(&linked).expect_err("a linked folder is refused");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert!(outside.join("precious.txt").exists(), "the folder link was followed");
    // The junction first, so that removing the base cannot follow it.
    let _ = std::fs::remove_dir(&linked);
    remove_folder(&base);
}

// ---- Bridge's own port

/// Every way a page can ask for something, at each spelling of the local computer.
const REACH: &str = "const BP=BRIDGE_PORT;\
const hosts=['127.0.0.1','localhost','LOCALHOST','127.1','2130706433','0x7f.0.0.1','0.0.0.0','[::1]'];\
const kinds={\
 fetch:(u)=>fetch(u+'fetch',{mode:'no-cors'}),\
 cors:(u)=>fetch(u+'cors'),\
 post:(u)=>fetch(u+'post',{method:'POST',mode:'no-cors',body:'x'}),\
 xhr:(u)=>new Promise((r)=>{const x=new XMLHttpRequest();x.open('GET',u+'xhr');x.onloadend=r;x.send()}),\
 img:(u)=>new Promise((r)=>{const i=new Image();i.onload=i.onerror=r;i.src=u+'img'}),\
 script:(u)=>new Promise((r)=>{const e=document.createElement('script');e.onload=e.onerror=r;e.src=u+'script';document.head.append(e)}),\
 css:(u)=>new Promise((r)=>{const e=document.createElement('link');e.rel='stylesheet';e.onload=e.onerror=r;e.href=u+'css';document.head.append(e)}),\
 video:(u)=>new Promise((r)=>{const v=document.createElement('video');v.muted=true;v.preload='auto';v.onerror=v.onloadedmetadata=r;v.src=u+'video'}),\
 iframe:(u)=>new Promise((r)=>{const f=document.createElement('iframe');f.onload=r;f.src=u+'iframe';document.body.append(f)}),\
 beacon:(u)=>navigator.sendBeacon(u+'beacon','x'),\
 sse:(u)=>{const e=new EventSource(u+'sse');setTimeout(()=>e.close(),300)},\
 worker:(u)=>{try{new Worker(u+'worker')}catch(e){}},\
 module:(u)=>import(u+'module').catch(()=>0),\
 form:(u)=>new Promise((r)=>{const f=document.createElement('iframe');f.name='sink'+Math.random();document.body.append(f);\
   const m=document.createElement('form');m.method='POST';m.action=u+'form';m.target=f.name;document.body.append(m);m.submit();setTimeout(r,300)}),\
};\
const only=ONLY;\
for(const h of hosts){const u='http://'+h+':'+BP+'/leak-'+h.replace(/[^a-z0-9]/gi,'_')+'-';\
 await Promise.all(Object.entries(kinds).filter(([k])=>!only||only.includes(k)).map(([k,f])=>\
   Promise.race([Promise.resolve().then(()=>f(u)).catch(()=>0),sleep(1500)])))}\
await sleep(1000);";

fn reach_page(ports: Ports, only: &str) -> Reply {
    page(
        &REACH
            .replace("BRIDGE_PORT", &ports.bridge.to_string())
            .replace("ONLY", only),
    )
}

/// No request came to Bridge's port. A bare connection without a request may (Chromium opens a
/// connection ahead of a request), and is only printed.
fn assert_bridge_untouched(rig: &Rig, what: &str) {
    let requests = rig.bridge.requests();
    eprintln!(
        "{what}: {} bare connections, {} requests",
        rig.bridge.connections(),
        requests.len()
    );
    assert!(
        requests.is_empty(),
        "{what}: Bridge's port was asked {} times: {:?}",
        requests.len(),
        requests.iter().map(|request| request.path.clone()).collect::<Vec<_>>()
    );
}

#[test]
fn bridges_port_cannot_be_reached_by_a_page() {
    let rig = Rig::new(|path, ports| (path == "/reach").then(|| reach_page(ports, "null")));
    rig.run("/reach");
    assert_bridge_untouched(&rig, "a page");
}

/// KNOWN GAP, measured: a WebSocket (`ws:` and `wss:`) to Bridge's port never reaches the request
/// filter, so the page rules do not stop it. Only Bridge's own `Origin` check does. Run it on purpose
/// with `--ignored` to see the requests that arrive.
#[test]
#[ignore = "known gap: WebView2 does not show WebSocket handshakes to the request filter"]
fn a_websocket_cannot_reach_bridges_port() {
    let rig = Rig::new(|path, ports| match path {
        "/socket" => Some(page(&format!(
            "for(const u of ['ws://127.0.0.1:{p}/ws','ws://localhost:{p}/ws','wss://127.0.0.1:{p}/ws']){{\
               try{{const s=new WebSocket(u);await sleep(600);s.close()}}catch(e){{}}}}await sleep(500);",
            p = ports.bridge
        ))),
        _ => None,
    });
    rig.run("/socket");
    assert_bridge_untouched(&rig, "a WebSocket");
}

#[test]
fn a_redirect_to_bridges_port_is_not_followed() {
    let rig = Rig::new(|path, ports| match path {
        "/redirects" => Some(page(
            "const r='/redir';\
             const f=document.createElement('iframe');f.src=r;document.body.append(f);\
             const i=new Image();i.src=r;\
             const s=document.createElement('script');s.src=r;document.head.append(s);\
             const c=document.createElement('link');c.rel='stylesheet';c.href=r;document.head.append(c);\
             await fetch(r,{mode:'no-cors'}).catch(()=>0);await fetch(r).catch(()=>0);\
             await new Promise((d)=>{const x=new XMLHttpRequest();x.open('GET',r);x.onloadend=d;x.send()});\
             await sleep(2000);",
        )),
        "/redir" => Some(Reply::redirect(&format!(
            "http://127.0.0.1:{}/redirected",
            ports.bridge
        ))),
        _ => None,
    });
    rig.run("/redirects");
    assert!(rig.site.saw("/redir"), "the redirect was never asked for");
    assert_bridge_untouched(&rig, "a redirect");
}

#[test]
fn a_preflight_does_not_reach_bridges_port() {
    let rig = Rig::new(|path, ports| match path {
        "/preflight" => Some(page(&format!(
            "await fetch('http://127.0.0.1:{p}/x',{{method:'PUT',headers:{{'X-Test':'1'}}}}).catch(()=>0);await sleep(1000);",
            p = ports.bridge
        ))),
        _ => None,
    });
    rig.run("/preflight");
    assert_bridge_untouched(&rig, "a preflight");
}
