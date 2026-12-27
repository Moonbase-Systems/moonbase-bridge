//! A lost GPU device in the middle of a stream: `ffmpeg` keeps getting frames at the stream rate,
//! the last picture meanwhile, and the new renderer's frames after it (D12).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bridge_contract::{ProjectBlob, SceneId};
use bridge_encoder::{FfmpegConfig, FfmpegOutput, LIBX264, Telemetry, info, spec};
use bridge_render::{
    Compositor, DeviceLossTrigger, FrameBus, ProgramHooks, ProgramRenderer, RendererSetup, Size, SoftwareAdapter,
    SourceEvent,
};
use bridge_session::{LoadedProject, Output, OutputCommand, OutputEvent, ProgramView, Reporter, StreamSettings};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;

const WIDTH: u32 = 320;
const HEIGHT: u32 = 180;
const SCENE: &str = "00000000-0000-4000-8000-000000000002";

/// A red scene, with these elements over it, in a 320×180 project.
fn view(elements: &[Value], sources: impl FnOnce(&mut Value)) -> ProgramView {
    let mut document: Value = serde_json::from_str(include_str!(
        "../../bridge-project/tests/fixtures/studio/elements-all.json"
    ))
    .expect("json");
    let project = &mut document["project"];
    project["settings"]["outputProfile"]["width"] = json!(WIDTH);
    project["settings"]["outputProfile"]["height"] = json!(HEIGHT);
    project["settings"]["outputProfile"]["frameRate"] = json!(30);
    project["scenes"] = json!([{
        "id": SCENE,
        "name": "Scene",
        "settings": { "defaultTransitionId": null },
        "groups": [],
        "background": { "kind": "color", "color": "#ff0000" },
        "elements": elements,
    }]);
    sources(project);
    let Value::Object(map) = document else { unreachable!() };
    let project = bridge_project::parse(&ProjectBlob(map)).expect("project").project;
    ProgramView {
        project: Some(Arc::new(LoadedProject {
            revision: 1,
            project,
            issues: Vec::new(),
        })),
        scene_id: Some(SceneId::from(SCENE)),
    }
}

struct Stream {
    output: FfmpegOutput,
    reports: mpsc::UnboundedReceiver<OutputEvent>,
    telemetry: watch::Receiver<Telemetry>,
    report: PathBuf,
}

impl Stream {
    /// Starts `fake-ffmpeg` in its `report` scenario, fed from `bus`.
    async fn start(bus: FrameBus) -> Self {
        let fake = PathBuf::from(env!("CARGO_BIN_EXE_fake-ffmpeg"));
        let mut config = FfmpegConfig::new(Some(fake), vec![info(spec(LIBX264).expect("x264"))]).with_program(bus);
        config.connect_timeout = Duration::from_secs(5);
        config.stop_grace = Duration::from_secs(2);
        let (reporter, reports) = Reporter::channel();
        let (telemetry_tx, telemetry) = watch::channel(Telemetry::default());
        let output = FfmpegOutput::new(config, reporter, telemetry_tx, None);
        let name = format!(
            "recovery-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        );
        let report = std::env::temp_dir().join(format!("fake-ffmpeg-{name}.report"));
        let mut stream = Self {
            output,
            reports,
            telemetry,
            report,
        };
        stream.output.command(OutputCommand::Start(StreamSettings {
            width: WIDTH,
            height: HEIGHT,
            frame_rate: 30.0,
            url: "rtmp://fake/report".to_owned(),
            stream_key: name,
            encoder: "auto".to_owned(),
            video_bitrate_kbps: 4500,
            keyframe_interval_sec: 2.0,
            audio_bitrate_kbps: 160,
            sample_rate: 48_000,
            channels: 2,
        }));
        assert_eq!(stream.report().await, OutputEvent::Live);
        stream
    }

    async fn report(&mut self) -> OutputEvent {
        timeout(Duration::from_secs(10), self.reports.recv())
            .await
            .expect("a report in time")
            .expect("reporter alive")
    }

    /// Stops the stream and returns `(frames, max_gap_ms, black_after_picture)`.
    async fn stop(mut self) -> (u64, u64, u64) {
        self.output.command(OutputCommand::Stop);
        assert_eq!(self.report().await, OutputEvent::Stopped);
        let text = std::fs::read_to_string(&self.report).expect("report");
        let _ = std::fs::remove_file(&self.report);
        let value = |key: &str| -> u64 {
            text.lines()
                .find_map(|line| line.strip_prefix(&format!("{key}=")))
                .and_then(|value| value.parse().ok())
                .expect("value")
        };
        (value("frames"), value("max_gap_ms"), value("black_after_picture"))
    }
}

async fn wait_until(limit: Duration, check: impl Fn() -> bool) -> bool {
    let until = Instant::now() + limit;
    while Instant::now() < until {
        if check() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

/// Streams for about three seconds, loses the device with `lose` after one, and checks the stream.
async fn stream_through_a_loss(
    setup: RendererSetup,
    compositor: Compositor,
    program: ProgramView,
    lose: impl FnOnce(DeviceLossTrigger),
) -> (ProgramRenderer, mpsc::UnboundedReceiver<SourceEvent>) {
    let trigger = compositor.loss_trigger();
    let (_view, receiver) = watch::channel(program);
    let bus = FrameBus::new();
    let (events, incoming) = mpsc::unbounded_channel();
    let renderer = ProgramRenderer::spawn_with(
        compositor,
        receiver,
        bus.clone(),
        ProgramHooks {
            events: Some(events),
            rebuild: Some(Box::new(setup)),
            delays: None,
            ..ProgramHooks::default()
        },
    )
    .expect("thread");
    let started = Instant::now();
    let stream = Stream::start(bus).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    lose(trigger);
    assert!(
        wait_until(Duration::from_secs(15), || renderer.stats().device_resets() == 1).await,
        "not rebuilt"
    );
    let drawn = renderer.stats().frames();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(renderer.stats().frames() > drawn + 15, "the new device draws");
    let skipped = stream.telemetry.borrow().skipped_frames;
    let streamed = started.elapsed();
    let (frames, max_gap_ms, black) = stream.stop().await;
    assert_eq!(skipped, Some(0), "the writer fell behind");
    let expected = streamed.as_secs_f64() * 30.0;
    #[allow(clippy::cast_precision_loss, reason = "a few hundred frames")]
    let frames = frames as f64;
    assert!(frames >= expected * 0.85, "{frames} frames in {streamed:?}");
    assert!(max_gap_ms < 250, "a gap of {max_gap_ms} ms in the stream");
    assert_eq!(black, 0, "black frames after the first picture");
    (renderer, incoming)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_stream_has_no_gap_when_the_device_is_lost() {
    let mut setup = RendererSetup::new(None, false);
    let size = Size::new(f64::from(WIDTH), f64::from(HEIGHT));
    let compositor = match setup.open(size, SoftwareAdapter::Allow) {
        Ok(compositor) => compositor,
        Err(error) if std::env::var_os("BRIDGE_REQUIRE_GPU").is_none() => {
            #[allow(clippy::print_stderr, reason = "tells why the test did nothing")]
            {
                eprintln!("skipping: {error}");
            }
            return;
        }
        Err(error) => panic!("BRIDGE_REQUIRE_GPU is set: {error}"),
    };
    let program = view(&[], |_| {});
    stream_through_a_loss(setup, compositor, program, |trigger| trigger.destroy()).await;
}

/// The main display, captured, and a setup that keeps its frames on the GPU.
#[cfg(windows)]
fn screen_setup() -> (RendererSetup, ProgramView, Arc<bridge_platform::SourceManager>) {
    use bridge_contract::DeviceKind;
    use bridge_platform::{GpuShareSlot, SourceManager, system_backend, system_sessions_with};

    const SOURCE: &str = "00000000-0000-4000-8000-000000000007";
    let display = system_backend()
        .list()
        .expect("devices")
        .into_iter()
        .find(|device| device.kind == DeviceKind::Display)
        .expect("a display");
    let slot = GpuShareSlot::resetting();
    let manager = Arc::new(SourceManager::spawn(system_sessions_with(slot.clone())).expect("manager"));
    let mut setup = RendererSetup::new(None, true);
    setup.sources = Some(Arc::clone(&manager));
    setup.share = Some(slot);
    let screen = json!({
        "id": "00000000-0000-4000-8000-000000000010",
        "name": "Screen",
        "parentGroupId": null,
        "transform": {
            "x": 0, "y": 0, "width": WIDTH, "height": HEIGHT,
            "scaleX": 1, "scaleY": 1, "rotation": 0, "anchorX": 0.5, "anchorY": 0.5,
            "flipX": false, "flipY": false, "keepAspectRatio": false
        },
        "crop": { "left": 0, "right": 0, "top": 0, "bottom": 0 },
        "appearance": { "opacity": 1 },
        "effects": [],
        "visibility": true,
        "locked": false,
        "type": "screen",
        "sourceId": SOURCE,
        "settings": { "fitMode": "fill", "cornerRadius": 0, "maskSourceId": null, "showCursor": true }
    });
    let program = view(&[screen], |project| {
        let source = project["sources"]
            .as_array_mut()
            .and_then(|sources| sources.iter_mut().find(|source| source["id"] == SOURCE))
            .expect("screen source");
        source["displayId"] = json!(display.id);
        source["settings"] = json!({ "captureTarget": "display" });
    });
    (setup, program, manager)
}

#[cfg(windows)]
fn screen_path(renderer: &ProgramRenderer) -> Option<bridge_platform::CapturePath> {
    renderer
        .stats()
        .live_sources()
        .first()
        .map(|(_, source)| *source.path.borrow())
}

/// The same on Direct3D 12 with `ID3D12Device5::RemoveDevice`, as a driver reset does, with the
/// main display on Program: the screen comes back on the GPU path, and repeated resets do not
/// leak handles. Run with `just recovery-win`.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "removes the real GPU device"]
#[allow(clippy::print_stderr, reason = "the run is read by hand")]
async fn a_removed_d3d12_device_keeps_the_stream_and_the_screen() {
    use bridge_contract::source_error_code;
    use bridge_platform::CapturePath;

    let (mut setup, program, _manager) = screen_setup();
    let size = Size::new(f64::from(WIDTH), f64::from(HEIGHT));
    let compositor = setup.open(size, SoftwareAdapter::Allow).expect("compositor");
    eprintln!("adapter: {} ({})", compositor.info().adapter, compositor.info().backend);

    // The trigger holds the device. Direct3D 12 keeps one device per adapter, so it must go
    // before the rebuild can get a new one.
    let (renderer, mut events) = stream_through_a_loss(setup.clone(), compositor, program, |trigger| {
        assert!(trigger.remove(), "not on Direct3D 12");
    })
    .await;
    assert!(
        wait_until(Duration::from_secs(5), || screen_path(&renderer)
            == Some(CapturePath::Gpu))
        .await,
        "path {:?}",
        screen_path(&renderer)
    );
    let mut seen = Vec::new();
    while let Ok(event) = events.try_recv() {
        seen.push(event);
    }
    eprintln!("events: {seen:?}");
    assert!(
        matches!(&seen[..], [SourceEvent::Error(error), SourceEvent::Recovered(_)]
        if error.code == source_error_code::DEVICE_LOST)
    );
}

/// A [`RendererSetup`] that hands the test a trigger for every compositor it builds.
#[cfg(windows)]
struct Triggered {
    setup: RendererSetup,
    triggers: mpsc::UnboundedSender<DeviceLossTrigger>,
}

#[cfg(windows)]
impl bridge_render::Rebuild for Triggered {
    fn lost(&mut self) {
        self.setup.lost();
    }

    fn rebuild(&mut self, logical: Size, attempt: u32) -> Result<Compositor, bridge_render::RenderError> {
        let compositor = self.setup.rebuild(logical, attempt)?;
        let _ = self.triggers.send(compositor.loss_trigger());
        Ok(compositor)
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn handle_count() -> u32 {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
    let mut count = 0;
    // SAFETY: the pseudo handle of this process, and a valid out parameter.
    let _ = unsafe { GetProcessHandleCount(GetCurrentProcess(), &raw mut count) };
    count
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "removes the real GPU device"]
#[allow(clippy::print_stderr, reason = "the run is read by hand")]
async fn repeated_resets_do_not_leak_handles() {
    use bridge_platform::CapturePath;

    let (mut setup, program, _manager) = screen_setup();
    let size = Size::new(f64::from(WIDTH), f64::from(HEIGHT));
    let compositor = setup.open(size, SoftwareAdapter::Allow).expect("compositor");
    let (triggers, mut next) = mpsc::unbounded_channel();
    let mut trigger = compositor.loss_trigger();
    let (_view, receiver) = watch::channel(program);
    let bus = FrameBus::new();
    let renderer = ProgramRenderer::spawn_with(
        compositor,
        receiver,
        bus.clone(),
        ProgramHooks {
            events: None,
            rebuild: Some(Box::new(Triggered { setup, triggers })),
            delays: None,
            ..ProgramHooks::default()
        },
    )
    .expect("thread");
    let _subscription = bus.subscribe();
    tokio::time::sleep(Duration::from_secs(2)).await;

    let mut counts = Vec::new();
    for reset in 1..=8 {
        assert!(trigger.remove(), "not on Direct3D 12");
        drop(trigger);
        trigger = timeout(Duration::from_secs(30), next.recv())
            .await
            .expect("rebuilt in time")
            .expect("renderer alive");
        assert!(wait_until(Duration::from_secs(5), || renderer.stats().device_resets() == reset).await);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(screen_path(&renderer), Some(CapturePath::Gpu), "after reset {reset}");
        counts.push(handle_count());
    }
    eprintln!("handles after each reset: {counts:?}");
    // The first resets fill caches; after them the count stays level.
    assert!(counts[7] <= counts[2] + 25, "handles grow: {counts:?}");
}
