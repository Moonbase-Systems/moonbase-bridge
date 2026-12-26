//! Tests of the browser engine against small pages served from 127.0.0.1 by the test itself.
//!
//! The pages are drawn in a window that is never shown, and none of them has sound. The tests run one
//! at a time by themselves, with the lock of the page rules' tests: they count the processes of this
//! test program. Every test makes its own user data folder under `%LOCALAPPDATA%` and removes it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, GENERIC_ALL, HMODULE};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_FENCE_FLAG_SHARED, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
    ID3D11Device5, ID3D11Fence,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
use windows::core::Interface;

use super::browser::{BrowserHost, Timing};
use crate::browser::{BROWSER_CRASHED, BrowserKey, BrowserSettings, PAGE_FAILED, check_address};
use crate::frame::{FramePixels, GpuShare, NtHandle, SLOTS, VideoFrame};
use crate::live::{CapturePath, CpuReason, LiveSink, LiveSource, LiveStatus};
use crate::manager::Session;

// ---- pages

const COLOURS: &str = r#"<!doctype html><body style="margin:0;background:transparent;overflow:hidden">
<div style="position:absolute;left:0;top:0;width:50px;height:100px;background:rgb(255,0,0)"></div>
<div style="position:absolute;left:50px;top:0;width:50px;height:100px;background:rgb(0,255,0)"></div>
<div style="position:absolute;left:100px;top:0;width:50px;height:100px;background:rgba(255,0,0,.5)"></div>
</body>"#;

const ANIMATED: &str = r#"<!doctype html><body style="margin:0;background:transparent;overflow:hidden">
<div id=b style="position:absolute;top:30px;width:30px;height:30px;background:rgb(0,0,255)"></div>
<script>let n=0;function f(){n++;document.getElementById('b').style.left=(n*3%170)+'px';requestAnimationFrame(f)}
requestAnimationFrame(f)</script></body>"#;

/// Still, until it changes once, 2.5 s after it loaded.
const CHANGES_ONCE: &str = r#"<!doctype html><body style="margin:0;background:transparent;overflow:hidden">
<div id=b style="position:absolute;left:0;top:0;width:200px;height:100px;background:rgb(255,0,0)"></div>
<script>setTimeout(()=>{document.getElementById('b').style.background='rgb(0,255,0)'},2500)</script></body>"#;

/// A red patch (green from the second request on) that tells which document is shown, and a block that
/// moves, so frames never stop.
const NUMBERED: &str = r#"<!doctype html><body style="margin:0;background:transparent;overflow:hidden">
<div style="position:absolute;left:0;top:0;width:50px;height:100px;background:rgb(__C__)"></div>
<div id=b style="position:absolute;top:30px;width:30px;height:30px;background:rgb(0,0,255)"></div>
<script>let n=0;function f(){n++;document.getElementById('b').style.left=(60+n*3%120)+'px';requestAnimationFrame(f)}
requestAnimationFrame(f)</script></body>"#;

/// Animated, and after 1.5 s its script never returns.
const HANGS: &str = r#"<!doctype html><body style="margin:0;background:transparent;overflow:hidden">
<div id=b style="position:absolute;top:30px;width:30px;height:30px;background:rgb(0,0,255)"></div>
<script>let n=0;function f(){n++;document.getElementById('b').style.left=(n*3%170)+'px';requestAnimationFrame(f)}
requestAnimationFrame(f);setTimeout(()=>{for(;;){}},1500)</script></body>"#;

/// Animated, and after 1.5 s busy for 3 s: slow, not stuck.
const SLOW: &str = r#"<!doctype html><body style="margin:0;background:transparent;overflow:hidden">
<div id=b style="position:absolute;top:30px;width:30px;height:30px;background:rgb(0,0,255)"></div>
<script>let n=0;function f(){n++;document.getElementById('b').style.left=(n*3%170)+'px';requestAnimationFrame(f)}
requestAnimationFrame(f);setTimeout(()=>{const t=Date.now();while(Date.now()-t<3000){}},1500)</script></body>"#;

// ---- a server

struct Server {
    port: u16,
    /// Every request: its path and its text.
    requests: Arc<Mutex<Vec<(String, String)>>>,
}

impl Server {
    /// Serves `pages` by path. `/hang` takes the request and never answers.
    fn start(pages: &[(&'static str, &'static str)]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("address").port();
        let pages: Vec<(&'static str, &'static str)> = pages.to_vec();
        let held: Arc<Mutex<Vec<TcpStream>>> = Arc::default();
        let requests: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let log = Arc::clone(&requests);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (pages, held, log) = (pages.clone(), Arc::clone(&held), Arc::clone(&log));
                std::thread::spawn(move || {
                    let mut stream = stream;
                    let mut request = [0_u8; 4096];
                    let read = stream.read(&mut request).unwrap_or(0);
                    let text = String::from_utf8_lossy(&request[..read]).into_owned();
                    let path = text.split_whitespace().nth(1).unwrap_or("/").to_owned();
                    let ordinal = {
                        let mut log = log.lock().expect("log");
                        log.push((path.clone(), text.clone()));
                        log.iter().filter(|(known, _)| *known == path).count()
                    };
                    if path == "/hang" {
                        held.lock().expect("held").push(stream);
                        return;
                    }
                    let reply = match pages.iter().find(|(known, _)| *known == path) {
                        Some((_, body)) => {
                            // The first document is red, every later one green.
                            let body = body.replace("__C__", if ordinal == 1 { "255,0,0" } else { "0,255,0" });
                            let cache = if path == "/cached" { "max-age=3600" } else { "no-store" };
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nCache-Control: {cache}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            )
                        }
                        None => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned(),
                    };
                    let _ = stream.write_all(reply.as_bytes());
                });
            }
        });
        Self { port, requests }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    /// The requests for `path` so far.
    fn requests_for(&self, path: &str) -> Vec<String> {
        self.requests
            .lock()
            .expect("log")
            .iter()
            .filter(|(known, _)| known == path)
            .map(|(_, text)| text.clone())
            .collect()
    }
}

/// An address nothing listens on.
fn closed_port_url(path: &str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("address").port();
    drop(listener);
    format!("http://127.0.0.1:{port}{path}")
}

// ---- the rig

static FOLDERS: AtomicU32 = AtomicU32::new(0);

struct Rig {
    host: Option<BrowserHost>,
    server: Server,
    folder: PathBuf,
    /// Last, so that the next test starts after this one is gone: tests count the processes of
    /// this program.
    _serial: MutexGuard<'static, ()>,
}

struct Opened {
    session: Option<Box<dyn Session>>,
    source: LiveSource,
}

/// Holds the graphics adapter open for the whole test process, as the renderer of Bridge does. The
/// first Direct3D device of a process can take seconds on a busy PC; without this, every test pays
/// it on the browser thread, in the first capture.
fn keep_adapter_open() {
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice,
    };
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let (made, wait) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("adapter-keeper".to_owned())
            .spawn(move || {
                let mut device = None;
                // SAFETY: the out parameter is valid for writes.
                let _ = unsafe {
                    D3D11CreateDevice(
                        None,
                        D3D_DRIVER_TYPE_HARDWARE,
                        HMODULE::default(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                        None,
                        D3D11_SDK_VERSION,
                        Some(&raw mut device),
                        None,
                        None,
                    )
                };
                let _ = made.send(());
                // The device lives as long as the process.
                loop {
                    std::thread::park();
                }
            });
        if spawned.is_ok() {
            let _ = wait.recv();
        }
    });
}

impl Rig {
    fn new(timing: Timing) -> Self {
        keep_adapter_open();
        let serial = super::browser_guard_tests::SERIAL
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let folder = PathBuf::from(std::env::var("LOCALAPPDATA").expect("LOCALAPPDATA"))
            .join("Moonbase")
            .join("Bridge")
            .join("browser-test")
            .join(format!(
                "{}-{}",
                std::process::id(),
                FOLDERS.fetch_add(1, Ordering::Relaxed)
            ));
        let host = BrowserHost::start(
            BrowserSettings {
                data_folder: folder.clone(),
                bridge_port: 1,
                sounds: crate::VisualSounds::default(),
            },
            timing,
        )
        .expect("the browser thread starts");
        let server = Server::start(&[
            ("/colours", COLOURS),
            ("/animated", ANIMATED),
            ("/changes", CHANGES_ONCE),
            ("/numbered", NUMBERED),
            ("/cached", NUMBERED),
            ("/hangs", HANGS),
            ("/slow", SLOW),
        ]);
        Self {
            host: Some(host),
            server,
            folder,
            _serial: serial,
        }
    }

    fn host(&self) -> &BrowserHost {
        self.host.as_ref().expect("host")
    }

    fn key(url: &str, width: u32, height: u32) -> BrowserKey {
        BrowserKey {
            url: check_address(url, 1).expect("address"),
            width,
            height,
            refresh_on_activate: false,
            interval_ms: None,
            bypass_cache: false,
        }
    }

    fn open_url(&self, url: &str, width: u32, height: u32, share: Option<Arc<GpuShare>>) -> Opened {
        let (sink, source) = LiveSink::new();
        let session = self
            .host()
            .open(&Self::key(url, width, height), sink, share, CpuReason::GpuPathDisabled)
            .expect("the page opens");
        Opened {
            session: Some(session),
            source,
        }
    }

    fn open_key(&self, key: &BrowserKey, share: Option<Arc<GpuShare>>) -> Opened {
        let (sink, source) = LiveSink::new();
        let session = self
            .host()
            .open(key, sink, share, CpuReason::GpuPathDisabled)
            .expect("the page opens");
        Opened {
            session: Some(session),
            source,
        }
    }

    /// A key for a page of this rig's server, that asks for reloads as `settings` says.
    fn reloading(&self, path: &str, refresh: bool, interval_ms: Option<u32>, bypass: bool) -> BrowserKey {
        BrowserKey {
            refresh_on_activate: refresh,
            interval_ms,
            bypass_cache: bypass,
            ..Self::key(&self.server.url(path), 200, 100)
        }
    }

    fn open(&self, path: &str, width: u32, height: u32) -> Opened {
        self.open_url(&self.server.url(path), width, height, None)
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        drop(self.host.take());
        // The browser process may still hold its files for a moment.
        let end = Instant::now() + Duration::from_secs(10);
        while self.folder.exists() && std::fs::remove_dir_all(&self.folder).is_err() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(100));
        }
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
        std::thread::sleep(Duration::from_millis(5));
    }
}

impl Opened {
    fn frame(&self) -> Option<Arc<VideoFrame>> {
        self.source.frames.borrow().clone()
    }

    fn status(&self) -> LiveStatus {
        self.source.status.borrow().clone()
    }

    fn failure_code(&self) -> Option<&'static str> {
        match self.status() {
            LiveStatus::Failed(error) => Some(error.code),
            _ => None,
        }
    }
}

fn bgra(frame: &VideoFrame, x: usize, y: usize) -> [u8; 4] {
    let FramePixels::Cpu { data, planes, .. } = &frame.pixels else {
        panic!("a frame on the GPU has no pixels to read");
    };
    let at = y * planes[0].stride + x * 4;
    [data[at], data[at + 1], data[at + 2], data[at + 3]]
}

fn near(actual: [u8; 4], expected: [u8; 4], tolerance: u8) -> bool {
    actual.iter().zip(expected).all(|(a, e)| a.abs_diff(e) <= tolerance)
}

// ---- processes of this test program

fn process_table() -> Vec<(u32, u32, String)> {
    let mut table = Vec::new();
    // SAFETY: plain snapshot calls; the entry is valid for writes and sized as the API wants.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return table;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: u32::try_from(std::mem::size_of::<PROCESSENTRY32W>()).unwrap(),
            ..Default::default()
        };
        if Process32FirstW(snapshot, &raw mut entry).is_ok() {
            loop {
                let end = entry.szExeFile.iter().position(|&unit| unit == 0).unwrap_or(0);
                table.push((
                    entry.th32ProcessID,
                    entry.th32ParentProcessID,
                    String::from_utf16_lossy(&entry.szExeFile[..end]),
                ));
                if Process32NextW(snapshot, &raw mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
    }
    table
}

/// The processes below this one: the browser process, its helpers and the page renderers.
fn descendants() -> Vec<(u32, String)> {
    let table = process_table();
    let mut seen: HashSet<u32> = HashSet::from([std::process::id()]);
    let mut found = Vec::new();
    let mut grew = true;
    while grew {
        grew = false;
        for (pid, parent, name) in &table {
            if seen.contains(parent) && seen.insert(*pid) {
                found.push((*pid, name.clone()));
                grew = true;
            }
        }
    }
    found
}

/// Ends a process after checking it is below this test program: other programs on this PC use
/// `msedgewebview2.exe` too.
fn kill_own(pid: u32) {
    assert!(
        descendants().iter().any(|(found, _)| *found == pid),
        "process {pid} is not ours"
    );
    // SAFETY: plain calls on a process that was just found below this one.
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, false, pid).expect("open");
        let _ = TerminateProcess(handle, 1);
        let _ = CloseHandle(handle);
    }
}

fn webview_processes() -> usize {
    descendants()
        .iter()
        .filter(|(_, name)| name.eq_ignore_ascii_case("msedgewebview2.exe"))
        .count()
}

// ---- a fake renderer share

/// What the renderer gives capture: the card, and a fence that capture waits for before it
/// rewrites a slot. The fence is made here, on the default adapter.
fn fake_share() -> Arc<GpuShare> {
    let mut device: Option<ID3D11Device> = None;
    // SAFETY: the out parameter is valid for writes.
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&raw mut device),
            None,
            None,
        )
    }
    .expect("a device");
    let device = device.expect("a device");
    let dxgi: IDXGIDevice = device.cast().expect("dxgi");
    // SAFETY: plain calls on a live device.
    let luid = unsafe {
        dxgi.GetAdapter()
            .expect("adapter")
            .GetDesc()
            .expect("description")
            .AdapterLuid
    };
    let device5: ID3D11Device5 = device.cast().expect("device 5");
    let mut fence: Option<ID3D11Fence> = None;
    // SAFETY: the out parameter is valid for writes.
    unsafe { device5.CreateFence(0, D3D11_FENCE_FLAG_SHARED, &raw mut fence) }.expect("a fence");
    let fence = fence.expect("a fence");
    // SAFETY: plain call on a shared fence.
    let handle = unsafe { fence.CreateSharedHandle(None, GENERIC_ALL.0, None) }.expect("a handle");
    // The handle keeps the fence alive.
    Arc::new(GpuShare {
        luid_low: luid.LowPart,
        luid_high: luid.HighPart,
        read_done: Arc::new(NtHandle(handle.0 as isize)),
        counter: AtomicU64::new(0),
    })
}

// ---- tests

#[test]
fn a_page_delivers_its_colours() {
    let rig = Rig::new(Timing::default());
    let page = rig.open("/colours", 200, 100);
    assert!(
        wait(Duration::from_secs(20), || page.frame().is_some_and(|frame| near(
            bgra(&frame, 25, 50),
            [0, 0, 255, 255],
            3
        ))),
        "no frame with the red patch came; status {:?}",
        page.status()
    );
    let frame = page.frame().expect("a frame");
    assert_eq!((frame.width, frame.height), (200, 100));
    assert!(near(bgra(&frame, 25, 50), [0, 0, 255, 255], 3), "red");
    assert!(near(bgra(&frame, 75, 50), [0, 255, 0, 255], 3), "green");
    // Premultiplied: half red is R128 with A128 (trial P3).
    assert!(near(bgra(&frame, 125, 50), [0, 0, 128, 128], 3), "half red");
    // Nothing drawn: nothing at all.
    assert_eq!(bgra(&frame, 175, 50), [0, 0, 0, 0], "empty area");
    assert!(matches!(page.status(), LiveStatus::Live));
}

#[test]
fn a_page_that_does_not_load_fails() {
    let rig = Rig::new(Timing::default());
    let url = closed_port_url("/SECRET-token");
    let page = rig.open_url(&url, 200, 100, None);
    assert!(
        wait(Duration::from_secs(20), || page.failure_code().is_some()),
        "still {:?}",
        page.status()
    );
    assert_eq!(page.failure_code(), Some(PAGE_FAILED));
    assert!(page.frame().is_none(), "an error page is not a picture");
    let LiveStatus::Failed(error) = page.status() else {
        unreachable!()
    };
    assert!(!error.message.contains("SECRET"), "{}", error.message);
}

#[test]
fn a_page_that_never_finishes_fails() {
    let rig = Rig::new(Timing {
        load_timeout: Duration::from_secs(2),
        ..Timing::default()
    });
    let started = Instant::now();
    let page = rig.open("/hang", 200, 100);
    std::thread::sleep(Duration::from_millis(300));
    assert!(matches!(page.status(), LiveStatus::Starting), "{:?}", page.status());
    assert!(
        wait(Duration::from_secs(20), || page.failure_code().is_some()),
        "still {:?}",
        page.status()
    );
    assert_eq!(page.failure_code(), Some(PAGE_FAILED));
    assert!(
        started.elapsed() >= Duration::from_secs(2),
        "it failed before the time was up"
    );
    assert!(page.frame().is_none());
}

#[test]
fn a_page_whose_browser_is_slow_to_start_fails_in_time() {
    // The environment and the controller take a few hundred milliseconds. The twenty seconds
    // count from the opening of the page, so a page that never gets them fails on its own.
    let rig = Rig::new(Timing {
        load_timeout: Duration::from_millis(50),
        ..Timing::default()
    });
    let page = rig.open("/colours", 200, 100);
    assert!(
        wait(Duration::from_secs(20), || page.failure_code().is_some()),
        "still {:?}",
        page.status()
    );
    assert_eq!(page.failure_code(), Some(PAGE_FAILED));
    let LiveStatus::Failed(error) = page.status() else {
        unreachable!()
    };
    assert!(
        error.message.contains("did not open"),
        "it failed for another reason: {}",
        error.message
    );
    // The controller that arrives later does not bring the page back.
    std::thread::sleep(Duration::from_secs(2));
    assert!(matches!(page.status(), LiveStatus::Failed(_)), "{:?}", page.status());
    assert!(page.frame().is_none());
}

fn live_animated(rig: &Rig) -> Opened {
    let page = rig.open("/animated", 200, 100);
    assert!(
        wait(Duration::from_secs(20), || matches!(page.status(), LiveStatus::Live)
            && page.frame().is_some()),
        "the page did not come up; status {:?}",
        page.status()
    );
    page
}

fn kill_renderers(rig: &Rig) {
    let renderers = rig.host().renderers();
    assert!(!renderers.is_empty(), "no renderer found");
    for pid in renderers {
        kill_own(pid);
    }
}

#[test]
fn a_crashed_page_leaves_the_air() {
    let rig = Rig::new(Timing::default());
    let page = live_animated(&rig);
    kill_renderers(&rig);
    assert!(
        wait(Duration::from_secs(15), || page.failure_code().is_some()),
        "the page is still {:?}",
        page.status()
    );
    assert_eq!(page.failure_code(), Some(BROWSER_CRASHED));
    assert!(page.frame().is_none(), "the dead page is still on the air");
}

#[test]
fn no_frame_arrives_after_a_failure() {
    let rig = Rig::new(Timing::default());
    let page = live_animated(&rig);
    kill_renderers(&rig);
    assert!(wait(Duration::from_secs(15), || page.failure_code().is_some()));
    // The page drew at the frame rate of the monitor until a moment ago.
    let end = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < end {
        assert!(page.frame().is_none(), "a late frame put the dead page back on the air");
        assert_eq!(page.failure_code(), Some(BROWSER_CRASHED));
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Waits for a frame on the GPU path, and checks that the path is the GPU's.
fn gpu_frame(page: &Opened) -> Arc<VideoFrame> {
    assert!(
        wait(Duration::from_secs(20), || matches!(
            page.frame().as_deref(),
            Some(VideoFrame {
                pixels: FramePixels::Gpu(_),
                ..
            })
        )),
        "no frame on the GPU; status {:?}, path {:?}",
        page.status(),
        *page.source.path.borrow()
    );
    assert_eq!(*page.source.path.borrow(), CapturePath::Gpu);
    page.frame().expect("a frame")
}

#[test]
fn a_still_page_reaches_the_memory_path() {
    let rig = Rig::new(Timing::default());
    let page = rig.open_url(&rig.server.url("/colours"), 200, 100, Some(fake_share()));
    gpu_frame(&page);
    // The first frame may be the empty page: the red patch is painted a moment after
    // `DOMContentLoaded`, and later when the page opens in a private profile. The page must stand
    // still before the renderer gives up the texture, or the forced frame can be the empty one.
    std::thread::sleep(Duration::from_millis(1500));
    // The renderer cannot use the shared texture. The page stands still: no frame comes by itself.
    page.source.report_gpu_failure();
    assert!(
        wait(Duration::from_secs(5), || matches!(
            page.frame().as_deref(),
            Some(VideoFrame {
                pixels: FramePixels::Cpu { .. },
                ..
            })
        )),
        "the still page never switched to the memory path"
    );
    assert_eq!(*page.source.path.borrow(), CapturePath::Cpu(CpuReason::ShareFailed));
    assert!(near(bgra(&page.frame().expect("a frame"), 25, 50), [0, 0, 255, 255], 3));
}

#[test]
fn a_dropped_last_frame_is_sent_again() {
    let rig = Rig::new(Timing::default());
    let page = rig.open_url(&rig.server.url("/changes"), 200, 100, Some(fake_share()));
    let frame = gpu_frame(&page);
    let FramePixels::Gpu(shared) = &frame.pixels else {
        unreachable!()
    };
    // The renderer holds every slot while the page changes, once, and then stands still.
    let guard = Arc::clone(&shared.guard);
    for slot in 0..SLOTS {
        guard.in_use[slot].store(true, Ordering::Release);
    }
    std::thread::sleep(Duration::from_millis(200));
    let held = page.frame().expect("a frame").seq;
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(
        page.frame().expect("a frame").seq,
        held,
        "a frame went through a held slot"
    );
    for slot in 0..SLOTS {
        guard.in_use[slot].store(false, Ordering::Release);
    }
    assert!(
        wait(Duration::from_secs(5), || page
            .frame()
            .is_some_and(|frame| frame.seq > held)),
        "the frame that was dropped was never sent again"
    );
}

#[test]
fn closing_a_page_frees_its_processes() {
    let mut rig = Rig::new(Timing::default());
    let first = live_animated(&rig);
    let mut second = live_animated(&rig);
    let before = rig.host().renderers().len();
    assert!(before >= 2, "two pages have {before} renderers");
    drop(second.session.take());
    assert!(
        wait(Duration::from_secs(10), || rig.host().renderers().len() < before),
        "the renderer of the closed page is still there"
    );
    drop(first);
    drop(second);
    // The end of the host frees the browser process and the rest.
    drop(rig.host.take());
    assert!(
        wait(Duration::from_secs(15), || webview_processes() == 0),
        "{} browser processes are left",
        webview_processes()
    );
}

#[test]
fn a_second_host_starts_after_one_that_opened_no_page() {
    // The end of a browser thread that was the last COM apartment of the program unloaded the
    // composition library, and the next host crashed in `Compositor::new`. Its thread then never
    // ended, so the end of the host waited out its time.
    let mut rig = Rig::new(Timing::default());
    for round in 0..3 {
        std::thread::sleep(Duration::from_millis(200));
        let started = Instant::now();
        drop(rig.host.take());
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "round {round}: the browser thread took {:?} to end",
            started.elapsed()
        );
        rig.host = Some(
            BrowserHost::start(
                BrowserSettings {
                    data_folder: rig.folder.clone(),
                    bridge_port: 1,
                    sounds: crate::VisualSounds::default(),
                },
                Timing::default(),
            )
            .expect("the browser thread starts"),
        );
    }
    let page = rig.open("/colours", 200, 100);
    assert!(
        wait(Duration::from_secs(30), || page.frame().is_some()),
        "{:?}",
        page.status()
    );
}

#[test]
fn opening_a_page_does_not_wait_for_the_browser() {
    let rig = Rig::new(Timing::default());
    let started = Instant::now();
    let page = rig.open("/colours", 200, 100);
    let took = started.elapsed();
    assert!(took < Duration::from_millis(100), "open took {took:?}");
    assert!(matches!(page.status(), LiveStatus::Starting));
    // Dropping a session and the host do not wait either.
    let started = Instant::now();
    drop(page);
    assert!(started.elapsed() < Duration::from_millis(100), "drop waited");
}

#[test]
fn a_page_larger_than_4096_is_refused_at_once() {
    let rig = Rig::new(Timing::default());
    let (sink, _source) = LiveSink::new();
    let url = rig.server.url("/colours");
    let Err(error) = rig
        .host()
        .open(&Rig::key(&url, 4097, 100), sink, None, CpuReason::GpuPathDisabled)
    else {
        panic!("a page of 4097 pixels opened");
    };
    assert_eq!(error.code, "unsupported");
}

// ---- life cycle (S8)

const RED: [u8; 4] = [0, 0, 255, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];

/// The colour of the patch that tells the document, if a frame is there.
fn patch(page: &Opened) -> Option<[u8; 4]> {
    page.frame().map(|frame| bgra(&frame, 25, 50))
}

fn live_patch(page: &Opened, colour: [u8; 4]) {
    assert!(
        wait(Duration::from_secs(20), || patch(page)
            .is_some_and(|got| near(got, colour, 3))),
        "no frame with the expected patch; status {:?}, patch {:?}",
        page.status(),
        patch(page)
    );
}

#[test]
fn a_reload_on_return_shows_no_old_picture() {
    let rig = Rig::new(Timing::default());
    let page = rig.open_key(&rig.reloading("/numbered", true, None, false), None);
    let session = page.session.as_ref().expect("session");
    session.consumers_changed(1);
    live_patch(&page, RED);
    // The first open is not a return.
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(
        rig.server.requests_for("/numbered").len(),
        1,
        "reloaded on the first open"
    );
    // The last consumer leaves: the block is up and the picture cleared before the call returns. A
    // frame that was being copied at that moment may still come in; the browser thread clears it
    // again, so the picture is gone within a moment, and stays gone while the page animates behind
    // the block.
    session.consumers_changed(0);
    assert!(
        wait(Duration::from_millis(500), || page.frame().is_none()),
        "the old picture was still there"
    );
    let end = Instant::now() + Duration::from_millis(1200);
    while Instant::now() < end {
        assert!(page.frame().is_none(), "a frame came in while nobody showed the page");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(rig.server.requests_for("/numbered").len(), 1, "reloaded while away");
    // It comes back: the new document, never the old one.
    session.consumers_changed(1);
    let end = Instant::now() + Duration::from_secs(20);
    let mut green = false;
    while Instant::now() < end && !green {
        if let Some(got) = patch(&page) {
            assert!(!near(got, RED, 40), "a frame of the old document: {got:?}");
            green = near(got, GREEN, 3);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(green, "the new document never came; status {:?}", page.status());
    assert_eq!(rig.server.requests_for("/numbered").len(), 2);
    assert!(matches!(page.status(), LiveStatus::Live));
}

#[test]
fn a_shown_page_reloads_by_its_interval_and_keeps_its_picture() {
    let rig = Rig::new(Timing::default());
    let page = rig.open_key(&rig.reloading("/numbered", false, Some(4000), false), None);
    let session = page.session.as_ref().expect("session");
    session.consumers_changed(1);
    live_patch(&page, RED);
    // The old picture stays until the new document is ready: the layer is never empty.
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        assert!(page.frame().is_some(), "the picture went away during a reload");
        std::thread::sleep(Duration::from_millis(1));
    }
    let shown = rig.server.requests_for("/numbered").len();
    assert!(shown >= 2, "{shown} documents in ten seconds");
    live_patch(&page, GREEN);
    // Nobody shows it: the period stops.
    session.consumers_changed(0);
    std::thread::sleep(Duration::from_millis(1500));
    let paused = rig.server.requests_for("/numbered").len();
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(
        rig.server.requests_for("/numbered").len(),
        paused,
        "reloaded without consumers"
    );
    session.consumers_changed(1);
    assert!(
        wait(Duration::from_secs(10), || rig.server.requests_for("/numbered").len()
            > paused),
        "the period did not go on"
    );
}

#[test]
fn a_reload_can_bypass_the_cache() {
    let rig = Rig::new(Timing::default());
    let page = rig.open_key(&rig.reloading("/cached", true, None, true), None);
    let session = page.session.as_ref().expect("session");
    session.consumers_changed(1);
    live_patch(&page, RED);
    session.consumers_changed(0);
    std::thread::sleep(Duration::from_millis(300));
    session.consumers_changed(1);
    assert!(
        wait(Duration::from_secs(20), || rig.server.requests_for("/cached").len()
            >= 2),
        "no second request"
    );
    let second = rig.server.requests_for("/cached")[1].to_ascii_lowercase();
    assert!(second.contains("no-cache"), "the cache was not bypassed: {second}");
    live_patch(&page, GREEN);
}

#[test]
fn an_early_gpu_failure_still_ends_with_the_painted_page() {
    let rig = Rig::new(Timing::default());
    let page = rig.open_url(&rig.server.url("/colours"), 200, 100, Some(fake_share()));
    gpu_frame(&page);
    // At once: the first frame may be the page before it painted. The renderer gives up the texture.
    page.source.report_gpu_failure();
    assert!(
        wait(Duration::from_secs(10), || matches!(
            page.frame().as_deref(),
            Some(frame @ VideoFrame {
                pixels: FramePixels::Cpu { .. },
                ..
            }) if near(bgra(frame, 25, 50), RED, 3)
        )),
        "no memory frame with the red patch; path {:?}, frame {:?}",
        *page.source.path.borrow(),
        page.frame()
            .map(|frame| matches!(frame.pixels, FramePixels::Cpu { .. }))
    );
    assert_eq!(*page.source.path.borrow(), CapturePath::Cpu(CpuReason::ShareFailed));
}

// ---- failures (S9)

/// The browser process of this test program: its direct child.
fn browser_process() -> Option<u32> {
    let me = std::process::id();
    process_table()
        .into_iter()
        .find(|(_, parent, name)| *parent == me && name.eq_ignore_ascii_case("msedgewebview2.exe"))
        .map(|(pid, _, _)| pid)
}

fn browser_processes_below_us() -> usize {
    let me = std::process::id();
    process_table()
        .iter()
        .filter(|(_, parent, name)| *parent == me && name.eq_ignore_ascii_case("msedgewebview2.exe"))
        .count()
}

#[test]
fn a_crashing_page_is_not_reopened_in_a_loop() {
    let rig = Rig::new(Timing::default());
    let key = Rig::key(&rig.server.url("/animated"), 200, 100);
    // The manager opens a page again after its failure; here it is done at once. The first failure
    // waits 2 s, the second 4 s: until then the page says `Starting` and asks the server for nothing.
    let mut page = rig.open_key(&key, None);
    for wait_secs in [2_u64, 4] {
        assert!(
            wait(Duration::from_secs(30), || matches!(page.status(), LiveStatus::Live)
                && page.frame().is_some()),
            "{:?}",
            page.status()
        );
        kill_renderers(&rig);
        assert!(wait(Duration::from_secs(15), || page.failure_code().is_some()));
        let failed = Instant::now();
        let asked = rig.server.requests_for("/animated").len();
        drop(page);
        page = rig.open_key(&key, None);
        // A second short of the wait.
        std::thread::sleep(Duration::from_millis(wait_secs * 1000 - 600));
        assert!(matches!(page.status(), LiveStatus::Starting), "{:?}", page.status());
        assert_eq!(
            rig.server.requests_for("/animated").len(),
            asked,
            "the page opened before its turn"
        );
        assert!(
            wait(Duration::from_secs(30), || rig.server.requests_for("/animated").len()
                > asked),
            "the page never opened"
        );
        assert!(
            failed.elapsed().as_millis() + 50 >= u128::from(wait_secs) * 1000,
            "the page opened after {:?}, before its {wait_secs} s",
            failed.elapsed()
        );
    }
}

#[test]
fn a_failure_is_reported_once() {
    let rig = Rig::new(Timing::default());
    let page = live_animated(&rig);
    let mut status = page.source.status.clone();
    kill_renderers(&rig);
    let end = Instant::now() + Duration::from_secs(4);
    let mut failures = 0;
    while Instant::now() < end {
        if status.has_changed().unwrap_or(false) && matches!(*status.borrow_and_update(), LiveStatus::Failed(_)) {
            failures += 1;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(failures, 1, "the failure was published {failures} times");
}

#[test]
fn a_silent_browser_thread_fails_its_pages() {
    let rig = Rig::new(Timing {
        ping_every: Duration::from_millis(500),
        silence_limit: Duration::from_secs(6),
        ..Timing::default()
    });
    let page = live_animated(&rig);
    let browser = browser_process().expect("a browser process");
    // The thread does not answer for fourteen seconds.
    rig.host().break_thread(Some(Duration::from_secs(14)));
    let started = Instant::now();
    assert!(
        wait(Duration::from_secs(10), || page.failure_code().is_some()),
        "the page is still {:?}",
        page.status()
    );
    assert!(started.elapsed() < Duration::from_secs(12), "{:?}", started.elapsed());
    assert_eq!(page.failure_code(), Some(BROWSER_CRASHED));
    assert!(page.frame().is_none(), "the page is still on the air");
    // The browser process was ended by the watch thread, with the thread still stuck.
    assert!(
        wait(Duration::from_secs(5), || !process_table()
            .iter()
            .any(|(pid, _, _)| *pid == browser)),
        "the browser process is still there"
    );
    // A page that opens now fails at once.
    let late = rig.open("/animated", 200, 100);
    assert_eq!(late.failure_code(), Some(BROWSER_CRASHED));
    // The thread comes back, and pages open again: the manager tries every two seconds.
    let end = Instant::now() + Duration::from_secs(60);
    let mut again = rig.open("/animated", 200, 100);
    while again.failure_code().is_some() && Instant::now() < end {
        std::thread::sleep(Duration::from_secs(2));
        again = rig.open("/animated", 200, 100);
    }
    assert!(
        wait(Duration::from_secs(40), || matches!(again.status(), LiveStatus::Live)
            && again.frame().is_some()),
        "{:?}",
        again.status()
    );
}

#[test]
fn a_lost_browser_process_brings_pages_back() {
    let rig = Rig::new(Timing::default());
    let first = live_animated(&rig);
    let second = live_animated(&rig);
    let browser = browser_process().expect("a browser process");
    kill_own(browser);
    for page in [&first, &second] {
        assert!(wait(Duration::from_secs(15), || page.failure_code().is_some()));
        assert_eq!(page.failure_code(), Some(BROWSER_CRASHED));
        assert!(page.frame().is_none());
    }
    // The manager opens both again: one new environment serves them.
    drop((first, second));
    let (third, fourth) = (rig.open("/animated", 200, 100), rig.open("/animated", 200, 100));
    for page in [&third, &fourth] {
        assert!(
            wait(Duration::from_secs(40), || matches!(page.status(), LiveStatus::Live)
                && page.frame().is_some()),
            "{:?}",
            page.status()
        );
    }
    assert_eq!(browser_processes_below_us(), 1, "more than one new browser");
    assert_ne!(browser_process(), Some(browser));
}

#[test]
fn a_panic_on_the_browser_thread_fails_all_pages_and_not_bridge() {
    let rig = Rig::new(Timing::default());
    let (first, second) = (live_animated(&rig), live_animated(&rig));
    rig.host().break_thread(None);
    for page in [&first, &second] {
        assert!(
            wait(Duration::from_secs(5), || page.failure_code().is_some()),
            "{:?}",
            page.status()
        );
        assert_eq!(page.failure_code(), Some(BROWSER_CRASHED));
        assert!(page.frame().is_none());
    }
    // This test is still running: Bridge is. A page that opens later fails the same way.
    let late = rig.open("/animated", 200, 100);
    assert!(wait(Duration::from_secs(5), || late.failure_code().is_some()));
    assert_eq!(late.failure_code(), Some(BROWSER_CRASHED));
}

#[test]
fn a_page_whose_script_hangs_fails_alone_and_a_slow_page_does_not() {
    let rig = Rig::new(Timing {
        script_every: Duration::from_secs(1),
        script_limit: Duration::from_secs(5),
        ..Timing::default()
    });
    let (steady, slow, stuck) = (
        rig.open("/animated", 200, 100),
        rig.open("/slow", 200, 100),
        rig.open("/hangs", 200, 100),
    );
    for page in [&steady, &slow, &stuck] {
        page.session.as_ref().expect("session").consumers_changed(1);
    }
    assert!(
        wait(Duration::from_secs(30), || stuck.failure_code().is_some()),
        "the stuck page is still {:?}",
        stuck.status()
    );
    assert_eq!(stuck.failure_code(), Some(BROWSER_CRASHED));
    assert!(stuck.frame().is_none());
    // The others went on: the slow one was busy for three seconds and answered after them.
    std::thread::sleep(Duration::from_secs(2));
    for page in [&steady, &slow] {
        assert!(matches!(page.status(), LiveStatus::Live), "{:?}", page.status());
        assert!(page.frame().is_some());
    }
}

/// Not a check: how many frames a hidden animated page delivers in 10 s. Run it on purpose with
/// `--ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn measure_the_capture_rate() {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let cpu = || {
        let (mut created, mut exited, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        // SAFETY: all four are valid for writes.
        unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &raw mut created,
                &raw mut exited,
                &raw mut kernel,
                &raw mut user,
            )
        }
        .expect("times");
        let ticks = |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
        #[allow(clippy::cast_precision_loss, reason = "a measurement")]
        let seconds = (ticks(kernel) + ticks(user)) as f64 / 1e7;
        seconds
    };
    let rig = Rig::new(Timing::default());
    let page = live_animated(&rig);
    std::thread::sleep(Duration::from_secs(2));
    let mut source = page.source.clone();
    let (mut count, mut longest, mut last) = (0_u32, Duration::ZERO, Instant::now());
    let (cpu_start, start) = (cpu(), Instant::now());
    while start.elapsed() < Duration::from_secs(10) {
        if source.frames.has_changed().unwrap_or(false) {
            let _ = source.frames.borrow_and_update();
            count += 1;
            longest = longest.max(last.elapsed());
            last = Instant::now();
        }
        std::thread::sleep(Duration::from_micros(500));
    }
    let seconds = start.elapsed().as_secs_f64();
    println!(
        "MEASURE frames {count} in {seconds:.1} s = {:.1} per second, longest gap {longest:?}, process cpu {:.1} % of one core",
        f64::from(count) / seconds,
        (cpu() - cpu_start) / seconds * 100.0
    );
}
