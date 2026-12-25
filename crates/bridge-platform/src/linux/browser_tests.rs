//! Tests of the browser engine: its pictures, reloads and failures. See `browser_rig.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use rustix::process::Signal;

use super::browser::Timing;
use super::browser_rig::{Opened, Ports, Reply, Rig, bgra, descendants, log, renderers, runs, signal, wait};
use crate::browser::{BROWSER_CRASHED, BrowserKey, PAGE_FAILED};
use crate::live::{CapturePath, CpuReason, LiveSink, LiveStatus};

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

/// Every frame of the page has its own colour, so a repeated picture is no frame.
const COUNTER: &str = r#"<!doctype html><body style="margin:0;overflow:hidden"><script>
let n=0;function f(){n++;document.body.style.background='rgb('+(n&255)+','+((n>>8)&255)+',0)';requestAnimationFrame(f)}
requestAnimationFrame(f)</script></body>"#;

/// Still, until it changes once, 1.5 s after it loaded.
const CHANGES_ONCE: &str = r#"<!doctype html><body style="margin:0;background:rgb(255,0,0)">
<script>setTimeout(()=>{document.body.style.background='rgb(0,255,0)'},1500)</script></body>"#;

/// A red patch (green from the second request on) that tells which document is shown, and a block that
/// moves, so frames never stop.
const NUMBERED: &str = r#"<!doctype html><body style="margin:0;background:transparent;overflow:hidden">
<div style="position:absolute;left:0;top:0;width:50px;height:100px;background:rgb(__C__)"></div>
<div id=b style="position:absolute;top:30px;width:30px;height:30px;background:rgb(0,0,255)"></div>
<script>let n=0;function f(){n++;document.getElementById('b').style.left=(60+n*3%120)+'px';requestAnimationFrame(f)}
requestAnimationFrame(f)</script></body>"#;

/// Animated, and after 1.5 s its script never returns.
const HANGS: &str = r#"<!doctype html><body style="margin:0;background:rgb(0,0,255)">
<script>setTimeout(()=>{for(;;){}},1500)</script></body>"#;

/// After 1.5 s busy for 3 s: slow, not stuck.
const SLOW: &str = r#"<!doctype html><body style="margin:0;background:rgb(0,0,255)">
<script>setTimeout(()=>{const t=Date.now();while(Date.now()-t<3000){}},1500)</script></body>"#;

/// Letters of several scripts: the engine has to look for fonts.
const TEXT: &str = r#"<!doctype html><meta charset=utf-8><body style="margin:0;background:rgb(255,0,0)">
<p style="margin:50px 0 0">zażółć 中文 日本語 한국어 ไทย</p></body>"#;

const RED: [u8; 4] = [0, 0, 255, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const HALF_RED: [u8; 4] = [0, 0, 128, 128];
const NOTHING: [u8; 4] = [0, 0, 0, 0];

/// Serves the pages above.
fn pages() -> impl Fn(&str, Ports) -> Option<Reply> + Send + Sync + 'static {
    let documents = AtomicUsize::new(0);
    move |path, _| {
        let body = match path {
            "/colours" => COLOURS,
            "/animated" => ANIMATED,
            "/counter" => COUNTER,
            "/changes" => CHANGES_ONCE,
            "/hangs" => HANGS,
            "/slow" => SLOW,
            "/text" => TEXT,
            "/numbered" | "/cached" => {
                // The first document is red, every later one green.
                let first = documents.fetch_add(1, Ordering::SeqCst) == 0;
                let body = NUMBERED.replace("__C__", if first { "255,0,0" } else { "0,255,0" });
                let cache = if path == "/cached" { "max-age=3600" } else { "no-store" };
                return Some(Reply::html(&body).with("Cache-Control", cache));
            }
            _ => return None,
        };
        Some(Reply::html(body))
    }
}

fn rig(timing: Timing) -> Rig {
    Rig::with_timing(timing, pages())
}

fn near(actual: [u8; 4], expected: [u8; 4], tolerance: u8) -> bool {
    actual.iter().zip(expected).all(|(a, e)| a.abs_diff(e) <= tolerance)
}

fn live(rig: &Rig, path: &str) -> Opened {
    let page = rig.open(path);
    page.consumers(1);
    wait_live(&page);
    page
}

fn wait_live(page: &Opened) {
    assert!(
        wait(Duration::from_secs(40), || page.is_live()),
        "{:?}; log:\n{}",
        page.status(),
        log()
    );
}

fn fails(page: &Opened, limit: Duration, code: &str) {
    assert!(
        wait(limit, || page.failure_code().is_some()),
        "the page is still {:?}",
        page.status()
    );
    assert_eq!(page.failure_code(), Some(code), "{:?}; log:\n{}", page.status(), log());
    assert!(page.frame().is_none(), "a failed page is still on the air");
}

fn live_patch(page: &Opened, colour: [u8; 4]) {
    assert!(
        wait(Duration::from_secs(20), || page
            .pixel(25, 50)
            .is_some_and(|got| near(got, colour, 3))),
        "no frame with the expected patch; status {:?}, patch {:?}",
        page.status(),
        page.pixel(25, 50)
    );
}

// ---- pictures

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_page_delivers_its_colours_and_its_transparency() {
    let rig = rig(Timing::default());
    let page = live(&rig, "/colours");
    // The first picture may be the page before it painted.
    live_patch(&page, RED);
    let frame = page.frame().expect("frame");
    assert_eq!((frame.width, frame.height), (200, 100));
    for (x, expected) in [(25, RED), (75, GREEN), (125, HALF_RED), (175, NOTHING)] {
        let got = bgra(&frame, x, 50);
        assert!(near(got, expected, 1), "at {x}: {got:?}, expected {expected:?}");
    }
    assert_eq!(*page.source.path.borrow(), CapturePath::Cpu(CpuReason::GpuPathDisabled));
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn the_last_change_of_a_still_page_arrives() {
    let rig = rig(Timing::default());
    let page = live(&rig, "/changes");
    live_patch(&page, RED);
    live_patch(&page, GREEN);
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_still_page_has_a_preview() {
    let rig = rig(Timing::default());
    let page = live(&rig, "/colours");
    live_patch(&page, RED);
    std::thread::sleep(Duration::from_millis(500));
    // Nothing on the page changes any more, and a preview starts to watch.
    let _lease = page.source.lease_preview(100, 10);
    assert!(
        wait(Duration::from_secs(5), || page.source.latest_preview().is_some()),
        "no preview picture"
    );
    let picture = page.source.latest_preview().expect("picture");
    assert_eq!((picture.width, picture.height), (100, 50));
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_page_outside_the_sizes_is_refused_at_once() {
    let rig = rig(Timing::default());
    let (sink, _source) = LiveSink::new();
    let key = BrowserKey {
        width: 4097,
        ..rig.key(&rig.site.url("/colours"))
    };
    let Err(error) = rig.host().open(&key, sink) else {
        panic!("a page of 4097 pixels opened");
    };
    assert_eq!(error.code, "unsupported");
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn opening_a_page_waits_for_nothing() {
    let rig = rig(Timing::default());
    let started = Instant::now();
    let page = rig.open("/colours");
    assert!(
        started.elapsed() < Duration::from_millis(100),
        "open took {:?}",
        started.elapsed()
    );
    assert!(matches!(page.status(), LiveStatus::Starting));
    let started = Instant::now();
    drop(page);
    assert!(started.elapsed() < Duration::from_millis(100), "drop waited");
}

// ---- reloads

fn numbered(rig: &Rig, path: &str, refresh: bool, interval_ms: Option<u32>, bypass_cache: bool) -> BrowserKey {
    BrowserKey {
        refresh_on_activate: refresh,
        interval_ms,
        bypass_cache,
        ..rig.key(&rig.site.url(path))
    }
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_reload_on_return_shows_no_old_picture() {
    let rig = rig(Timing::default());
    let page = rig.open_key(&numbered(&rig, "/numbered", true, None, false));
    page.consumers(1);
    live_patch(&page, RED);
    // The first open is not a return.
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(
        rig.site.requests_for("/numbered").len(),
        1,
        "reloaded on the first open"
    );
    // The last consumer leaves: the picture is gone before the call returns, and stays gone while the
    // page animates behind the block.
    page.consumers(0);
    let end = Instant::now() + Duration::from_millis(1200);
    while Instant::now() < end {
        assert!(page.frame().is_none(), "a frame came in while nobody showed the page");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(rig.site.requests_for("/numbered").len(), 1, "reloaded while away");
    comes_back_green(&rig, &page);
}

/// Hidden before its first document came: that document is old when the page returns.
#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_page_hidden_while_it_loads_shows_nothing_of_that_document() {
    let rig = rig(Timing::default());
    let page = rig.open_key(&numbered(&rig, "/numbered", true, None, false));
    page.consumers(1);
    page.consumers(0);
    let captured = || log().contains("a browser page is captured");
    let limit = Instant::now() + Duration::from_secs(40);
    let mut after = 0;
    // Until a second after the document came.
    while after < 1000 {
        assert!(page.frame().is_none(), "a frame came in while nobody showed the page");
        assert!(Instant::now() < limit, "the page never loaded:\n{}", log());
        std::thread::sleep(Duration::from_millis(1));
        after += i32::from(captured());
    }
    comes_back_green(&rig, &page);
}

/// The page comes back with the new document, and never with a frame of the old one.
fn comes_back_green(rig: &Rig, page: &Opened) {
    page.consumers(1);
    let end = Instant::now() + Duration::from_secs(20);
    let mut green = false;
    while Instant::now() < end && !green {
        if let Some(got) = page.pixel(25, 50) {
            assert!(!near(got, RED, 40), "a frame of the old document: {got:?}");
            green = near(got, GREEN, 3);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(green, "the new document never came; status {:?}", page.status());
    assert_eq!(rig.site.requests_for("/numbered").len(), 2);
    assert!(matches!(page.status(), LiveStatus::Live));
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_page_that_keeps_its_document_comes_back_without_a_reload() {
    let rig = rig(Timing::default());
    let page = live(&rig, "/numbered");
    live_patch(&page, RED);
    page.consumers(0);
    std::thread::sleep(Duration::from_millis(500));
    page.consumers(1);
    std::thread::sleep(Duration::from_millis(500));
    live_patch(&page, RED);
    assert_eq!(rig.site.requests_for("/numbered").len(), 1);
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_shown_page_reloads_by_its_interval_and_keeps_its_picture() {
    let rig = rig(Timing::default());
    let page = rig.open_key(&numbered(&rig, "/numbered", false, Some(3000), false));
    page.consumers(1);
    live_patch(&page, RED);
    // The old picture stays until the new document is ready: the layer is never empty.
    let end = Instant::now() + Duration::from_secs(7);
    while Instant::now() < end {
        assert!(
            page.pixel(25, 50).is_some_and(|got| got[3] == 255),
            "the picture went away during a reload"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        rig.site.requests_for("/numbered").len() >= 2,
        "no reload in seven seconds"
    );
    live_patch(&page, GREEN);
    // Nobody shows it: the period stops.
    page.consumers(0);
    std::thread::sleep(Duration::from_millis(1000));
    let paused = rig.site.requests_for("/numbered").len();
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(
        rig.site.requests_for("/numbered").len(),
        paused,
        "reloaded without consumers"
    );
    page.consumers(1);
    assert!(
        wait(Duration::from_secs(10), || rig.site.requests_for("/numbered").len()
            > paused),
        "the period did not go on"
    );
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_reload_can_bypass_the_cache() {
    let rig = rig(Timing::default());
    let page = rig.open_key(&numbered(&rig, "/cached", true, None, true));
    page.consumers(1);
    live_patch(&page, RED);
    page.consumers(0);
    std::thread::sleep(Duration::from_millis(300));
    page.consumers(1);
    assert!(
        wait(Duration::from_secs(20), || rig.site.requests_for("/cached").len() >= 2),
        "no second request"
    );
    let second = rig.site.requests_for("/cached")[1].head.to_ascii_lowercase();
    assert!(second.contains("no-cache"), "the cache was not bypassed: {second}");
    live_patch(&page, GREEN);
}

// ---- failures

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_page_that_does_not_load_fails() {
    let rig = rig(Timing::default());
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.local_addr().expect("address").port()
    };
    let page = rig.open_url(&format!("http://127.0.0.1:{closed}/none"));
    fails(&page, Duration::from_secs(30), PAGE_FAILED);
    // The page of a server that answers is a page, whatever its number is; an empty 404 is an error
    // page of the browser.
    let page = rig.open("/missing");
    fails(&page, Duration::from_secs(30), PAGE_FAILED);
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_page_that_never_answers_fails_in_time() {
    let rig = rig(Timing {
        load_timeout: Duration::from_secs(4),
        ..Timing::default()
    });
    let started = Instant::now();
    let page = rig.open("/hang");
    fails(&page, Duration::from_secs(10), PAGE_FAILED);
    let took = started.elapsed();
    assert!(
        took >= Duration::from_secs(4) && took < Duration::from_secs(6),
        "{took:?}"
    );
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_killed_page_process_fails_its_page_once() {
    let rig = rig(Timing::default());
    let page = live(&rig, "/animated");
    let mut status = page.source.status.clone();
    let _ = status.borrow_and_update();
    let helper = rig.host().helper().expect("helper");
    let killed = Instant::now();
    for pid in renderers(&rig) {
        signal(pid, Signal::KILL);
    }
    fails(&page, Duration::from_secs(5), BROWSER_CRASHED);
    println!("MEASURED a killed page process is noticed after {:?}", killed.elapsed());
    // Said once, and no late frame brings the page back.
    let end = Instant::now() + Duration::from_secs(2);
    let mut failures = 0;
    while Instant::now() < end {
        if status.has_changed().unwrap_or(false) && matches!(*status.borrow_and_update(), LiveStatus::Failed(_)) {
            failures += 1;
        }
        assert!(page.frame().is_none(), "a frame came in after the failure");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(failures, 1, "the failure was published {failures} times");
    assert_eq!(rig.host().helper(), Some(helper), "the engine itself goes on");
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_crashing_page_is_not_reopened_in_a_loop() {
    let rig = rig(Timing::default());
    let mut page = live(&rig, "/animated");
    // The manager opens a page again after its failure; here it is done at once. The first failure
    // waits 2 s, the second 4 s: until then the page says `Starting` and asks the server for nothing.
    for wait_secs in [2_u64, 4] {
        wait_live(&page);
        for pid in renderers(&rig) {
            signal(pid, Signal::KILL);
        }
        fails(&page, Duration::from_secs(5), BROWSER_CRASHED);
        let failed = Instant::now();
        let asked = rig.site.requests_for("/animated").len();
        page = rig.open("/animated");
        std::thread::sleep(Duration::from_millis(wait_secs * 1000 - 600));
        assert!(matches!(page.status(), LiveStatus::Starting), "{:?}", page.status());
        assert_eq!(
            rig.site.requests_for("/animated").len(),
            asked,
            "the page opened before its turn"
        );
        assert!(
            wait(Duration::from_secs(10), || rig.site.requests_for("/animated").len()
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
#[ignore = "needs the browser engine: just test-browser"]
fn a_killed_helper_fails_its_pages_and_a_new_one_starts() {
    let rig = rig(Timing::default());
    let (first, second) = (live(&rig, "/animated"), live(&rig, "/colours"));
    let helper = rig.host().helper().expect("helper");
    let below = descendants(helper);
    signal(helper, Signal::KILL);
    for page in [&first, &second] {
        fails(page, Duration::from_secs(5), BROWSER_CRASHED);
    }
    assert!(
        wait(Duration::from_secs(3), || !below.iter().any(|(pid, _)| runs(*pid))),
        "processes of the lost engine are left"
    );
    // The manager opens both again: one new helper serves them.
    let (third, fourth) = (rig.open("/animated"), rig.open("/colours"));
    for page in [&third, &fourth] {
        wait_live(page);
    }
    assert_ne!(rig.host().helper(), Some(helper));
    let helpers = descendants(std::process::id())
        .iter()
        .filter(|(_, line)| line.contains("moonbase-bridge-browser") && !line.contains("--type="))
        .count();
    assert_eq!(helpers, 1, "more than one new helper");
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_helper_that_does_not_answer_is_ended() {
    let rig = rig(Timing {
        ping_every: Duration::from_millis(300),
        silence_limit: Duration::from_secs(2),
        ..Timing::default()
    });
    let page = live(&rig, "/animated");
    let helper = rig.host().helper().expect("helper");
    signal(helper, Signal::STOP);
    fails(&page, Duration::from_secs(5), BROWSER_CRASHED);
    assert!(
        wait(Duration::from_secs(3), || !runs(helper)),
        "the stuck helper is there"
    );
    wait_live(&rig.open("/animated"));
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_page_whose_script_hangs_fails_alone_and_a_slow_page_does_not() {
    let rig = rig(Timing {
        script_every: Duration::from_secs(1),
        script_limit: Duration::from_secs(5),
        ..Timing::default()
    });
    // Each on a host of its own: pages of one site can share a process.
    let port = rig.site.port;
    let steady = rig.open("/animated");
    let slow = rig.open_url(&format!("http://slow.localhost:{port}/slow"));
    let stuck = rig.open_url(&format!("http://stuck.localhost:{port}/hangs"));
    for page in [&steady, &slow, &stuck] {
        page.consumers(1);
    }
    fails(&stuck, Duration::from_secs(30), BROWSER_CRASHED);
    // The others went on: the slow one was busy for three seconds and answered after them.
    std::thread::sleep(Duration::from_secs(2));
    for page in [&steady, &slow] {
        assert!(page.is_live(), "{:?}", page.status());
    }
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_fault_on_the_browser_thread_fails_all_pages_and_not_bridge() {
    let rig = rig(Timing::default());
    let (first, second) = (live(&rig, "/animated"), live(&rig, "/colours"));
    let helper = rig.host().helper().expect("helper");
    rig.host().break_thread();
    for page in [&first, &second] {
        fails(page, Duration::from_secs(5), BROWSER_CRASHED);
    }
    assert!(wait(Duration::from_secs(3), || !runs(helper)), "the helper is left");
    // This test is still running: Bridge is. A page that opens later fails the same way.
    let late = rig.open("/animated");
    fails(&late, Duration::from_secs(5), BROWSER_CRASHED);
}

/// `install.sh` puts a new helper in the place of the old one while Bridge runs.
#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn an_upgrade_while_bridge_runs_does_not_change_the_helper() {
    let mut rig = rig(Timing::default());
    let program = rig.own_helper();
    let page = live(&rig, "/animated");
    let first = rig.host().helper().expect("helper");
    std::fs::copy("/bin/false", program.with_extension("mbnew")).expect("copy");
    std::fs::rename(program.with_extension("mbnew"), &program).expect("rename");
    // The page goes on, also with new processes: another site gets its own.
    let other = rig.open_url(&format!("http://other.localhost:{}/animated", rig.site.port));
    other.consumers(1);
    wait_live(&other);
    signal(first, Signal::KILL);
    fails(&page, Duration::from_secs(5), BROWSER_CRASHED);
    // A new helper starts, from the file this Bridge came with.
    let again = live(&rig, "/colours");
    assert_ne!(rig.host().helper(), Some(first));
    live_patch(&again, RED);
}

// ---- processes

/// The first start of an engine reads the fonts of the system, which can take many seconds. Bridge does
/// it before a page asks, and the page gets the helper that is there.
#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn a_new_engine_is_started_before_the_first_page_and_only_once() {
    let mut rig = rig(Timing::default());
    let ready = || log().contains("the browser engine is ready");
    assert!(wait(Duration::from_secs(100), ready), "{}", log());
    for line in log()
        .lines()
        .filter(|line| line.contains("the browser engine is ready"))
    {
        println!("MEASURED without a page: {line}");
    }
    let helper = rig.host().helper().expect("helper");
    let opened = Instant::now();
    let page = rig.open("/text");
    wait_live(&page);
    println!("MEASURED the first page was there after {:?}", opened.elapsed());
    assert_eq!(rig.host().helper(), Some(helper), "the page got another helper");
    drop(page);

    rig.restart(|_| {});
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(
        rig.host().helper(),
        None,
        "an engine that ran here started without a page"
    );
}

#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn closing_pages_frees_their_processes() {
    let mut rig = rig(Timing {
        idle_helper: Duration::from_secs(1),
        ..Timing::default()
    });
    let first = live(&rig, "/animated");
    let second = rig.open_url(&format!("http://other.localhost:{}/animated", rig.site.port));
    wait_live(&second);
    let before = renderers(&rig).len();
    drop(second);
    assert!(
        wait(Duration::from_secs(10), || renderers(&rig).len() < before),
        "the process of the closed page is still there"
    );
    // With no page left the helper ends, and the next page starts a new one.
    let helper = rig.host().helper().expect("helper");
    drop(first);
    assert!(
        wait(Duration::from_secs(10), || rig.host().helper().is_none()),
        "a helper without pages goes on"
    );
    assert!(!runs(helper));
    let third = live(&rig, "/animated");
    let below = descendants(std::process::id());
    assert!(!below.is_empty());
    let ended = Instant::now();
    rig.end();
    println!("MEASURED the engine ended in {:?}", ended.elapsed());
    assert!(ended.elapsed() < Duration::from_secs(3), "{:?}", ended.elapsed());
    let last = third.frame().map(|frame| frame.seq);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        third.frame().map(|frame| frame.seq),
        last,
        "a picture came after the end"
    );
    assert!(
        wait(Duration::from_secs(2), || descendants(std::process::id()).is_empty()),
        "processes are left: {:?}",
        descendants(std::process::id())
    );
}

/// How many different pictures arrive in 10 s, at the size of a full HD overlay.
#[test]
#[ignore = "needs the browser engine: just test-browser"]
fn an_animated_page_delivers_sixty_frames_a_second() {
    let rig = rig(Timing::default());
    let started = Instant::now();
    let page = rig.open_key(&BrowserKey {
        width: 1920,
        height: 1080,
        ..rig.key(&rig.site.url("/counter"))
    });
    page.consumers(1);
    wait_live(&page);
    println!("MEASURED start to the first frame {:?}", started.elapsed());
    std::thread::sleep(Duration::from_secs(1));
    let (mut frames, mut longest, mut last, mut shown) = (0_u32, Duration::ZERO, Instant::now(), None);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        let colour = page.pixel(5, 5);
        if colour != shown {
            shown = colour;
            frames += 1;
            longest = longest.max(last.elapsed());
            last = Instant::now();
        }
        std::thread::sleep(Duration::from_micros(500));
    }
    let rate = f64::from(frames) / start.elapsed().as_secs_f64();
    println!("MEASURED {rate:.1} different frames a second at 1920x1080, longest gap {longest:?}");
    assert!(rate >= 57.0, "{rate:.1} frames a second");
}
