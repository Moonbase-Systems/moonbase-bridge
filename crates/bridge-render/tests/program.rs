//! The Program loop: its clock, its consumers, and scene changes.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use bridge_contract::SceneId;
use bridge_project::Project;
use bridge_render::{Compositor, Frame, FrameBus, ProgramRenderer, Size};
use bridge_session::{LoadedProject, ProgramView};
use common::{HEIGHT, WIDTH, gpu, project_with, scene};
use serde_json::json;
use tokio::sync::watch;

const RED: u32 = 2;
const BLUE: u32 = 3;

fn scene_id(id: u32) -> SceneId {
    SceneId::from(format!("00000000-0000-4000-8000-{id:012}").as_str())
}

fn two_scenes() -> Arc<LoadedProject> {
    let project: Project = project_with(vec![
        scene(RED, json!({ "kind": "color", "color": "#ff0000" }), vec![], &[]),
        scene(BLUE, json!({ "kind": "color", "color": "#0000ff" }), vec![], &[]),
    ]);
    Arc::new(LoadedProject {
        revision: 1,
        project,
        issues: Vec::new(),
    })
}

fn view(project: &Arc<LoadedProject>, scene: u32) -> ProgramView {
    ProgramView {
        project: Some(Arc::clone(project)),
        scene_id: Some(scene_id(scene)),
    }
}

struct Running {
    renderer: ProgramRenderer,
    bus: FrameBus,
    view: watch::Sender<ProgramView>,
}

fn start(initial: ProgramView) -> Option<Running> {
    let compositor = Compositor::new(gpu()?, Size::new(WIDTH, HEIGHT));
    let (view, receiver) = watch::channel(initial);
    let bus = FrameBus::new();
    let renderer = ProgramRenderer::spawn(compositor, receiver, bus.clone()).expect("thread");
    Some(Running { renderer, bus, view })
}

/// Polls `bus` until `check` holds, for up to `limit`.
fn wait_for(bus: &FrameBus, limit: Duration, check: impl Fn(&Frame) -> bool) -> Option<Arc<Frame>> {
    let until = Instant::now() + limit;
    while Instant::now() < until {
        if let Some(frame) = bus.latest()
            && check(&frame)
        {
            return Some(frame);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    None
}

#[test]
fn sleeps_without_consumers() {
    let project = two_scenes();
    let Some(running) = start(view(&project, RED)) else {
        return;
    };
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(running.renderer.stats().frames(), 0, "drew with nobody watching");
    assert!(running.bus.latest().is_none());

    let subscription = running.bus.subscribe();
    assert!(
        wait_for(&running.bus, Duration::from_secs(5), |_| true).is_some(),
        "no frame"
    );
    drop(subscription);
    std::thread::sleep(Duration::from_millis(200));
    let frames = running.renderer.stats().frames();
    assert!(running.bus.latest().is_none(), "a stale frame stayed on the bus");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        running.renderer.stats().frames(),
        frames,
        "kept drawing after the last consumer left"
    );
    assert_eq!(
        running.renderer.stats().late_frames(),
        0,
        "the sleep counted as late frames"
    );
}

#[test]
fn draws_thirty_frames_a_second() {
    let project = two_scenes();
    let Some(running) = start(view(&project, RED)) else {
        return;
    };
    let _subscription = running.bus.subscribe();
    let first = wait_for(&running.bus, Duration::from_secs(5), |_| true).expect("first frame");
    let frames = running.renderer.stats().frames();
    std::thread::sleep(Duration::from_secs(1));
    let drawn = running.renderer.stats().frames() - frames;
    assert!((27..=33).contains(&drawn), "{drawn} frames in one second at 30 fps");
    let last = running.bus.latest().expect("frame");
    let ticks = last.seq - first.seq;
    assert!(
        (27..=34).contains(&ticks),
        "the clock moved {ticks} ticks in one second"
    );
}

#[test]
fn a_scene_change_shows_within_a_few_frames() {
    let project = two_scenes();
    let Some(running) = start(view(&project, RED)) else {
        return;
    };
    let _subscription = running.bus.subscribe();
    let red = wait_for(&running.bus, Duration::from_secs(5), |frame| {
        frame.pixel(0, 0) == [255, 0, 0, 255]
    })
    .expect("red frame");

    running.view.send_replace(view(&project, BLUE));
    let switched = running.bus.latest().map_or(red.seq, |frame| frame.seq);
    let blue = wait_for(&running.bus, Duration::from_secs(5), |frame| {
        frame.pixel(0, 0) == [0, 0, 255, 255]
    })
    .expect("blue frame");
    // One tick to pick the change up, two more for the readback ring.
    assert!(
        blue.seq <= switched + 4,
        "blue at frame {}, switched at {switched}",
        blue.seq
    );
}

/// The two scenes at `fps` and `width` pixels wide.
fn slow_project(fps: u32, width: u32) -> Arc<LoadedProject> {
    let mut document = common::document_with(vec![
        scene(RED, json!({ "kind": "color", "color": "#ff0000" }), vec![], &[]),
        scene(BLUE, json!({ "kind": "color", "color": "#0000ff" }), vec![], &[]),
    ]);
    document["project"]["settings"]["outputProfile"]["frameRate"] = json!(fps);
    document["project"]["settings"]["outputProfile"]["width"] = json!(width);
    Arc::new(LoadedProject {
        revision: 1,
        project: common::parse(document),
        issues: Vec::new(),
    })
}

/// Tick 0 is drawn at once and tick 1 is due a second later, so a change made in between falls
/// in the sleep. The scene must be read at the deadline: the first blue frame is tick 1.
#[test]
fn a_scene_change_during_the_sleep_is_drawn_at_the_deadline() {
    let project = slow_project(1, 200);
    let Some(running) = start(view(&project, RED)) else {
        return;
    };
    let began = Instant::now();
    let _subscription = running.bus.subscribe();
    std::thread::sleep(Duration::from_millis(400));
    running.view.send_replace(view(&project, BLUE));
    assert!(
        began.elapsed() < Duration::from_millis(800),
        "the test thread stalled past the deadline of tick 1"
    );
    let blue = wait_for(&running.bus, Duration::from_secs(10), |frame| {
        frame.pixel(0, 0) == [0, 0, 255, 255]
    })
    .expect("blue frame");
    assert_eq!(blue.seq, 1, "the change was drawn a period late");
}

/// A change of the output size during the sleep makes the deadline stale: the loop starts a new
/// clock, draws at once at the new size, and does not draw once more with the old values.
#[test]
fn a_size_change_during_the_sleep_restarts_the_clock() {
    let old = slow_project(1, 200);
    let Some(running) = start(view(&old, RED)) else {
        return;
    };
    let _subscription = running.bus.subscribe();
    std::thread::sleep(Duration::from_millis(400));
    running.view.send_replace(view(&slow_project(1, 120), RED));
    let resized = wait_for(&running.bus, Duration::from_secs(10), |frame| frame.width == 120).expect("new size");
    assert_eq!(
        resized.seq, 0,
        "the first frame at the new size is tick 0 of a new clock"
    );
    assert_eq!(running.renderer.stats().late_frames(), 0);
}

#[test]
fn waits_for_a_document() {
    let project = two_scenes();
    let Some(running) = start(ProgramView::default()) else {
        return;
    };
    let _subscription = running.bus.subscribe();
    std::thread::sleep(Duration::from_millis(200));
    assert!(running.bus.latest().is_none(), "drew without a document");

    running.view.send_replace(view(&project, BLUE));
    let frame = wait_for(&running.bus, Duration::from_secs(5), |_| true).expect("frame");
    assert_eq!((frame.width, frame.height), (200, 100));
}

#[test]
fn a_missing_picture_is_reported_once_and_recovers_when_its_file_arrives() {
    use bridge_render::{AssetDir, ProgramRenderer as Renderer, SourceEvent};
    use common::{document_with, parse, picture, set_image_asset, store_png};

    let Some(gpu) = gpu() else { return };
    let dir = tempfile::tempdir().expect("dir");
    let staging = tempfile::tempdir().expect("staging");
    // The file exists only in `staging` until the "upload" below.
    let sha = store_png(staging.path(), 1, 1, &[255, 0, 0, 255]);
    let mut document = document_with(vec![scene(
        RED,
        json!({ "kind": "none" }),
        vec![picture(10, [0.0, 0.0, 100.0, 100.0], "fill", 0.0, true)],
        &[],
    )]);
    set_image_asset(&mut document, &sha, 1, 1);
    let loaded = Arc::new(LoadedProject {
        revision: 1,
        project: parse(document),
        issues: Vec::new(),
    });

    let mut compositor = Compositor::new(gpu, Size::new(WIDTH, HEIGHT));
    let (arrivals, arrivals_rx) = watch::channel(0_u64);
    compositor.set_assets(AssetDir {
        dir: dir.path().to_owned(),
        arrivals: arrivals_rx,
    });
    let (_view, receiver) = watch::channel(view(&loaded, RED));
    let bus = FrameBus::new();
    let (events_tx, events) = std::sync::mpsc::channel();
    let (tokio_tx, mut tokio_rx) = tokio::sync::mpsc::unbounded_channel();
    std::thread::spawn(move || {
        while let Some(event) = tokio_rx.blocking_recv() {
            if events_tx.send(event).is_err() {
                return;
            }
        }
    });
    let _renderer = Renderer::spawn_with_events(compositor, receiver, bus.clone(), Some(tokio_tx)).expect("thread");
    let _subscription = bus.subscribe();

    let first = events.recv_timeout(Duration::from_secs(5)).expect("source.error");
    let SourceEvent::Error(error) = first else {
        panic!("expected an error, got {first:?}")
    };
    assert_eq!(error.code, "asset_missing");
    assert_eq!(error.source_id.as_ref(), common::IMAGE_SOURCE);
    assert_eq!(error.asset_id.as_deref(), Some(common::IMAGE_ASSET));
    std::thread::sleep(Duration::from_millis(300));
    assert!(events.try_recv().is_err(), "the error went out more than once");

    std::fs::copy(staging.path().join(&sha), dir.path().join(&sha)).expect("upload");
    arrivals.send_modify(|count| *count += 1);
    let recovered = events.recv_timeout(Duration::from_secs(5)).expect("source.recovered");
    assert!(
        matches!(recovered, SourceEvent::Recovered(ref payload) if payload.source_id.as_ref() == common::IMAGE_SOURCE)
    );
    assert!(
        wait_for(&bus, Duration::from_secs(5), |frame| frame.pixel(50, 50)
            == [255, 0, 0, 255])
        .is_some(),
        "the picture never showed"
    );
}

#[test]
fn a_missing_mask_is_reported_on_its_source_and_hides_the_element() {
    use bridge_render::{AssetDir, ProgramRenderer as Renderer, SourceEvent};
    use common::{document_with, parse, set_image_asset, shape};

    let Some(gpu) = gpu() else { return };
    let dir = tempfile::tempdir().expect("dir");
    let mut element = shape(10, [0.0, 0.0, 100.0, 100.0], &json!({ "fillColor": "#ff0000" }));
    element["effects"] = json!([{
        "id": "00000000-0000-4000-9000-000000000001", "name": "Mask", "enabled": true, "type": "mask",
        "parameters": { "sourceId": common::IMAGE_SOURCE, "mode": "alpha", "inverted": false }
    }]);
    let mut document = document_with(vec![scene(RED, json!({ "kind": "none" }), vec![element], &[])]);
    set_image_asset(&mut document, &"0".repeat(64), 1, 1);
    let loaded = Arc::new(LoadedProject {
        revision: 1,
        project: parse(document),
        issues: Vec::new(),
    });

    let mut compositor = Compositor::new(gpu, Size::new(WIDTH, HEIGHT));
    let (_arrivals, arrivals_rx) = watch::channel(0_u64);
    compositor.set_assets(AssetDir {
        dir: dir.path().to_owned(),
        arrivals: arrivals_rx,
    });
    let (_view, receiver) = watch::channel(view(&loaded, RED));
    let bus = FrameBus::new();
    let (events_tx, mut events) = tokio::sync::mpsc::unbounded_channel();
    let _renderer = Renderer::spawn_with_events(compositor, receiver, bus.clone(), Some(events_tx)).expect("thread");
    let _subscription = bus.subscribe();

    let frame = wait_for(&bus, Duration::from_secs(5), |_| true).expect("frame");
    assert_eq!(frame.pixel(50, 50), [0, 0, 0, 255], "drawn without its mask");
    let first = events.blocking_recv().expect("source.error");
    let SourceEvent::Error(error) = first else {
        panic!("expected an error, got {first:?}")
    };
    assert_eq!(error.code, "asset_missing");
    assert_eq!(error.source_id.as_ref(), common::IMAGE_SOURCE);
    assert_eq!(error.asset_id.as_deref(), Some(common::IMAGE_ASSET));
    assert_eq!(
        error.element_id.as_deref(),
        Some("00000000-0000-4000-8000-000000000010")
    );
    std::thread::sleep(Duration::from_millis(300));
    assert!(events.try_recv().is_err(), "the error went out more than once");
}
