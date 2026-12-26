//! What the tests of the browser engine share: pages served from 127.0.0.1, a second server that
//! plays Bridge and counts every connection, a host with its own data folder, and Bridge's log.
//!
//! The tests need the engine, which is no part of this repository: `just test-browser` runs them.
//! They look for it in `MOONBASE_BROWSER_ENGINE`, and for the helper beside the test programs.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::browser::{BrowserHost, EngineFolder, EngineVerdict, Timing};
use super::helper_program::HelperProgram;
use crate::browser::{BrowserKey, BrowserSettings, check_address};
use crate::frame::{FramePixels, VideoFrame};
use crate::live::{LiveSink, LiveSource, LiveStatus};
use crate::manager::Session;
use crate::visual_sound::VisualSounds;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---- servers

pub(super) struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Reply {
    pub(super) fn html(body: &str) -> Self {
        Self::of(200, "text/html", body.as_bytes())
    }

    pub(super) fn of(status: u16, content_type: &str, body: &[u8]) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".to_owned(), content_type.to_owned())],
            body: body.to_vec(),
        }
    }

    pub(super) fn redirect(to: &str) -> Self {
        Self {
            status: 302,
            headers: vec![("Location".to_owned(), to.to_owned())],
            body: Vec::new(),
        }
    }

    pub(super) fn with(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }
}

#[derive(Clone)]
pub(super) struct Request {
    pub(super) path: String,
    pub(super) head: String,
}

type Handler = dyn Fn(&str, u16) -> Reply + Send + Sync;

pub(super) struct Server {
    pub(super) port: u16,
    log: Arc<Mutex<Vec<Request>>>,
    connections: Arc<AtomicUsize>,
}

impl Server {
    /// Answers every request with `handler(path, port of this server)`. The path `/hang` never gets an answer.
    pub(super) fn start(handler: impl Fn(&str, u16) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("address").port();
        let log: Arc<Mutex<Vec<Request>>> = Arc::default();
        let connections = Arc::new(AtomicUsize::new(0));
        let handler: Arc<Handler> = Arc::new(handler);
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

    pub(super) fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    pub(super) fn requests(&self) -> Vec<Request> {
        lock(&self.log).clone()
    }

    pub(super) fn requests_for(&self, path: &str) -> Vec<Request> {
        let mut requests = self.requests();
        requests.retain(|request| request.path == path);
        requests
    }

    /// Whether a request for a path that starts with `prefix` came.
    pub(super) fn saw(&self, prefix: &str) -> bool {
        self.requests().iter().any(|request| request.path.starts_with(prefix))
    }

    pub(super) fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

fn serve(mut stream: TcpStream, handler: &Handler, port: u16, seen: &Mutex<Vec<Request>>) {
    let mut buffer = [0_u8; 8192];
    let read = stream.read(&mut buffer).unwrap_or(0);
    if read == 0 {
        return;
    }
    let head = String::from_utf8_lossy(&buffer[..read]).into_owned();
    let path = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
    lock(seen).push(Request {
        path: path.clone(),
        head,
    });
    if path == "/hang" {
        std::thread::sleep(Duration::from_secs(60));
        return;
    }
    let reply = handler(&path, port);
    let mut text = format!(
        "HTTP/1.1 {} X\r\nContent-Length: {}\r\nConnection: close\r\n",
        reply.status,
        reply.body.len()
    );
    if !reply.headers.iter().any(|(name, _)| name == "Cache-Control") {
        text.push_str("Cache-Control: no-store\r\n");
    }
    for (name, value) in &reply.headers {
        let _ = write!(text, "{name}: {value}\r\n");
    }
    text.push_str("\r\n");
    let _ = stream.write_all(text.as_bytes());
    let _ = stream.write_all(&reply.body);
}

// ---- pages

const PRELUDE: &str = "const b=(n)=>fetch('/b/'+n+'?'+Math.random(),{cache:'no-store'}).then(()=>1,()=>0);\
const sleep=(ms)=>new Promise(r=>setTimeout(r,ms));";

/// A page whose script sends `before`, runs, and sends `done`.
pub(super) fn page(script: &str) -> Reply {
    Reply::html(&format!(
        "<!doctype html><body style=\"margin:0\"><script>{PRELUDE}\
         (async()=>{{await b('before');{script}\nawait b('done')}})()</script></body>"
    ))
}

#[derive(Clone, Copy)]
pub(super) struct Ports {
    pub(super) site: u16,
    pub(super) bridge: u16,
}

// ---- the log

/// Everything this process logged at the level a user sees.
static LOG: LazyLock<Arc<Mutex<Vec<u8>>>> = LazyLock::new(Arc::default);

struct LogWriter;

impl Write for LogWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        lock(&LOG).extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// From here on [`log`] has what this process logs.
pub(super) fn collect_log() {
    let _ = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(|| LogWriter)
        .try_init();
}

pub(super) fn log() -> String {
    String::from_utf8_lossy(&lock(&LOG)).into_owned()
}

// ---- the rig

pub(super) fn settings(data_folder: &Path, bridge_port: u16, sounds: &VisualSounds) -> BrowserSettings {
    let engine = std::env::var_os("MOONBASE_BROWSER_ENGINE").expect("MOONBASE_BROWSER_ENGINE: run `just test-browser`");
    // Cargo puts test programs somewhere below the folder of the programs.
    let program = std::env::current_exe()
        .expect("own path")
        .ancestors()
        .map(|folder| folder.join("moonbase-bridge-browser"))
        .find(|program| program.is_file())
        .expect("the helper is not built: run `just test-browser`");
    let verdict = EngineVerdict::default();
    verdict.runs();
    BrowserSettings {
        program: HelperProgram::open(program).expect("the helper"),
        engine: EngineFolder::new(engine),
        verdict,
        data_folder: data_folder.to_owned(),
        bridge_port,
        sounds: sounds.clone(),
    }
}

pub(super) struct Rig {
    host: Option<BrowserHost>,
    /// The site that serves the pages.
    pub(super) site: Server,
    /// What the pages must not reach.
    pub(super) bridge: Server,
    timing: Timing,
    /// Where the pages play.
    pub(super) sounds: VisualSounds,
    pub(super) folder: PathBuf,
    base: tempfile::TempDir,
}

pub(super) struct Opened {
    pub(super) session: Option<Box<dyn Session>>,
    pub(super) source: LiveSource,
}

impl Rig {
    /// `pages(path, ports)` is what the site serves; `/b/...` is always an empty 200.
    pub(super) fn new(pages: impl Fn(&str, Ports) -> Option<Reply> + Send + Sync + 'static) -> Self {
        Self::with_timing(Timing::default(), pages)
    }

    pub(super) fn with_timing(
        timing: Timing,
        pages: impl Fn(&str, Ports) -> Option<Reply> + Send + Sync + 'static,
    ) -> Self {
        collect_log();
        // The Bridge of these tests: it answers anything, and lets any page read the answer.
        let bridge = Server::start(|_, _| {
            Reply::of(200, "text/plain", b"bridge")
                .with("Access-Control-Allow-Origin", "*")
                .with("Access-Control-Allow-Headers", "*")
                .with("Access-Control-Allow-Methods", "*")
        });
        let bridge_port = bridge.port;
        let site = Server::start(move |path, site| {
            if path.starts_with("/b/") {
                return Reply::of(200, "text/plain", b"");
            }
            let ports = Ports {
                site,
                bridge: bridge_port,
            };
            pages(path, ports).unwrap_or_else(|| Reply::of(404, "text/plain", b""))
        });
        let base = tempfile::tempdir().expect("folder");
        let folder = base.path().join("browser");
        let sounds = VisualSounds::default();
        let host =
            BrowserHost::start(settings(&folder, bridge_port, &sounds), timing).expect("the browser thread starts");
        Self {
            host: Some(host),
            site,
            bridge,
            timing,
            sounds,
            folder,
            base,
        }
    }

    pub(super) fn host(&self) -> &BrowserHost {
        self.host.as_ref().expect("host")
    }

    pub(super) fn end(&mut self) {
        drop(self.host.take());
    }

    /// Ends the browser and starts a new one on the same folder. `between` runs while none is up.
    pub(super) fn restart(&mut self, between: impl FnOnce(&Path)) {
        self.end();
        between(&self.folder);
        self.host = Some(
            BrowserHost::start(settings(&self.folder, self.bridge.port, &self.sounds), self.timing)
                .expect("the browser thread starts"),
        );
    }

    /// A new browser with its own copy of the helper, which a test may replace.
    pub(super) fn own_helper(&mut self) -> PathBuf {
        self.end();
        let mut settings = settings(&self.folder, self.bridge.port, &self.sounds);
        let copy = self.base.path().join("moonbase-bridge-browser");
        std::fs::copy(settings.program.path(), &copy).expect("copy");
        settings.program = HelperProgram::open(&copy).expect("the helper");
        self.host = Some(BrowserHost::start(settings, self.timing).expect("the browser thread starts"));
        copy
    }

    pub(super) fn key(&self, url: &str) -> BrowserKey {
        BrowserKey {
            url: check_address(url, self.bridge.port).expect("address"),
            width: 200,
            height: 100,
            refresh_on_activate: false,
            interval_ms: None,
            bypass_cache: false,
        }
    }

    pub(super) fn open_key(&self, key: &BrowserKey) -> Opened {
        let (sink, source) = LiveSink::new();
        let session = self.host().open(key, sink).expect("the page opens");
        Opened {
            session: Some(session),
            source,
        }
    }

    pub(super) fn open_url(&self, url: &str) -> Opened {
        self.open_key(&self.key(url))
    }

    pub(super) fn open(&self, path: &str) -> Opened {
        self.open_url(&self.site.url(path))
    }

    /// Opens a page of the site, waits until it sent `done`, and a little longer for requests still
    /// on their way.
    pub(super) fn run(&self, path: &str) -> Opened {
        let finished = || {
            self.site
                .requests()
                .iter()
                .filter(|request| request.path.starts_with("/b/done"))
                .count()
        };
        let before = finished();
        let opened = self.open(path);
        assert!(
            wait(Duration::from_secs(40), || finished() > before),
            "the page {path} never finished; status {:?}; log:\n{}",
            opened.status(),
            log()
        );
        std::thread::sleep(Duration::from_millis(500));
        opened
    }

    /// Whether the page sent this beacon.
    pub(super) fn ran(&self, beacon: &str) -> bool {
        self.site.saw(&format!("/b/{beacon}"))
    }

    pub(super) fn beacons(&self) -> Vec<String> {
        let mut paths: Vec<String> = self.site.requests().into_iter().map(|request| request.path).collect();
        paths.retain(|path| path.starts_with("/b/"));
        paths
    }
}

impl Opened {
    pub(super) fn status(&self) -> LiveStatus {
        self.source.status.borrow().clone()
    }

    pub(super) fn frame(&self) -> Option<Arc<VideoFrame>> {
        self.source.frames.borrow().clone()
    }

    pub(super) fn failure_code(&self) -> Option<&'static str> {
        match self.status() {
            LiveStatus::Failed(error) => Some(error.code),
            _ => None,
        }
    }

    pub(super) fn is_live(&self) -> bool {
        matches!(self.status(), LiveStatus::Live) && self.frame().is_some()
    }

    pub(super) fn consumers(&self, count: usize) {
        self.session.as_ref().expect("session").consumers_changed(count);
    }

    pub(super) fn pixel(&self, x: usize, y: usize) -> Option<[u8; 4]> {
        self.frame().map(|frame| bgra(&frame, x, y))
    }
}

pub(super) fn bgra(frame: &VideoFrame, x: usize, y: usize) -> [u8; 4] {
    let FramePixels::Cpu { data, planes, .. } = &frame.pixels else {
        panic!("a page came through the graphics card");
    };
    let at = y * planes[0].stride + x * 4;
    data[at..at + 4].try_into().expect("a pixel")
}

pub(super) fn wait(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + limit;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

// ---- processes

/// The processes below `root`: the number and the command line.
pub(super) fn descendants(root: u32) -> Vec<(u32, String)> {
    let mut parents: Vec<(u32, u32)> = Vec::new();
    for entry in std::fs::read_dir("/proc").expect("/proc").flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        // The name can hold spaces and brackets; the parent is the second field after it.
        let parent = stat
            .rsplit_once(") ")
            .and_then(|(_, rest)| rest.split(' ').nth(1))
            .and_then(|parent| parent.parse().ok());
        if let Some(parent) = parent {
            parents.push((pid, parent));
        }
    }
    let mut below = HashSet::from([root]);
    loop {
        let before = below.len();
        for (pid, parent) in &parents {
            if below.contains(parent) {
                below.insert(*pid);
            }
        }
        if below.len() == before {
            break;
        }
    }
    below.remove(&root);
    below
        .into_iter()
        .map(|pid| {
            let line = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
            (pid, String::from_utf8_lossy(&line).replace('\0', " "))
        })
        .collect()
}

/// The processes of the engine that draw pages.
pub(super) fn renderers(rig: &Rig) -> Vec<u32> {
    let Some(helper) = rig.host().helper() else {
        return Vec::new();
    };
    descendants(helper)
        .into_iter()
        .filter(|(_, line)| line.contains("--type=renderer"))
        .map(|(pid, _)| pid)
        .collect()
}

/// Whether the process is there and has not ended.
pub(super) fn runs(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| stat.rsplit_once(") ").map(|(_, rest)| !rest.starts_with(['Z', 'X'])))
        .unwrap_or(false)
}

pub(super) fn signal(pid: u32, signal: rustix::process::Signal) {
    let pid = rustix::process::Pid::from_raw(pid.cast_signed()).expect("a process number");
    let _ = rustix::process::kill_process(pid, signal);
}
