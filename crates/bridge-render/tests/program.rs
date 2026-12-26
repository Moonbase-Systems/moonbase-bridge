//! The Program loop: its clock, its consumers, and scene changes.

mod common;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bridge_contract::SceneId;
use bridge_platform::{
    LiveError, LiveSink, MediaClock, Session, SessionFactory, SessionKey, SourceManager, TickHint, VideoFrame,
};
use bridge_project::Project;
use bridge_render::{Compositor, Frame, FrameBus, PreviewSubscription, ProgramHooks, ProgramRenderer, Size};
use bridge_session::{LoadedProject, ProgramView};
use common::{HEIGHT, WIDTH, document_with, gpu, parse, project_with, scene, transform};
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

/// Video decoders align to the tick the hint names, so it is the time the tick was due, on a grid
/// one period apart, and not the time its draw began, which a slow draw moves.
#[test]
fn the_tick_hint_names_the_planned_time_of_each_tick() {
    // 60 fps at a large picture: the draws take longer than a period, so they are late and uneven.
    let project = project_at(60, 1920);
    let Some(mut compositor) = gpu().map(|gpu| Compositor::new(gpu, Size::new(WIDTH, HEIGHT))) else {
        return;
    };
    let hint = Arc::new(TickHint::new());
    compositor.set_tick_hint(Arc::clone(&hint));
    let (_view, receiver) = watch::channel(view(&project, RED));
    let bus = FrameBus::new();
    let _renderer = ProgramRenderer::spawn(compositor, receiver, bus.clone()).expect("thread");
    let _subscription = bus.subscribe();
    let until = Instant::now() + Duration::from_secs(10);
    let mut seen: Vec<u64> = Vec::new();
    while seen.len() < 40 && Instant::now() < until {
        if let Some(tick) = hint.get() {
            assert_eq!(tick.period_ns, 16_666_666, "the period of the Program");
            if seen.last() != Some(&tick.planned_ns) {
                seen.push(tick.planned_ns);
            }
        }
        std::thread::sleep(Duration::from_micros(300));
    }
    assert!(seen.len() >= 20, "{} ticks", seen.len());
    let first = seen[0];
    for planned in &seen {
        // However long the draws took, every tick is on the grid of the first one.
        let off = (planned - first) % 16_666_666;
        let off = off.min(16_666_666 - off);
        assert!(off <= 500_000, "a tick {off} ns off the grid");
    }
}

/// A frame shows the sources as they are when it is drawn, so the frames must be drawn one period
/// apart. A wait on the 15.6 ms system timer of Windows spreads them over more than 20 ms.
#[test]
fn frames_are_drawn_one_period_apart() {
    let project = project_at(60, 200);
    let Some(running) = start(view(&project, RED)) else {
        return;
    };
    let _subscription = running.bus.subscribe();
    let first = wait_for(&running.bus, Duration::from_secs(10), |_| true).expect("first frame");
    let mut seen = Vec::new();
    // Two seconds of frames, however long a loaded machine takes for them.
    while seen.len() < 120 {
        let now = MediaClock::now_ns();
        assert!(now < first.drawn_ns + 20_000_000_000, "only {} frames", seen.len());
        collect_until(&running.bus, now + 100_000_000, &mut seen);
    }
    // How far each frame is from the grid of the first, and then from the middle of them all: the
    // first one can itself be late.
    let mut off: Vec<i128> = seen
        .iter()
        .map(|frame| {
            let due = i128::from(frame.seq - first.seq) * 1_000_000_000 / 60;
            i128::from(frame.drawn_ns - first.drawn_ns) - due
        })
        .collect();
    let middle = median(&mut off);
    let mut jitter: Vec<i128> = off.iter().map(|off| (off - middle).abs()).collect();
    let jitter = median(&mut jitter);
    assert!(
        jitter < 3_000_000,
        "half of the frames are more than {} us off",
        jitter / 1000
    );
}

fn median(values: &mut [i128]) -> i128 {
    values.sort_unstable();
    values[values.len() / 2]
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
fn project_at(fps: u32, width: u32) -> Arc<LoadedProject> {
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

/// A frame drawn this soon after a change may still show the state before it: the loop reads the
/// view a moment before it stamps the frame, and a loaded machine can stop it in between.
const CHANGE_MARGIN_NS: u64 = 150_000_000;

/// Collects the new frames of `bus` until `until` on the media clock. Under load the renderer can
/// publish two frames at once and only the newer is seen, so the tests look at what each frame
/// shows and when it was drawn, not at which numbers arrive.
fn collect_until(bus: &FrameBus, until: u64, seen: &mut Vec<Arc<Frame>>) {
    while MediaClock::now_ns() < until {
        if let Some(frame) = bus.latest()
            && seen.last().is_none_or(|last| !Arc::ptr_eq(last, &frame))
        {
            seen.push(frame);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// At 2 fps nearly every change falls in the sleep between two frames. The scene must be read at
/// the deadline: every frame drawn after a change shows it, the very next one included.
#[test]
fn a_scene_change_during_the_sleep_is_drawn_at_the_deadline() {
    let project = project_at(2, 200);
    let Some(running) = start(view(&project, RED)) else {
        return;
    };
    let _subscription = running.bus.subscribe();
    let mut seen = Vec::new();
    let first = wait_for(&running.bus, Duration::from_secs(10), |_| true).expect("first frame");
    let mut changes = vec![(0, 0, RED)];
    // 700 ms against a period of 500 ms: the changes meet five phases of the sleep.
    for index in 1..=6_u64 {
        let before = MediaClock::now_ns();
        let scene = if index % 2 == 1 { BLUE } else { RED };
        running.view.send_replace(view(&project, scene));
        changes.push((before, MediaClock::now_ns(), scene));
        collect_until(&running.bus, first.drawn_ns.max(before) + 700_000_000, &mut seen);
    }
    let mut checked = 0;
    for frame in &seen {
        // The last change that began before the frame was drawn decides what it shows.
        let (_, after, scene) = *changes
            .iter()
            .rfind(|(before, _, _)| *before <= frame.drawn_ns)
            .expect("the scene at the start");
        if frame.drawn_ns < after + CHANGE_MARGIN_NS {
            continue;
        }
        let expected = if scene == BLUE {
            [0, 0, 255, 255]
        } else {
            [255, 0, 0, 255]
        };
        let since = (frame.drawn_ns - after) / 1_000_000;
        assert_eq!(
            frame.pixel(0, 0),
            expected,
            "frame {} was drawn {since} ms after the change",
            frame.seq
        );
        checked += 1;
    }
    assert!(checked >= 4, "only {checked} of {} frames could be checked", seen.len());
}

/// A change of the output size during the sleep makes the deadline stale: the loop starts a new
/// clock within a period, and draws nothing with the old values after that.
#[test]
fn a_size_change_during_the_sleep_restarts_the_clock() {
    const PERIOD_NS: u64 = 1_000_000_000;
    let old = project_at(1, 200);
    let Some(running) = start(view(&old, RED)) else {
        return;
    };
    let _subscription = running.bus.subscribe();
    wait_for(&running.bus, Duration::from_secs(10), |_| true).expect("first frame");
    let before = MediaClock::now_ns();
    running.view.send_replace(view(&project_at(1, 120), RED));
    let after = MediaClock::now_ns();
    let mut seen = Vec::new();
    collect_until(&running.bus, after + 4 * PERIOD_NS, &mut seen);
    let resized: Vec<_> = seen.iter().filter(|frame| frame.width == 120).collect();
    assert!(!resized.is_empty(), "no frame at the new size");
    // Frame `seq` is drawn `seq` periods after the new clock started, also when the frames before
    // it were not seen. A late draw only makes the start look later, so the earliest is the best.
    let mut earliest = u64::MAX;
    for frame in &resized {
        let started = frame.drawn_ns - frame.seq * PERIOD_NS;
        assert!(
            started >= before,
            "frame {} belongs to a clock that started {} ms before the change",
            frame.seq,
            (before - started) / 1_000_000
        );
        earliest = earliest.min(started);
    }
    assert!(
        earliest <= after + PERIOD_NS + CHANGE_MARGIN_NS,
        "the new clock started {} ms after the change",
        (earliest - after) / 1_000_000
    );
    assert!(
        seen.iter()
            .filter(|frame| frame.width != 120)
            .all(|frame| frame.drawn_ns < after + CHANGE_MARGIN_NS),
        "a frame was drawn at the old size after the change"
    );
    assert_eq!(running.renderer.stats().late_frames(), 0);
}

/// Frame period at 30 fps, and the 300 ms fade of [`fading`] in periods.
const PERIOD_NS: u64 = 33_333_333;
const FADE_NS: u64 = 300_000_000;

/// The two scenes, both entered with a 300 ms linear fade, in the project `id`.
fn fading(id: &str) -> Arc<LoadedProject> {
    const FADE: &str = "00000000-0000-4000-8000-000000000020";
    let plain = |number, color: &str| {
        let mut scene = scene(number, json!({ "kind": "color", "color": color }), vec![], &[]);
        scene["settings"]["defaultTransitionId"] = json!(FADE);
        scene
    };
    let mut document = common::document_with(vec![plain(RED, "#ff0000"), plain(BLUE, "#0000ff")]);
    document["project"]["id"] = json!(id);
    document["project"]["transitions"] = json!([{ "id": FADE, "durationMs": 300, "easing": "linear", "type": "fade", "settings": { "curve": "linear" } }]);
    Arc::new(LoadedProject {
        revision: 1,
        project: common::parse(document),
        issues: Vec::new(),
    })
}

/// The `[r, g, b]` of the middle of a frame.
fn centre(frame: &Frame) -> [u8; 3] {
    let [r, g, b, _] = frame.pixel(100, 50);
    [r, g, b]
}

const PURE_RED: [u8; 3] = [255, 0, 0];
const PURE_BLUE: [u8; 3] = [0, 0, 255];

#[test]
fn a_scene_with_a_fade_enters_through_rising_blue_and_ends_pure() {
    let project = fading("00000000-0000-4000-8000-0000000000a1");
    let Some(running) = start(view(&project, RED)) else {
        return;
    };
    let _subscription = running.bus.subscribe();
    wait_for(&running.bus, Duration::from_secs(5), |frame| centre(frame) == PURE_RED).expect("red frame");

    let before = MediaClock::now_ns();
    running.view.send_replace(view(&project, BLUE));
    let mut seen = Vec::new();
    collect_until(&running.bus, before + FADE_NS + 600_000_000, &mut seen);
    let after: Vec<_> = seen.iter().filter(|frame| frame.drawn_ns >= before).collect();

    let blues: Vec<u8> = after.iter().map(|frame| centre(frame)[2]).collect();
    assert!(
        blues.windows(2).all(|pair| pair[0] <= pair[1]),
        "blue is not rising: {blues:?}"
    );
    let mut steps = blues.clone();
    steps.dedup();
    let between = steps.iter().filter(|blue| (1..=254).contains(*blue)).count();
    assert!(between >= 6, "only {between} mixed values: {steps:?}");
    let done = after
        .iter()
        .find(|frame| centre(frame) == PURE_BLUE)
        .expect("a pure blue frame");
    assert!(
        done.drawn_ns <= before + FADE_NS + 3 * PERIOD_NS,
        "pure blue {} ms after the change",
        (done.drawn_ns - before) / 1_000_000
    );
    assert!(
        after
            .iter()
            .filter(|frame| frame.drawn_ns > done.drawn_ns)
            .all(|frame| centre(frame) == PURE_BLUE)
    );
    assert_eq!(running.renderer.stats().transitions(), 1);
}

#[test]
fn a_scene_without_a_transition_changes_at_once_with_nothing_between() {
    let project = two_scenes();
    let Some(running) = start(view(&project, RED)) else {
        return;
    };
    let _subscription = running.bus.subscribe();
    wait_for(&running.bus, Duration::from_secs(5), |frame| centre(frame) == PURE_RED).expect("red frame");

    let before = MediaClock::now_ns();
    running.view.send_replace(view(&project, BLUE));
    let mut seen = Vec::new();
    collect_until(&running.bus, before + 500_000_000, &mut seen);
    assert!(
        seen.iter().all(|frame| [PURE_RED, PURE_BLUE].contains(&centre(frame))),
        "a mixed frame: {:?}",
        seen.iter().map(|frame| centre(frame)).collect::<Vec<_>>()
    );
    let blue = seen
        .iter()
        .find(|frame| centre(frame) == PURE_BLUE)
        .expect("blue frame");
    assert!(
        blue.drawn_ns <= before + 2 * PERIOD_NS,
        "blue {} ms after the change",
        (blue.drawn_ns - before) / 1_000_000
    );
    assert_eq!(running.renderer.stats().transitions(), 0);
}

/// A change in the middle of a fade starts from the mixed picture: no frame jumps by more than
/// one step of the fade from the one before it.
#[test]
fn a_change_in_the_middle_of_a_fade_does_not_jump() {
    let project = fading("00000000-0000-4000-8000-0000000000a1");
    let Some(running) = start(view(&project, RED)) else {
        return;
    };
    let _subscription = running.bus.subscribe();
    wait_for(&running.bus, Duration::from_secs(5), |frame| centre(frame) == PURE_RED).expect("red frame");

    let before = MediaClock::now_ns();
    running.view.send_replace(view(&project, BLUE));
    let mut seen = Vec::new();
    collect_until(&running.bus, before + 100_000_000, &mut seen);
    running.view.send_replace(view(&project, RED));
    collect_until(&running.bus, before + FADE_NS + 700_000_000, &mut seen);

    // One step of the fade: 255 levels in a share of 33.3 / 300 of it.
    let step = 255.0 * 33.4 / 300.0;
    let mut compared = 0;
    let mut turned = false;
    for pair in seen.windows(2) {
        let [a, b] = [centre(&pair[0]), centre(&pair[1])];
        turned |= b[2] < a[2];
        // A frame that was not seen leaves a gap of more steps.
        let gap = pair[1].seq.saturating_sub(pair[0].seq);
        if gap == 0 {
            continue;
        }
        let allowed = (step * f64::from(u32::try_from(gap).unwrap_or(u32::MAX))).ceil() + 2.0;
        for channel in 0..3 {
            let jump = f64::from(a[channel].abs_diff(b[channel]));
            assert!(
                jump <= allowed,
                "frame {} jumped by {jump} in channel {channel}: {a:?} then {b:?}",
                pair[1].seq
            );
        }
        compared += 1;
    }
    assert!(compared >= 20, "only {compared} frames compared");
    assert!(turned, "the fade never turned back");
    assert_eq!(centre(seen.last().expect("frames")), PURE_RED);
    assert_eq!(running.renderer.stats().transitions(), 2);
}

#[test]
fn another_project_cuts() {
    let first = fading("00000000-0000-4000-8000-0000000000a1");
    let second = fading("00000000-0000-4000-8000-0000000000a2");
    let Some(running) = start(view(&first, RED)) else {
        return;
    };
    let _subscription = running.bus.subscribe();
    wait_for(&running.bus, Duration::from_secs(5), |frame| centre(frame) == PURE_RED).expect("red frame");

    running.view.send_replace(view(&second, BLUE));
    let mut seen = Vec::new();
    collect_until(&running.bus, MediaClock::now_ns() + 500_000_000, &mut seen);
    assert!(
        seen.iter().all(|frame| [PURE_RED, PURE_BLUE].contains(&centre(frame))),
        "a mixed frame: {:?}",
        seen.iter().map(|frame| centre(frame)).collect::<Vec<_>>()
    );
    assert_eq!(centre(seen.last().expect("frames")), PURE_BLUE);
    assert_eq!(running.renderer.stats().transitions(), 0);
}

#[test]
fn a_change_made_while_nobody_watches_shows_at_once() {
    let project = fading("00000000-0000-4000-8000-0000000000a1");
    let Some(running) = start(view(&project, RED)) else {
        return;
    };
    let subscription = running.bus.subscribe();
    wait_for(&running.bus, Duration::from_secs(5), |frame| centre(frame) == PURE_RED).expect("red frame");
    drop(subscription);
    std::thread::sleep(Duration::from_millis(300));
    assert!(running.bus.latest().is_none(), "the loop did not sleep");

    running.view.send_replace(view(&project, BLUE));
    let _subscription = running.bus.subscribe();
    let mut seen = Vec::new();
    collect_until(&running.bus, MediaClock::now_ns() + 600_000_000, &mut seen);
    assert!(!seen.is_empty(), "no frame");
    assert!(
        seen.iter().all(|frame| centre(frame) == PURE_BLUE),
        "a frame was not blue: {:?}",
        seen.iter().map(|frame| centre(frame)).collect::<Vec<_>>()
    );
    assert_eq!(running.renderer.stats().transitions(), 0);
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

// ---- A sleeping renderer and the sources of the document it left ----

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

fn display(id: &str) -> SessionKey {
    SessionKey::Display {
        id: id.to_owned(),
        cursor: true,
    }
}

/// A document whose first scene (`RED`) shows the screen source on `display_id`, and whose second
/// scene (`BLUE`) shows `blue_shows_screen`'s choice: the same screen or nothing.
fn screen_project(display_id: &str, revision: u64, blue_shows_screen: bool) -> Arc<LoadedProject> {
    let screen = |number: u32| {
        json!({
            "id": format!("00000000-0000-4000-8000-{number:012}"),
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
        })
    };
    let background = json!({ "kind": "color", "color": "#000000" });
    let mut document = document_with(vec![
        scene(RED, background.clone(), vec![screen(10)], &[]),
        scene(
            BLUE,
            background,
            if blue_shows_screen { vec![screen(11)] } else { vec![] },
            &[],
        ),
    ]);
    for source in document["project"]["sources"].as_array_mut().expect("sources") {
        if source["id"] == SCREEN_SOURCE {
            source["displayId"] = json!(display_id);
        }
    }
    Arc::new(LoadedProject {
        revision,
        project: parse(document),
        issues: Vec::new(),
    })
}

struct Asleep {
    running: Running,
    manager: Arc<SourceManager>,
    sinks: Arc<Sinks>,
}

/// Draws `initial` once with a consumer, then drops the consumer and waits until the renderer sleeps.
fn put_to_sleep(initial: &Arc<LoadedProject>) -> Option<Asleep> {
    let sinks = Arc::new(Sinks::default());
    let manager = Arc::new(SourceManager::manual(
        Box::new(Factory(Arc::clone(&sinks))),
        Duration::from_secs(10),
        Duration::from_secs(1),
    ));
    let mut compositor = Compositor::new(gpu()?, Size::new(WIDTH, HEIGHT));
    compositor.set_sources(Arc::clone(&manager));
    let (view_sender, receiver) = watch::channel(view(initial, RED));
    let bus = FrameBus::new();
    let renderer = ProgramRenderer::spawn(compositor, receiver, bus.clone()).expect("thread");
    let running = Running {
        renderer,
        bus,
        view: view_sender,
    };
    let subscription = running.bus.subscribe();
    wait_for(&running.bus, Duration::from_secs(5), |_| true).expect("a frame");
    assert!(
        manager.sessions().iter().any(|(key, _)| *key == display("display-1")),
        "the renderer subscribed to the screen"
    );
    drop(subscription);
    let until = Instant::now() + Duration::from_secs(5);
    while running.bus.latest().is_some() {
        assert!(Instant::now() < until, "the renderer did not go to sleep");
        std::thread::sleep(Duration::from_millis(5));
    }
    Some(Asleep {
        running,
        manager,
        sinks,
    })
}

/// Sweeps the manager as if the linger time had passed, for up to `limit`, until `done` holds.
fn sweep_until(manager: &SourceManager, limit: Duration, done: impl Fn(&SourceManager) -> bool) -> bool {
    let until = Instant::now() + limit;
    while Instant::now() < until {
        manager.sweep(Instant::now() + Duration::from_secs(11));
        if done(manager) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

fn has_session(manager: &SourceManager, key: &SessionKey) -> bool {
    manager.sessions().iter().any(|(open, _)| open == key)
}

#[test]
fn a_source_of_an_old_document_is_let_go_while_program_sleeps() {
    let Some(asleep) = put_to_sleep(&screen_project("display-1", 1, false)) else {
        return;
    };
    // The scene changes while nobody watches, to one that does not show the screen.
    asleep
        .running
        .view
        .send_replace(view(&screen_project("display-1", 1, false), BLUE));
    assert!(
        sweep_until(&asleep.manager, Duration::from_secs(1), |manager| !has_session(
            manager,
            &display("display-1")
        )),
        "the sleeping renderer still holds a screen the scene does not show"
    );
    assert!(asleep.running.bus.latest().is_none(), "it drew while asleep");
}

#[test]
fn a_source_still_shown_stays_while_program_sleeps() {
    let Some(asleep) = put_to_sleep(&screen_project("display-1", 1, true)) else {
        return;
    };
    // A paused stream. The next scene shows the same screen.
    asleep.running.bus.keep_sources(true);
    asleep
        .running
        .view
        .send_replace(view(&screen_project("display-1", 1, true), BLUE));
    std::thread::sleep(Duration::from_millis(3000));
    asleep.manager.sweep(Instant::now() + Duration::from_secs(11));
    assert!(
        has_session(&asleep.manager, &display("display-1")),
        "the sleeping renderer let go of a screen the scene still shows"
    );

    // The stream ends: nobody needs the screen any more.
    asleep.running.bus.keep_sources(false);
    assert!(
        sweep_until(&asleep.manager, Duration::from_secs(5), |manager| !has_session(
            manager,
            &display("display-1")
        )),
        "the screen stayed open after the stream"
    );
}

#[test]
fn a_screen_nobody_watches_is_let_go_after_the_hold_and_comes_back() {
    let Some(asleep) = put_to_sleep(&screen_project("display-1", 1, true)) else {
        return;
    };
    let key = display("display-1");
    // Held for a moment: a tab that was hidden opens the stream again.
    std::thread::sleep(Duration::from_millis(1000));
    asleep.manager.sweep(Instant::now() + Duration::from_secs(11));
    assert!(has_session(&asleep.manager, &key), "let go at once");
    assert!(
        sweep_until(&asleep.manager, Duration::from_secs(5), |manager| !has_session(
            manager, &key
        )),
        "a screen nobody watches stayed open"
    );
    assert!(asleep.running.renderer.stats().live_sources().is_empty());

    let _subscription = asleep.running.bus.subscribe();
    let until = Instant::now() + Duration::from_secs(5);
    while !has_session(&asleep.manager, &key) {
        assert!(Instant::now() < until, "the screen did not come back");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_sleeping_program_opens_nothing_and_wakes_with_the_new_source() {
    let Some(asleep) = put_to_sleep(&screen_project("display-1", 1, false)) else {
        return;
    };
    // Another document: the same source id now captures another display.
    asleep
        .running
        .view
        .send_replace(view(&screen_project("display-2", 2, false), RED));
    assert!(
        sweep_until(&asleep.manager, Duration::from_secs(1), |manager| !has_session(
            manager,
            &display("display-1")
        )),
        "the old display stayed open"
    );
    std::thread::sleep(Duration::from_millis(600));
    asleep.manager.sweep(Instant::now());
    assert!(
        !has_session(&asleep.manager, &display("display-2")),
        "the sleeping renderer opened a source"
    );

    let _subscription = asleep.running.bus.subscribe();
    let until = Instant::now() + Duration::from_secs(5);
    while !has_session(&asleep.manager, &display("display-2")) {
        assert!(
            Instant::now() < until,
            "the woken renderer did not ask for the new display"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    asleep.manager.sweep(Instant::now());
    let sinks = asleep.sinks.0.lock().expect("sinks");
    sinks[&display("display-2")].publish(VideoFrame::bgra(1, 0, 1, 1, 4, vec![0, 0, 255, 255]));
    drop(sinks);
    let drawn = wait_for(&asleep.running.bus, Duration::from_secs(5), |frame| {
        frame.pixel(100, 50) == [255, 0, 0, 255]
    });
    assert!(drawn.is_some(), "the new display is not drawn");
}

// ---- The scene preview ----

const CLEAR_RED: [u8; 4] = [255, 0, 0, 255];
const CLEAR_BLUE: [u8; 4] = [0, 0, 255, 255];

/// Sessions of screens and films, with every open kept.
#[derive(Default)]
struct Opened(Mutex<Vec<(SessionKey, LiveSink)>>);

impl Opened {
    fn count(&self, key: &SessionKey) -> usize {
        self.0
            .lock()
            .expect("opened")
            .iter()
            .filter(|(open, _)| open == key)
            .count()
    }

    /// Publishes a red pixel on every session of `key`.
    fn publish_red(&self, key: &SessionKey) {
        for (_, sink) in self.0.lock().expect("opened").iter().filter(|(open, _)| open == key) {
            sink.publish(VideoFrame::bgra(1, 0, 1, 1, 4, vec![0, 0, 255, 255]));
        }
    }
}

struct Counting(Arc<Opened>);

impl SessionFactory for Counting {
    fn open(&self, key: &SessionKey, sink: LiveSink) -> Result<Box<dyn Session>, LiveError> {
        self.0.0.lock().expect("opened").push((key.clone(), sink));
        Ok(Box::new(Open))
    }
}

struct Previewing {
    running: Running,
    chosen: watch::Sender<Option<SceneId>>,
    fault: Arc<AtomicBool>,
    manager: Arc<SourceManager>,
    opened: Arc<Opened>,
}

/// A renderer with a scene preview of `chosen`, and nobody watching yet.
fn previewing(initial: ProgramView, chosen: Option<u32>) -> Option<Previewing> {
    let opened = Arc::new(Opened::default());
    let manager = Arc::new(SourceManager::manual(
        Box::new(Counting(Arc::clone(&opened))),
        Duration::from_secs(10),
        Duration::from_secs(1),
    ));
    let mut compositor = Compositor::new(gpu()?, Size::new(WIDTH, HEIGHT));
    compositor.set_sources(Arc::clone(&manager));
    let (view, receiver) = watch::channel(initial);
    let (chosen, preview_scene) = watch::channel(chosen.map(scene_id));
    let fault = Arc::new(AtomicBool::new(false));
    let bus = FrameBus::new();
    let renderer = ProgramRenderer::spawn_with(
        compositor,
        receiver,
        bus.clone(),
        ProgramHooks {
            preview_scene: Some(preview_scene),
            preview_fault: Some(Arc::clone(&fault)),
            ..ProgramHooks::default()
        },
    )
    .expect("thread");
    Some(Previewing {
        running: Running { renderer, bus, view },
        chosen,
        fault,
        manager,
        opened,
    })
}

/// Polls the scene preview until `check` holds, sweeping the sessions meanwhile.
fn preview_until(
    rig: &Previewing,
    client: &PreviewSubscription,
    check: impl Fn(Option<&Frame>) -> bool,
    each: impl Fn(),
) -> bool {
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        rig.manager.sweep(Instant::now());
        each();
        if check(client.latest().as_deref()) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

fn shows(color: [u8; 4]) -> impl Fn(Option<&Frame>) -> bool {
    move |frame| frame.is_some_and(|frame| frame.pixel(frame.width / 2, frame.height / 2) == color)
}

#[test]
fn the_preview_draws_another_scene_than_program() {
    let project = two_scenes();
    let Some(rig) = previewing(view(&project, RED), Some(BLUE)) else {
        return;
    };
    let _program = rig.running.bus.subscribe();
    let client = rig.running.bus.open_scene_preview(640);
    assert!(
        preview_until(&rig, &client, shows(CLEAR_BLUE), || {}),
        "no preview of the blue scene"
    );
    let size = client.latest().map(|frame| (frame.width, frame.height));
    assert_eq!(size, Some((200, 100)), "not larger than Program");
    let program = wait_for(&rig.running.bus, Duration::from_secs(5), |_| true).expect("frame");
    assert_eq!(program.pixel(100, 50), CLEAR_RED);
    let frames = rig.running.renderer.stats().preview_frames();
    std::thread::sleep(Duration::from_secs(1));
    let drawn = rig.running.renderer.stats().preview_frames() - frames;
    assert!(drawn <= 11, "{drawn} previews in a second");
}

#[test]
fn without_a_reader_there_is_no_preview_and_it_opens_nothing() {
    let project = screen_project("display-1", 1, false);
    // Program shows no screen; the chosen scene does.
    let Some(rig) = previewing(view(&project, BLUE), Some(RED)) else {
        return;
    };
    let _program = rig.running.bus.subscribe();
    wait_for(&rig.running.bus, Duration::from_secs(5), |_| true).expect("frame");
    std::thread::sleep(Duration::from_millis(500));
    rig.manager.sweep(Instant::now());
    assert_eq!(rig.running.renderer.stats().preview_frames(), 0);
    assert_eq!(rig.running.renderer.stats().preview_skipped(), 0);
    assert!(
        rig.manager.sessions().is_empty(),
        "a source of the preview was asked for"
    );
}

#[test]
fn the_scene_on_program_is_not_drawn_again() {
    let project = two_scenes();
    let Some(rig) = previewing(view(&project, RED), Some(RED)) else {
        return;
    };
    let client = rig.running.bus.open_scene_preview(640);
    // A client of the preview alone wakes the renderer.
    wait_for(&rig.running.bus, Duration::from_secs(5), |_| true).expect("frame");
    std::thread::sleep(Duration::from_millis(400));
    assert!(client.latest().is_none());
    assert_eq!(rig.running.renderer.stats().preview_frames(), 0);
    rig.chosen.send_replace(Some(scene_id(BLUE)));
    assert!(preview_until(&rig, &client, shows(CLEAR_BLUE), || {}));
    // Back to Program's scene, or to none, or to one the document does not have: the stream stops.
    for chosen in [Some(scene_id(RED)), None, Some(scene_id(99))] {
        rig.chosen.send_replace(Some(scene_id(BLUE)));
        assert!(preview_until(&rig, &client, shows(CLEAR_BLUE), || {}), "{chosen:?}");
        rig.chosen.send_replace(chosen.clone());
        assert!(
            preview_until(&rig, &client, |frame| frame.is_none(), || {}),
            "{chosen:?}"
        );
        std::thread::sleep(Duration::from_millis(250));
        assert!(client.latest().is_none(), "{chosen:?}: a late picture came out");
    }
}

#[test]
fn a_panic_in_the_preview_leaves_program_drawing() {
    let project = two_scenes();
    let Some(rig) = previewing(view(&project, RED), Some(BLUE)) else {
        return;
    };
    rig.fault.store(true, Ordering::Relaxed);
    let client = rig.running.bus.open_scene_preview(640);
    wait_for(&rig.running.bus, Duration::from_secs(5), |_| true).expect("frame");
    std::thread::sleep(Duration::from_millis(500));
    let stats = rig.running.renderer.stats();
    assert!(client.latest().is_none());
    let frames = stats.frames();
    std::thread::sleep(Duration::from_millis(500));
    assert!(stats.frames() > frames + 5, "Program stopped");
    assert_eq!(stats.device_resets(), 0);
    assert!(!stats.device_lost());
    let program = rig.running.bus.latest().expect("frame");
    assert_eq!(program.pixel(100, 50), CLEAR_RED);
    // It comes back after a while.
    rig.fault.store(false, Ordering::Relaxed);
    assert!(
        preview_until(&rig, &client, shows(CLEAR_BLUE), || {}),
        "no preview again"
    );
}

#[test]
fn a_screen_in_both_scenes_is_one_session() {
    let project = screen_project("display-1", 1, true);
    let Some(rig) = previewing(view(&project, RED), Some(BLUE)) else {
        return;
    };
    let key = display("display-1");
    let _program = rig.running.bus.subscribe();
    let client = rig.running.bus.open_scene_preview(640);
    assert!(preview_until(&rig, &client, shows(CLEAR_RED), || rig
        .opened
        .publish_red(&key)));
    assert_eq!(rig.opened.count(&key), 1);
    assert_eq!(rig.manager.sessions().len(), 1);
    assert_eq!(rig.running.renderer.stats().live_sources().len(), 1);
}

#[test]
fn a_screen_only_in_the_preview_opens_with_a_reader_and_closes_after_it() {
    let project = screen_project("display-1", 1, false);
    let Some(rig) = previewing(view(&project, BLUE), Some(RED)) else {
        return;
    };
    let key = display("display-1");
    let _program = rig.running.bus.subscribe();
    let client = rig.running.bus.open_scene_preview(640);
    assert!(
        preview_until(&rig, &client, shows(CLEAR_RED), || rig.opened.publish_red(&key)),
        "the preview does not show its screen"
    );
    assert!(
        rig.running.renderer.stats().live_sources().is_empty(),
        "a source of the preview counts as Program's"
    );
    let left = Instant::now();
    drop(client);
    // Held for a moment: a tab that was hidden opens the stream again.
    std::thread::sleep(Duration::from_millis(1000));
    rig.manager.sweep(Instant::now() + Duration::from_secs(11));
    assert!(has_session(&rig.manager, &key), "let go at once");
    assert!(sweep_until(&rig.manager, Duration::from_secs(5), |manager| {
        !has_session(manager, &key)
    }));
    assert!(left.elapsed() >= Duration::from_secs(2));
    assert_eq!(rig.opened.count(&key), 1);
}

/// The reader of the preview was the only consumer: the renderer sleeps, and still holds the
/// sources for the same moment.
#[test]
fn a_sleeping_renderer_lets_the_sources_of_the_preview_go_after_the_hold() {
    let project = screen_project("display-1", 1, false);
    let Some(rig) = previewing(view(&project, BLUE), Some(RED)) else {
        return;
    };
    let key = display("display-1");
    let client = rig.running.bus.open_scene_preview(640);
    assert!(preview_until(&rig, &client, shows(CLEAR_RED), || rig
        .opened
        .publish_red(&key)));
    let left = Instant::now();
    drop(client);
    std::thread::sleep(Duration::from_millis(1000));
    rig.manager.sweep(Instant::now() + Duration::from_secs(11));
    assert!(has_session(&rig.manager, &key), "let go at once");
    assert!(sweep_until(&rig.manager, Duration::from_secs(5), |manager| {
        !has_session(manager, &key)
    }));
    assert!(left.elapsed() >= Duration::from_secs(2));
    assert!(rig.running.bus.latest().is_none(), "it did not sleep");
}

#[test]
fn a_previewed_screen_goes_on_program_without_opening_again() {
    let project = screen_project("display-1", 1, false);
    let Some(rig) = previewing(view(&project, BLUE), Some(RED)) else {
        return;
    };
    let key = display("display-1");
    let _program = rig.running.bus.subscribe();
    let client = rig.running.bus.open_scene_preview(640);
    assert!(preview_until(&rig, &client, shows(CLEAR_RED), || rig
        .opened
        .publish_red(&key)));
    rig.running.view.send_replace(view(&project, RED));
    assert!(
        wait_for(&rig.running.bus, Duration::from_secs(5), |frame| frame.pixel(100, 50)
            == CLEAR_RED)
        .is_some()
    );
    rig.manager.sweep(Instant::now() + Duration::from_secs(11));
    assert_eq!(rig.opened.count(&key), 1);
    assert_eq!(rig.running.renderer.stats().live_sources().len(), 1);
    // The preview of what is on air now is nothing.
    assert!(preview_until(&rig, &client, |frame| frame.is_none(), || {}));
}

const FILM_SOURCE: &str = "00000000-0000-4000-8000-000000000011";

/// A document whose second scene (`BLUE`) shows a film on black and whose first (`RED`) does not.
/// A channel of the mixer lists the film.
fn film_project() -> Arc<LoadedProject> {
    let film = json!({
        "id": "00000000-0000-4000-8000-000000000012",
        "name": "Film",
        "parentGroupId": null,
        "transform": transform(0.0, 0.0, 200.0, 100.0),
        "crop": { "left": 0, "right": 0, "top": 0, "bottom": 0 },
        "appearance": { "opacity": 1 },
        "effects": [],
        "visibility": true,
        "locked": false,
        "type": "video",
        "sourceId": FILM_SOURCE,
        "settings": {
            "fitMode": "fill", "cornerRadius": 0, "maskSourceId": null, "loop": true, "autoplay": true,
            "restartOnSceneActivate": false, "playbackRate": 1, "muted": false, "volume": 1,
            "startTime": 0, "endTime": null
        }
    });
    let background = json!({ "kind": "color", "color": "#000000" });
    let mut document = document_with(vec![
        scene(RED, background.clone(), vec![], &[]),
        scene(BLUE, background, vec![film], &[]),
    ]);
    let source = document["project"]["sources"]
        .as_array()
        .expect("sources")
        .iter()
        .find(|source| source["id"] == FILM_SOURCE)
        .expect("film source")
        .clone();
    let asset = document["project"]["assets"]
        .as_array_mut()
        .expect("assets")
        .iter_mut()
        .find(|asset| asset["id"] == source["assetId"])
        .expect("film asset");
    asset["location"] = json!({ "kind": "storageKey", "key": "video" });
    asset["metadata"]["sha256"] = json!("a".repeat(64));
    let mut project = parse(document);
    project.audio_mixer.channels[0]
        .source_ids
        .push(bridge_contract::SourceId::from(FILM_SOURCE));
    Arc::new(LoadedProject {
        revision: 1,
        project,
        issues: Vec::new(),
    })
}

/// The keys of the film sessions that are open.
fn film_sessions(manager: &SourceManager) -> Vec<(bool, bool)> {
    let mut keys: Vec<(bool, bool)> = manager
        .sessions()
        .into_iter()
        .filter_map(|(key, _)| match key {
            SessionKey::Video(video) => Some((video.preview, video.sound)),
            _ => None,
        })
        .collect();
    keys.sort_unstable();
    keys
}

#[test]
fn a_film_of_the_preview_has_its_own_silent_session() {
    let project = film_project();
    let Some(rig) = previewing(view(&project, RED), Some(BLUE)) else {
        return;
    };
    let _program = rig.running.bus.subscribe();
    let client = rig.running.bus.open_scene_preview(640);
    let open = |wanted: &[(bool, bool)]| {
        sweep_until(&rig.manager, Duration::from_secs(5), |manager| {
            film_sessions(manager) == wanted
        })
    };
    assert!(open(&[(true, false)]), "{:?}", film_sessions(&rig.manager));

    // The scene goes on Program: a session of Program's own, with sound.
    rig.running.view.send_replace(view(&project, BLUE));
    assert!(
        sweep_until(&rig.manager, Duration::from_secs(5), |manager| {
            film_sessions(manager).contains(&(false, true))
        }),
        "{:?}",
        film_sessions(&rig.manager)
    );
    // The preview of what is on air holds nothing, so its decoder closes.
    std::thread::sleep(Duration::from_millis(200));
    rig.manager.sweep(Instant::now() + Duration::from_secs(11));
    assert_eq!(film_sessions(&rig.manager), [(false, true)]);

    // And the preview of another scene closes its decoder with its reader.
    rig.running.view.send_replace(view(&project, RED));
    assert!(sweep_until(&rig.manager, Duration::from_secs(5), |manager| {
        film_sessions(manager).contains(&(true, false))
    }));
    drop(client);
    std::thread::sleep(Duration::from_millis(2500));
    rig.manager.sweep(Instant::now() + Duration::from_secs(11));
    assert!(
        sweep_until(&rig.manager, Duration::from_secs(5), |manager| {
            !film_sessions(manager).contains(&(true, false))
        }),
        "{:?}",
        film_sessions(&rig.manager)
    );
}
