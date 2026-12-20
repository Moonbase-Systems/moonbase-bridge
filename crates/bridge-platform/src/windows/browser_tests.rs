//! Tests of the browser engine against small pages served from 127.0.0.1 by the test itself.
//!
//! The pages are drawn in a window that is never shown, and none of them has sound. Run them one at
//! a time (`--test-threads 1`): they count the processes of this test program. Every test makes its
//! own user data folder under `%LOCALAPPDATA%` and removes it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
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

// ---- a server

struct Server {
    port: u16,
}

impl Server {
    /// Serves `pages` by path. `/hang` takes the request and never answers.
    fn start(pages: &[(&'static str, &'static str)]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("address").port();
        let pages: Vec<(&'static str, &'static str)> = pages.to_vec();
        let held: Arc<Mutex<Vec<TcpStream>>> = Arc::default();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (pages, held) = (pages.clone(), Arc::clone(&held));
                std::thread::spawn(move || {
                    let mut stream = stream;
                    let mut request = [0_u8; 4096];
                    let read = stream.read(&mut request).unwrap_or(0);
                    let text = String::from_utf8_lossy(&request[..read]).into_owned();
                    let path = text.split_whitespace().nth(1).unwrap_or("/").to_owned();
                    if path == "/hang" {
                        held.lock().expect("held").push(stream);
                        return;
                    }
                    let reply = match pages.iter().find(|(known, _)| *known == path) {
                        Some((_, body)) => format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        ),
                        None => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned(),
                    };
                    let _ = stream.write_all(reply.as_bytes());
                });
            }
        });
        Self { port }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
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
}

struct Opened {
    session: Option<Box<dyn Session>>,
    source: LiveSource,
}

impl Rig {
    fn new(timing: Timing) -> Self {
        let folder = PathBuf::from(std::env::var("LOCALAPPDATA").expect("LOCALAPPDATA"))
            .join("MoonBase")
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
            },
            timing,
        )
        .expect("the browser thread starts");
        let server = Server::start(&[
            ("/colours", COLOURS),
            ("/animated", ANIMATED),
            ("/changes", CHANGES_ONCE),
        ]);
        Self {
            host: Some(host),
            server,
            folder,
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
