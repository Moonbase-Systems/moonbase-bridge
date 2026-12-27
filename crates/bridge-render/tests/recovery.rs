//! The Program loop after its GPU device is lost (D12): the bus keeps the last frame, the renderer
//! is rebuilt, pictures and sources come back.

mod common;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bridge_contract::{SceneId, source_error_code};
use bridge_platform::{
    LiveError, LiveSink, MediaClock, Session, SessionFactory, SessionKey, SourceManager, VideoFrame,
};
use bridge_project::Project;
use bridge_render::{
    AssetDir, BrowserEngine, Compositor, Frame, FrameBus, Gpu, ProgramHooks, ProgramRenderer, RenderError,
    RendererSetup, Size, SoftwareAdapter, SourceEvent,
};
use bridge_session::{LoadedProject, ProgramView};
use common::{
    HEIGHT, WIDTH, document_with, gpu, parse, picture, project_with, scene, set_image_asset, store_png, transform,
};
use serde_json::json;
use tokio::sync::watch;

const RED: u32 = 2;
const BLUE: u32 = 3;
const RED_PIXEL: [u8; 4] = [255, 0, 0, 255];
const BLUE_PIXEL: [u8; 4] = [0, 0, 255, 255];

/// Short waits, so a test sees several tries in well under a second.
fn delays() -> Vec<Duration> {
    vec![
        Duration::from_millis(20),
        Duration::from_millis(40),
        Duration::from_millis(80),
        Duration::from_millis(160),
    ]
}

fn scene_id(id: u32) -> SceneId {
    SceneId::from(format!("00000000-0000-4000-8000-{id:012}").as_str())
}

fn loaded(project: Project) -> Arc<LoadedProject> {
    Arc::new(LoadedProject {
        revision: 1,
        project,
        issues: Vec::new(),
    })
}

fn two_scenes() -> Arc<LoadedProject> {
    loaded(project_with(vec![
        scene(RED, json!({ "kind": "color", "color": "#ff0000" }), vec![], &[]),
        scene(BLUE, json!({ "kind": "color", "color": "#0000ff" }), vec![], &[]),
    ]))
}

fn view(project: &Arc<LoadedProject>, scene: u32) -> ProgramView {
    ProgramView {
        project: Some(Arc::clone(project)),
        scene_id: Some(scene_id(scene)),
    }
}

fn wait_for(bus: &FrameBus, limit: Duration, check: impl Fn(&Frame) -> bool) -> Option<Arc<Frame>> {
    let until = Instant::now() + limit;
    while Instant::now() < until {
        if let Some(frame) = bus.latest()
            && check(&frame)
        {
            return Some(frame);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    None
}

fn wait_until(limit: Duration, check: impl Fn() -> bool) -> bool {
    let until = Instant::now() + limit;
    while Instant::now() < until {
        if check() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

/// A rebuild that opens a fresh GPU each time.
fn fresh(size: Size, _: u32) -> Result<Compositor, RenderError> {
    Ok(Compositor::new(Gpu::new()?, size))
}

/// Samples the bus until `until` holds, and fails when the bus was ever empty meanwhile.
fn bus_never_empties(bus: &FrameBus, limit: Duration, until: impl Fn() -> bool) {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        assert!(bus.latest().is_some(), "the bus emptied while the device was lost");
        if until() {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("not recovered in {limit:?}");
}

#[test]
fn a_lost_device_is_rebuilt_and_the_bus_never_empties() {
    let Some(gpu) = gpu() else { return };
    let project = two_scenes();
    let compositor = Compositor::new(gpu, Size::new(WIDTH, HEIGHT));
    let trigger = compositor.loss_trigger();
    let (_view, receiver) = watch::channel(view(&project, RED));
    let bus = FrameBus::new();
    let renderer = ProgramRenderer::spawn_with(
        compositor,
        receiver,
        bus.clone(),
        ProgramHooks {
            rebuild: Some(Box::new(fresh)),
            delays: Some(delays()),
            ..ProgramHooks::default()
        },
    )
    .expect("thread");
    let _subscription = bus.subscribe();
    let before = wait_for(&bus, Duration::from_secs(5), |frame| frame.pixel(0, 0) == RED_PIXEL).expect("red");

    trigger.destroy();
    bus_never_empties(&bus, Duration::from_secs(10), || renderer.stats().device_resets() == 1);
    assert!(!renderer.stats().device_lost());
    let after = wait_for(&bus, Duration::from_secs(5), |frame| {
        frame.seq > before.seq + 3 && frame.pixel(0, 0) == RED_PIXEL
    });
    assert!(after.is_some(), "no new frames after the rebuild");
}

#[test]
fn the_scene_preview_comes_back_after_a_lost_device() {
    let Some(gpu) = gpu() else { return };
    let project = two_scenes();
    let compositor = Compositor::new(gpu, Size::new(WIDTH, HEIGHT));
    let trigger = compositor.loss_trigger();
    let (_view, receiver) = watch::channel(view(&project, RED));
    let (_chosen, preview_scene) = watch::channel(Some(scene_id(BLUE)));
    let bus = FrameBus::new();
    let renderer = ProgramRenderer::spawn_with(
        compositor,
        receiver,
        bus.clone(),
        ProgramHooks {
            rebuild: Some(Box::new(fresh)),
            delays: Some(delays()),
            preview_scene: Some(preview_scene),
            ..ProgramHooks::default()
        },
    )
    .expect("thread");
    let client = bus.open_scene_preview(640);
    let shows_blue = || client.latest().is_some_and(|frame| frame.pixel(100, 50) == BLUE_PIXEL);
    assert!(wait_until(Duration::from_secs(5), shows_blue), "no preview");

    trigger.destroy();
    assert!(wait_until(Duration::from_secs(10), || renderer.stats().device_resets() == 1));
    let frames = renderer.stats().preview_frames();
    assert!(
        wait_until(Duration::from_secs(5), || renderer.stats().preview_frames() > frames
            && shows_blue()),
        "no preview after the rebuild"
    );
}

/// The two scenes, both entered with a 10 s linear fade, so a fade is still running when the
/// device goes.
fn fading_scenes() -> Arc<LoadedProject> {
    const FADE: &str = "00000000-0000-4000-8000-000000000020";
    let plain = |number, color: &str| {
        let mut scene = scene(number, json!({ "kind": "color", "color": color }), vec![], &[]);
        scene["settings"]["defaultTransitionId"] = json!(FADE);
        scene
    };
    let mut document = document_with(vec![plain(RED, "#ff0000"), plain(BLUE, "#0000ff")]);
    document["project"]["transitions"] = json!([{ "id": FADE, "durationMs": 10000, "easing": "linear", "type": "fade", "settings": { "curve": "linear" } }]);
    loaded(parse(document))
}

/// The device is lost in the middle of a fade. The new device has no held picture, so what it
/// draws is the plain new scene, and no frame shows a mix of the old device.
#[test]
fn a_device_lost_in_the_middle_of_a_fade_comes_back_with_the_plain_scene() {
    let Some(gpu) = gpu() else { return };
    let project = fading_scenes();
    let compositor = Compositor::new(gpu, Size::new(WIDTH, HEIGHT));
    let trigger = compositor.loss_trigger();
    let (view_sender, receiver) = watch::channel(view(&project, RED));
    let bus = FrameBus::new();
    let renderer = ProgramRenderer::spawn_with(
        compositor,
        receiver,
        bus.clone(),
        ProgramHooks {
            rebuild: Some(Box::new(fresh)),
            delays: Some(delays()),
            ..ProgramHooks::default()
        },
    )
    .expect("thread");
    let _subscription = bus.subscribe();
    wait_for(&bus, Duration::from_secs(5), |frame| frame.pixel(100, 50) == RED_PIXEL).expect("red");

    view_sender.send_replace(view(&project, BLUE));
    let mixed = wait_for(&bus, Duration::from_secs(5), |frame| {
        let [red, _, blue, _] = frame.pixel(100, 50);
        red > 20 && blue > 20
    });
    assert!(mixed.is_some(), "the fade did not start");
    assert_eq!(renderer.stats().transitions(), 1);

    trigger.destroy();
    bus_never_empties(&bus, Duration::from_secs(10), || renderer.stats().device_resets() == 1);
    let rebuilt = MediaClock::now_ns();
    let mut seen = Vec::new();
    while MediaClock::now_ns() < rebuilt + 500_000_000 {
        if let Some(frame) = bus.latest()
            && seen.last().is_none_or(|last| !Arc::ptr_eq(last, &frame))
        {
            seen.push(frame);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    // Frames drawn after the rebuild came from the new device.
    let new: Vec<_> = seen.iter().filter(|frame| frame.drawn_ns > rebuilt).collect();
    assert!(new.len() >= 5, "only {} frames after the rebuild", new.len());
    for frame in new {
        assert_eq!(
            frame.pixel(100, 50),
            BLUE_PIXEL,
            "frame {} carries stale pixels",
            frame.seq
        );
        assert_eq!(
            frame.pixel(5, 5),
            BLUE_PIXEL,
            "frame {} carries stale pixels",
            frame.seq
        );
    }
    assert_eq!(renderer.stats().transitions(), 1, "the fade started again");
}

#[test]
fn pictures_come_back_after_a_rebuild() {
    let Some(_) = gpu() else { return };
    let dir = tempfile::tempdir().expect("dir");
    let sha = store_png(dir.path(), 1, 1, &[255, 0, 0, 255]);
    let mut document = document_with(vec![scene(
        RED,
        json!({ "kind": "color", "color": "#0000ff" }),
        vec![picture(10, [0.0, 0.0, 100.0, 100.0], "fill", 0.0, true)],
        &[],
    )]);
    set_image_asset(&mut document, &sha, 1, 1);
    let project = loaded(parse(document));

    let (_arrivals, arrivals) = watch::channel(0_u64);
    let mut setup = RendererSetup::new(None, false);
    setup.assets = Some(AssetDir {
        dir: dir.path().to_owned(),
        arrivals,
    });
    let compositor = setup
        .open(Size::new(WIDTH, HEIGHT), SoftwareAdapter::Allow)
        .expect("compositor");
    let trigger = compositor.loss_trigger();
    let (_view, receiver) = watch::channel(view(&project, RED));
    let bus = FrameBus::new();
    let (events, mut incoming) = tokio::sync::mpsc::unbounded_channel();
    let renderer = ProgramRenderer::spawn_with(
        compositor,
        receiver,
        bus.clone(),
        ProgramHooks {
            events: Some(events),
            rebuild: Some(Box::new(setup)),
            delays: Some(delays()),
            ..ProgramHooks::default()
        },
    )
    .expect("thread");
    let _subscription = bus.subscribe();
    let picture_shows = |frame: &Frame| frame.pixel(20, 50) == RED_PIXEL && frame.pixel(150, 50) == BLUE_PIXEL;
    let before = wait_for(&bus, Duration::from_secs(5), picture_shows).expect("picture");

    trigger.destroy();
    assert!(wait_until(Duration::from_secs(10), || renderer.stats().device_resets() == 1));
    let after = wait_for(&bus, Duration::from_secs(5), |frame| {
        frame.seq > before.seq + 3 && picture_shows(frame)
    });
    assert!(after.is_some(), "the picture did not come back on the new device");
    drop(renderer);
    while let Ok(event) = incoming.try_recv() {
        assert!(
            !matches!(&event, SourceEvent::Error(error) if error.code == source_error_code::ASSET_MISSING),
            "the reload is quiet: {event:?}"
        );
    }
}

#[test]
fn a_failed_rebuild_is_tried_again() {
    let Some(gpu) = gpu() else { return };
    let project = two_scenes();
    let compositor = Compositor::new(gpu, Size::new(WIDTH, HEIGHT));
    let trigger = compositor.loss_trigger();
    let tries: Arc<Mutex<Vec<(u32, Instant)>>> = Arc::default();
    let seen = Arc::clone(&tries);
    let rebuild = move |size: Size, attempt: u32| {
        seen.lock().expect("tries").push((attempt, Instant::now()));
        if attempt < 3 {
            return Err(RenderError::NoAdapter("the driver is still resetting".to_owned()));
        }
        fresh(size, attempt)
    };
    let (_view, receiver) = watch::channel(view(&project, RED));
    let bus = FrameBus::new();
    let renderer = ProgramRenderer::spawn_with(
        compositor,
        receiver,
        bus.clone(),
        ProgramHooks {
            rebuild: Some(Box::new(rebuild)),
            delays: Some(delays()),
            ..ProgramHooks::default()
        },
    )
    .expect("thread");
    let _subscription = bus.subscribe();
    wait_for(&bus, Duration::from_secs(5), |frame| frame.pixel(0, 0) == RED_PIXEL).expect("red");

    trigger.destroy();
    bus_never_empties(&bus, Duration::from_secs(10), || renderer.stats().device_resets() == 1);
    let tries = tries.lock().expect("tries").clone();
    assert_eq!(
        tries.iter().map(|(attempt, _)| *attempt).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    // At once, then after 20 ms, then after 40 ms more.
    assert!(tries[1].1 - tries[0].1 >= Duration::from_millis(20));
    assert!(tries[2].1 - tries[1].1 >= Duration::from_millis(40));
}

#[test]
fn a_device_lost_again_during_the_rebuild_is_rebuilt_once_more() {
    let Some(gpu) = gpu() else { return };
    let project = two_scenes();
    let compositor = Compositor::new(gpu, Size::new(WIDTH, HEIGHT));
    let trigger = compositor.loss_trigger();
    let first = AtomicBool::new(true);
    let rebuild = move |size: Size, attempt: u32| {
        let compositor = fresh(size, attempt)?;
        if first.swap(false, Ordering::SeqCst) {
            // The new device goes too, before it draws a frame.
            compositor.loss_trigger().destroy();
        }
        Ok(compositor)
    };
    let (_view, receiver) = watch::channel(view(&project, RED));
    let bus = FrameBus::new();
    let renderer = ProgramRenderer::spawn_with(
        compositor,
        receiver,
        bus.clone(),
        ProgramHooks {
            rebuild: Some(Box::new(rebuild)),
            delays: Some(delays()),
            ..ProgramHooks::default()
        },
    )
    .expect("thread");
    let _subscription = bus.subscribe();
    let before = wait_for(&bus, Duration::from_secs(5), |frame| frame.pixel(0, 0) == RED_PIXEL).expect("red");

    trigger.destroy();
    bus_never_empties(&bus, Duration::from_secs(10), || renderer.stats().device_resets() == 2);
    let after = wait_for(&bus, Duration::from_secs(5), |frame| frame.seq > before.seq + 3);
    assert!(after.is_some(), "no frames after the second rebuild");
}

#[test]
fn a_scene_change_during_the_loss_shows_after_the_rebuild() {
    let Some(gpu) = gpu() else { return };
    let project = two_scenes();
    let compositor = Compositor::new(gpu, Size::new(WIDTH, HEIGHT));
    let trigger = compositor.loss_trigger();
    let rebuild = |size: Size, attempt: u32| {
        // Long enough for the scene change below to land while there is no device.
        std::thread::sleep(Duration::from_millis(100));
        fresh(size, attempt)
    };
    let (view_tx, receiver) = watch::channel(view(&project, RED));
    let bus = FrameBus::new();
    let renderer = ProgramRenderer::spawn_with(
        compositor,
        receiver,
        bus.clone(),
        ProgramHooks {
            rebuild: Some(Box::new(rebuild)),
            delays: Some(delays()),
            ..ProgramHooks::default()
        },
    )
    .expect("thread");
    let _subscription = bus.subscribe();
    wait_for(&bus, Duration::from_secs(5), |frame| frame.pixel(0, 0) == RED_PIXEL).expect("red");

    trigger.destroy();
    assert!(wait_until(Duration::from_secs(5), || renderer.stats().device_lost()));
    let lost_at = bus.latest().expect("last frame").seq;
    view_tx.send_replace(view(&project, BLUE));
    assert!(wait_until(Duration::from_secs(10), || renderer.stats().device_resets() == 1));
    let blue = wait_for(&bus, Duration::from_secs(5), |frame| frame.seq > lost_at).expect("a new frame");
    assert_eq!(
        blue.pixel(0, 0),
        BLUE_PIXEL,
        "the first frame after the rebuild shows the new scene"
    );
}

// ---- Sources around a lost device ----

const SCREEN_SOURCE: &str = "00000000-0000-4000-8000-000000000007";

#[derive(Default)]
struct Sinks(Mutex<HashMap<SessionKey, LiveSink>>);

struct Factory(Arc<Sinks>);

struct Open;

impl Session for Open {}

impl SessionFactory for Factory {
    fn open(&self, key: &SessionKey, sink: LiveSink) -> Result<Box<dyn Session>, LiveError> {
        self.0.0.lock().expect("sinks").insert(key.clone(), sink);
        Ok(Box::new(Open))
    }
}

fn project_with_screen() -> Arc<LoadedProject> {
    let screen = json!({
        "id": "00000000-0000-4000-8000-000000000010",
        "name": "Screen",
        "parentGroupId": null,
        "transform": transform(0.0, 0.0, 200.0, 100.0),
        "crop": { "left": 0, "right": 0, "top": 0, "bottom": 0 },
        "appearance": { "opacity": 1 },
        "effects": [],
        "visibility": true,
        "locked": false,
        "type": "screen",
        "sourceId": SCREEN_SOURCE,
        "settings": { "fitMode": "fill", "cornerRadius": 0, "maskSourceId": null, "showCursor": true }
    });
    loaded(parse(document_with(vec![scene(
        RED,
        json!({ "kind": "color", "color": "#000000" }),
        vec![screen],
        &[],
    )])))
}

#[test]
fn sources_report_device_lost_then_recovered() {
    let Some(gpu) = gpu() else { return };
    let project = project_with_screen();
    let sinks = Arc::new(Sinks::default());
    let manager = Arc::new(SourceManager::spawn(Box::new(Factory(Arc::clone(&sinks)))).expect("manager"));
    let mut compositor = Compositor::new(gpu, Size::new(WIDTH, HEIGHT));
    compositor.set_sources(Arc::clone(&manager));
    let trigger = compositor.loss_trigger();
    let rebuilds = Arc::new(AtomicU32::new(0));
    let counted = Arc::clone(&rebuilds);
    let for_rebuild = Arc::clone(&manager);
    let rebuild = move |size: Size, attempt: u32| {
        counted.fetch_add(1, Ordering::SeqCst);
        let mut compositor = fresh(size, attempt)?;
        compositor.set_sources(Arc::clone(&for_rebuild));
        Ok(compositor)
    };

    // The screen keeps delivering frames, as a display does.
    let publishing = Arc::new(AtomicBool::new(true));
    let publisher = {
        let (sinks, publishing) = (Arc::clone(&sinks), Arc::clone(&publishing));
        std::thread::spawn(move || {
            let mut seq = 0;
            while publishing.load(Ordering::SeqCst) {
                seq += 1;
                for sink in sinks.0.lock().expect("sinks").values() {
                    sink.publish(VideoFrame::bgra(seq, 0, 1, 1, 4, vec![0, 0, 255, 255]));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        })
    };

    let (_view, receiver) = watch::channel(view(&project, RED));
    let bus = FrameBus::new();
    let (events, mut incoming) = tokio::sync::mpsc::unbounded_channel();
    let renderer = ProgramRenderer::spawn_with(
        compositor,
        receiver,
        bus.clone(),
        ProgramHooks {
            events: Some(events),
            rebuild: Some(Box::new(rebuild)),
            delays: Some(delays()),
            ..ProgramHooks::default()
        },
    )
    .expect("thread");
    let _subscription = bus.subscribe();
    wait_for(&bus, Duration::from_secs(5), |frame| frame.pixel(100, 50) == RED_PIXEL).expect("the screen draws");

    trigger.destroy();
    assert!(wait_until(Duration::from_secs(10), || renderer.stats().device_resets() == 1));
    wait_for(&bus, Duration::from_secs(5), |frame| frame.pixel(100, 50) == RED_PIXEL).expect("the screen again");
    drop(renderer);
    publishing.store(false, Ordering::SeqCst);
    publisher.join().expect("publisher");

    let mut seen = Vec::new();
    while let Ok(event) = incoming.try_recv() {
        seen.push(event);
    }
    let codes: Vec<String> = seen
        .iter()
        .map(|event| match event {
            SourceEvent::Error(error) => format!("error:{}", error.code),
            SourceEvent::Recovered(_) => "recovered".to_owned(),
        })
        .collect();
    assert_eq!(
        codes,
        vec![
            format!("error:{}", source_error_code::DEVICE_LOST),
            "recovered".to_owned()
        ]
    );
    assert_eq!(
        manager.sessions().len(),
        1,
        "the session stayed open through the loss (D6)"
    );
    assert_eq!(rebuilds.load(Ordering::SeqCst), 1);
}

struct Counting(Arc<Mutex<Vec<SessionKey>>>, Arc<AtomicU32>);
struct Page(Arc<AtomicU32>);
impl Session for Page {}
impl Drop for Page {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
impl SessionFactory for Counting {
    fn open(&self, key: &SessionKey, _: LiveSink) -> Result<Box<dyn Session>, LiveError> {
        self.0.lock().expect("opened").push(key.clone());
        Ok(Box::new(Page(Arc::clone(&self.1))))
    }
}

#[test]
fn a_rebuilt_renderer_keeps_the_browser_engine() {
    let Some(gpu) = gpu() else { return };
    drop(gpu);
    let opened: Arc<Mutex<Vec<SessionKey>>> = Arc::default();
    let closed = Arc::new(AtomicU32::new(0));
    let manager = Arc::new(SourceManager::manual(
        Box::new(Counting(Arc::clone(&opened), Arc::clone(&closed))),
        Duration::from_secs(10),
        Duration::from_secs(2),
    ));
    let mut setup = RendererSetup::new(None, false);
    setup.sources = Some(Arc::clone(&manager));
    setup.browser_engine = std::sync::Arc::new(BrowserEngine { bridge_port: 9473 }.into());
    let size = Size::new(WIDTH, HEIGHT);
    // The device is lost: the Program loop asks the setup for another compositor.
    bridge_render::Rebuild::lost(&mut setup);
    let mut compositor = bridge_render::Rebuild::rebuild(&mut setup, size, 5).expect("compositor");

    let mut document = document_with(vec![scene(
        RED,
        json!({ "kind": "color", "color": "#000000" }),
        vec![browser_element(10)],
        &[],
    )]);
    document["project"]["sources"]
        .as_array_mut()
        .expect("sources")
        .iter_mut()
        .find(|source| source["id"] == BROWSER_SOURCE)
        .expect("browser source")["url"] = json!("https://example.com/overlay");
    let project = parse(document);
    compositor.update_live(&project, project.scenes.first());
    manager.sweep(Instant::now());
    assert!(
        matches!(opened.lock().expect("opened").as_slice(), [SessionKey::Browser(_)]),
        "the rebuilt renderer opened the page"
    );
    // A sleeping renderer prunes with the same engine, so the page stays.
    compositor.prune_live(&project, project.scenes.first());
    manager.sweep(Instant::now() + Duration::from_secs(60));
    assert_eq!(closed.load(Ordering::SeqCst), 0, "pruning kept the page");
    // Without it the session would be let go and closed after its linger time.
    compositor.prune_live(&project, None);
    manager.sweep(Instant::now() + Duration::from_secs(60));
    assert_eq!(closed.load(Ordering::SeqCst), 1);
}

const BROWSER_SOURCE: &str = "00000000-0000-4000-8000-000000000017";

fn browser_element(id: u32) -> serde_json::Value {
    let mut element = picture(id, [0.0, 0.0, 100.0, 100.0], "fill", 0.0, true);
    element["type"] = json!("browser");
    element["sourceId"] = json!(BROWSER_SOURCE);
    element["settings"] = json!({});
    element
}
