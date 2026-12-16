//! The Program loop: its clock, its consumers, and scene changes.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use bridge_contract::SceneId;
use bridge_platform::{MediaClock, TickHint};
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
