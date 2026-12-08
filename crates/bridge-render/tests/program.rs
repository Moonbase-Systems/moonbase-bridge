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
