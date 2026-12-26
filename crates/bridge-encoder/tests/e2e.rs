//! Real `ffmpeg` publishing to a real RTMP server, checked with `ffprobe`.
//!
//! Ignored by default. `just e2e-rtmp` starts `MediaMTX` and runs it. The address comes from
//! `MOONBASE_E2E_RTMP` (default `rtmp://127.0.0.1:1935/live`, key `e2e`). The Program Output
//! test prints a measurement; `MOONBASE_E2E_SECONDS` and `MOONBASE_E2E_ENCODER` tune it.

use std::sync::Arc;
use std::time::Duration;

use bridge_audio::{Mixer, MixerConfig, PcmBus};
use bridge_contract::{ProjectBlob, SceneId};
use bridge_encoder::{
    FfmpegConfig, FfmpegOutput, FfmpegRecorder, RecorderConfig, Telemetry, candidates, locate, probe_encoders,
};
use bridge_platform::{
    AudioManager, FakeAudioSessions, FakeScript, FakeSignal, MediaClock, test_tone_key, test_tone_script,
};
use bridge_render::{Compositor, Frame, FrameBus, Gpu, ProgramRenderer, Size};
use bridge_session::{
    LoadedProject, Output, OutputCommand, OutputEvent, ProgramView, Recorder, RecorderCommand, RecorderEvent,
    RecorderReporter, RecordingSettings, Reporter, StreamSettings,
};
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::sync::watch;
use tokio::time::timeout;

#[tokio::test]
#[ignore = "needs ffmpeg, ffprobe and an RTMP server; run with `just e2e-rtmp`"]
async fn publishes_the_test_pattern() {
    let ffmpeg = locate(None).expect("ffmpeg on PATH");
    let encoders = probe_encoders(&ffmpeg, candidates(), Duration::from_secs(5)).await;
    assert!(!encoders.is_empty(), "no working encoder");
    let url = std::env::var("MOONBASE_E2E_RTMP").unwrap_or_else(|_| "rtmp://127.0.0.1:1935/live".to_owned());

    let (reporter, mut reports) = Reporter::channel();
    let (telemetry_tx, telemetry) = watch::channel(Telemetry::default());
    let mut output = FfmpegOutput::new(FfmpegConfig::new(Some(ffmpeg), encoders), reporter, telemetry_tx, None);
    output.command(OutputCommand::Start(settings(&url, 1280, 720, 29.97)));
    let first = timeout(Duration::from_secs(15), reports.recv())
        .await
        .expect("report in time");
    assert_eq!(first, Some(OutputEvent::Live));

    let streams = probe_streams(&url, "e2e").await;
    let video = streams.iter().find(|s| s["codec_type"] == "video").expect("video");
    assert_eq!(video["codec_name"], "h264");
    assert_eq!(video["width"], 1280);
    assert_eq!(video["height"], 720);
    let audio = streams.iter().find(|s| s["codec_type"] == "audio").expect("audio");
    assert_eq!(audio["codec_name"], "aac");

    let progress = telemetry.borrow().progress.clone().expect("progress");
    assert!(progress.fps.is_some_and(|fps| fps > 20.0), "{progress:?}");

    output.command(OutputCommand::Stop);
    let stopped = timeout(Duration::from_secs(10), reports.recv())
        .await
        .expect("stop in time");
    assert_eq!(stopped, Some(OutputEvent::Stopped));
}

fn settings(url: &str, width: u32, height: u32, frame_rate: f64) -> StreamSettings {
    settings_key(url, width, height, frame_rate, "e2e")
}

fn settings_key(url: &str, width: u32, height: u32, frame_rate: f64, stream_key: &str) -> StreamSettings {
    StreamSettings {
        width,
        height,
        frame_rate,
        url: url.to_owned(),
        stream_key: stream_key.to_owned(),
        encoder: std::env::var("MOONBASE_E2E_ENCODER").unwrap_or_else(|_| "auto".to_owned()),
        video_bitrate_kbps: 2500,
        keyframe_interval_sec: 1.0,
        audio_bitrate_kbps: 128,
        sample_rate: 48_000,
        channels: 2,
    }
}

async fn probe_streams(url: &str, key: &str) -> Vec<Value> {
    // The server lists the path once it has seen packets of both tracks, a moment after the
    // publish itself is up. Retry for a few seconds.
    let mut probe = None;
    for _ in 0..10 {
        let output = Command::new("ffprobe")
            .args(["-v", "error", "-rw_timeout", "5000000", "-show_streams", "-of", "json"])
            .arg(format!("{url}/{key}"))
            .output();
        let output = timeout(Duration::from_secs(20), output)
            .await
            .expect("ffprobe in time")
            .expect("ffprobe");
        if output.status.success() {
            probe = Some(output);
            break;
        }
        tokio::time::sleep(Duration::from_millis(700)).await;
    }
    let probe = probe.expect("ffprobe read the stream");
    let streams: Value = serde_json::from_slice(&probe.stdout).expect("json");
    streams["streams"].as_array().expect("streams").clone()
}

#[tokio::test]
#[ignore = "needs a GPU, ffmpeg, ffprobe and an RTMP server; run with `just e2e-rtmp`"]
async fn publishes_program_output_at_1080p30() {
    let ffmpeg = locate(None).expect("ffmpeg on PATH");
    let encoders = probe_encoders(&ffmpeg, candidates(), Duration::from_secs(5)).await;
    assert!(!encoders.is_empty(), "no working encoder");
    let url = std::env::var("MOONBASE_E2E_RTMP").unwrap_or_else(|_| "rtmp://127.0.0.1:1935/live".to_owned());
    let seconds: u64 = std::env::var("MOONBASE_E2E_SECONDS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(5);

    let document: Value = serde_json::from_str(include_str!(
        "../../bridge-project/tests/fixtures/studio/elements-all.json"
    ))
    .expect("fixture");
    let Value::Object(map) = document else { unreachable!() };
    let project = bridge_project::parse(&ProjectBlob(map)).expect("project").project;
    let scene_id = project.scenes[0].id.clone();
    let loaded = Arc::new(LoadedProject {
        revision: 1,
        project,
        issues: Vec::new(),
    });
    let (_view, program) = watch::channel(ProgramView {
        project: Some(loaded),
        scene_id: Some(scene_id),
    });
    let gpu = Gpu::new().expect("GPU adapter");
    let adapter = format!("{} ({})", gpu.info().adapter, gpu.info().backend);
    let bus = FrameBus::new();
    let renderer = ProgramRenderer::spawn(Compositor::new(gpu, Size::new(1920.0, 1080.0)), program, bus.clone())
        .expect("render thread");

    let (reporter, mut reports) = Reporter::channel();
    let (telemetry_tx, telemetry) = watch::channel(Telemetry::default());
    let config = FfmpegConfig::new(Some(ffmpeg), encoders).with_program(bus);
    let mut output = FfmpegOutput::new(config, reporter, telemetry_tx, None);
    output.command(OutputCommand::Start(settings(&url, 1920, 1080, 30.0)));
    let first = timeout(Duration::from_secs(15), reports.recv())
        .await
        .expect("report in time");
    assert_eq!(first, Some(OutputEvent::Live));

    // `MOONBASE_E2E_PROBE=0` skips `ffprobe`, for a Windows run with only `ffmpeg.exe`.
    if std::env::var("MOONBASE_E2E_PROBE").as_deref() != Ok("0") {
        let streams = probe_streams(&url, "e2e").await;
        let video = streams.iter().find(|s| s["codec_type"] == "video").expect("video");
        assert_eq!(video["width"], 1920);
        assert_eq!(video["height"], 1080);
    }

    let frames_before = renderer.stats().frames();
    tokio::time::sleep(Duration::from_secs(seconds)).await;
    #[expect(clippy::cast_precision_loss, reason = "small counts")]
    let render_fps = (renderer.stats().frames() - frames_before) as f64 / seconds as f64;
    let sample = telemetry.borrow().clone();
    let progress = sample.progress.clone().expect("progress");
    // The measurement is the point of this test.
    eprintln!(
        "Program Output 1080p30 on {adapter} with {}: speed {:?}, fps {:?}, render {render_fps:.1} fps, \
         render late {}, writer skipped {:?}, ffmpeg dropped {:?}",
        sample.encoder.as_deref().unwrap_or("?"),
        progress.speed,
        progress.fps,
        renderer.stats().late_frames(),
        sample.skipped_frames,
        progress.dropped_frames,
    );

    output.command(OutputCommand::Stop);
    let stopped = timeout(Duration::from_secs(10), reports.recv())
        .await
        .expect("stop in time");
    assert_eq!(stopped, Some(OutputEvent::Stopped));
}

/// `backgrounds.json`, color scene: the stream matches `outputProfile`, and the center pixel is that color.
#[tokio::test]
#[ignore = "needs a GPU, ffmpeg, ffprobe and an RTMP server; run with `just e2e-rtmp`"]
async fn publishes_the_color_background() {
    const KEY: &str = "e2e-color";
    const WIDTH: u32 = 1920;
    const HEIGHT: u32 = 1080;
    /// `#1e293b`, the color scene in `backgrounds.json`.
    const COLOR: [u8; 3] = [0x1e, 0x29, 0x3b];
    /// Room for the yuv420p round trip.
    const TOLERANCE: u8 = 16;

    let ffmpeg = locate(None).expect("ffmpeg on PATH");
    let encoders = probe_encoders(&ffmpeg, candidates(), Duration::from_secs(5)).await;
    assert!(!encoders.is_empty(), "no working encoder");
    let url = std::env::var("MOONBASE_E2E_RTMP").unwrap_or_else(|_| "rtmp://127.0.0.1:1935/live".to_owned());

    let document: Value = serde_json::from_str(include_str!(
        "../../bridge-project/tests/fixtures/studio/backgrounds.json"
    ))
    .expect("fixture");
    let Value::Object(map) = document else { unreachable!() };
    let project = bridge_project::parse(&ProjectBlob(map)).expect("project").project;
    let loaded = Arc::new(LoadedProject {
        revision: 1,
        project,
        issues: Vec::new(),
    });
    let (_view, program) = watch::channel(ProgramView {
        project: Some(loaded),
        scene_id: Some("00000000-0000-4000-8000-000000000003".into()),
    });
    let gpu = Gpu::new().expect("GPU adapter");
    let bus = FrameBus::new();
    let renderer = ProgramRenderer::spawn(Compositor::new(gpu, Size::new(1920.0, 1080.0)), program, bus.clone())
        .expect("render thread");

    let (reporter, mut reports) = Reporter::channel();
    let (telemetry_tx, _telemetry) = watch::channel(Telemetry::default());
    let config = FfmpegConfig::new(Some(ffmpeg.clone()), encoders).with_program(bus);
    let mut output = FfmpegOutput::new(config, reporter, telemetry_tx, None);
    output.command(OutputCommand::Start(settings_key(&url, WIDTH, HEIGHT, 30.0, KEY)));
    let first = timeout(Duration::from_secs(15), reports.recv())
        .await
        .expect("report in time");
    assert_eq!(first, Some(OutputEvent::Live));

    if std::env::var("MOONBASE_E2E_PROBE").as_deref() != Ok("0") {
        let streams = probe_streams(&url, KEY).await;
        let video = streams
            .iter()
            .find(|stream| stream["codec_type"] == "video")
            .expect("video");
        assert_eq!(video["width"], WIDTH);
        assert_eq!(video["height"], HEIGHT);
        let rate = video["r_frame_rate"].as_str().unwrap_or("");
        assert!(rate == "30/1" || rate.starts_with("30/"), "frame rate {rate}");
    }

    let pixel = grab_center(&ffmpeg, &url, KEY, WIDTH, HEIGHT).await;
    for (channel, (got, want)) in pixel.into_iter().zip(COLOR).enumerate() {
        assert!(
            got.abs_diff(want) <= TOLERANCE,
            "center channel {channel} is {got}, want {want} ± {TOLERANCE} ({pixel:?})"
        );
    }
    assert!(renderer.stats().frames() > 0, "the renderer drew nothing");

    output.command(OutputCommand::Stop);
    let stopped = timeout(Duration::from_secs(10), reports.recv())
        .await
        .expect("stop in time");
    assert_eq!(stopped, Some(OutputEvent::Stopped));
}

/// One decoded frame from the live stream. Retries past the black frame written before the first draw.
async fn grab_center(ffmpeg: &std::path::Path, url: &str, key: &str, width: u32, height: u32) -> [u8; 3] {
    grab_center_with(ffmpeg, url, key, width, height, &[]).await
}

/// [`grab_center`] with extra decoder arguments (a `-vf`, for one).
async fn grab_center_with(
    ffmpeg: &std::path::Path,
    url: &str,
    key: &str,
    width: u32,
    height: u32,
    extra: &[&str],
) -> [u8; 3] {
    let pixels = (width as usize) * (height as usize);
    let mut last = String::new();
    for _ in 0..8 {
        let output = Command::new(ffmpeg)
            .args(["-v", "error", "-rw_timeout", "5000000", "-i", &format!("{url}/{key}")])
            .args(["-frames:v", "1"])
            .args(extra)
            .args(["-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"])
            .output();
        let output = timeout(Duration::from_secs(20), output)
            .await
            .expect("ffmpeg in time")
            .expect("ffmpeg");
        if output.status.success() && output.stdout.len() == pixels * 3 {
            let x = (width / 2) as usize;
            let y = (height / 2) as usize;
            let index = (y * width as usize + x) * 3;
            let pixel = [output.stdout[index], output.stdout[index + 1], output.stdout[index + 2]];
            if pixel != [0, 0, 0] {
                return pixel;
            }
        }
        last = String::from_utf8_lossy(&output.stderr).into_owned();
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    panic!("no program frame from RTMP: {last}");
}

/// What `ffmpeg` prints for the video stream of the live stream, e.g. `yuv420p(tv, bt709, progressive)`.
async fn video_line(ffmpeg: &std::path::Path, url: &str, key: &str) -> String {
    let mut last = String::new();
    for _ in 0..8 {
        let output = Command::new(ffmpeg)
            .args(["-hide_banner", "-rw_timeout", "5000000", "-i", &format!("{url}/{key}")])
            .args(["-frames:v", "1", "-f", "null", "-"])
            .output();
        let output = timeout(Duration::from_secs(20), output)
            .await
            .expect("ffmpeg in time")
            .expect("ffmpeg");
        last = String::from_utf8_lossy(&output.stderr).into_owned();
        if let Some(line) = last.lines().find(|line| line.contains("Video:")) {
            return line.trim().to_owned();
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    panic!("no video stream from RTMP: {last}");
}

/// Moonbase green goes through the encoder and the RTMP server and arrives as the same color for a
/// viewer who reads HD video as BT.709. Needs no GPU: the frames are drawn here.
#[tokio::test]
#[ignore = "needs ffmpeg and an RTMP server; run with `just e2e-rtmp`"]
async fn publishes_colors_in_bt709() {
    const KEY: &str = "e2e-bt709";
    const WIDTH: u32 = 1280;
    const HEIGHT: u32 = 720;
    const GREEN: [u8; 3] = [33, 255, 136];
    const TOLERANCE: u8 = 4;

    let ffmpeg = locate(None).expect("ffmpeg on PATH");
    let encoders = probe_encoders(&ffmpeg, candidates(), Duration::from_secs(5)).await;
    assert!(!encoders.is_empty(), "no working encoder");
    let url = std::env::var("MOONBASE_E2E_RTMP").unwrap_or_else(|_| "rtmp://127.0.0.1:1935/live".to_owned());

    let bus = FrameBus::new();
    let drawing = {
        let bus = bus.clone();
        tokio::spawn(async move {
            let mut data = Vec::with_capacity((WIDTH * HEIGHT * 4) as usize);
            for _ in 0..WIDTH * HEIGHT {
                data.extend([GREEN[0], GREEN[1], GREEN[2], 255]);
            }
            for seq in 0..=u64::MAX {
                bus.publish(Some(Arc::new(Frame {
                    seq,
                    width: WIDTH,
                    height: HEIGHT,
                    drawn_ns: 0,
                    data: data.clone(),
                })));
                tokio::time::sleep(Duration::from_millis(33)).await;
            }
        })
    };

    let (reporter, mut reports) = Reporter::channel();
    let (telemetry_tx, _telemetry) = watch::channel(Telemetry::default());
    let config = FfmpegConfig::new(Some(ffmpeg.clone()), encoders).with_program(bus);
    let mut output = FfmpegOutput::new(config, reporter, telemetry_tx, None);
    output.command(OutputCommand::Start(settings_key(&url, WIDTH, HEIGHT, 30.0, KEY)));
    let first = timeout(Duration::from_secs(15), reports.recv())
        .await
        .expect("report in time");
    assert_eq!(first, Some(OutputEvent::Live));

    // The input matrix is named, so the check does not depend on how `ffmpeg` reads the tag.
    let pixel = grab_center_with(
        &ffmpeg,
        &url,
        KEY,
        WIDTH,
        HEIGHT,
        &["-vf", "scale=in_color_matrix=bt709:in_range=tv"],
    )
    .await;
    let line = video_line(&ffmpeg, &url, KEY).await;
    eprintln!("BT.709 decode of {GREEN:?}: {pixel:?}; {line}");
    output.command(OutputCommand::Stop);
    let stopped = timeout(Duration::from_secs(10), reports.recv())
        .await
        .expect("stop in time");
    assert_eq!(stopped, Some(OutputEvent::Stopped));
    drawing.abort();

    for (channel, (got, want)) in pixel.into_iter().zip(GREEN).enumerate() {
        assert!(
            got.abs_diff(want) <= TOLERANCE,
            "channel {channel} is {got}, want {want} ± {TOLERANCE} ({pixel:?})"
        );
    }
    assert!(line.contains("tv, bt709"), "the stream is not tagged BT.709: {line}");
}

const BLACK_SCENE: &str = "00000000-0000-4000-8000-000000000002";
const WHITE_SCENE: &str = "00000000-0000-4000-8000-000000000003";

/// The document behind [`flash_project`]: 320x180 at `fps` with a black and a white scene and
/// nothing in them. The white scene is entered with `fade_ms` of linear fade, if given.
fn flash_document(fps: f64, fade_ms: Option<f64>) -> Value {
    const FADE: &str = "00000000-0000-4000-8000-000000000020";
    let mut document: Value = serde_json::from_str(include_str!(
        "../../bridge-project/tests/fixtures/studio/elements-all.json"
    ))
    .expect("fixture");
    let project = &mut document["project"];
    project["settings"]["outputProfile"]["width"] = json!(320);
    project["settings"]["outputProfile"]["height"] = json!(180);
    project["settings"]["outputProfile"]["frameRate"] = json!(fps);
    let scene = |id: &str, color: &str, transition: Option<&str>| {
        json!({
            "id": id,
            "name": color,
            "settings": { "defaultTransitionId": transition },
            "groups": [],
            "background": { "kind": "color", "color": color },
            "elements": [],
        })
    };
    let entering = fade_ms.map(|_| FADE);
    project["scenes"] = json!([
        scene(BLACK_SCENE, "#000000", None),
        scene(WHITE_SCENE, "#ffffff", entering)
    ]);
    project["transitions"] = match fade_ms {
        Some(ms) => {
            json!([{ "id": FADE, "durationMs": ms, "easing": "linear", "type": "fade", "settings": { "curve": "linear" } }])
        }
        None => json!([]),
    };
    document
}

fn load(document: Value) -> Arc<LoadedProject> {
    let Value::Object(map) = document else { unreachable!() };
    let project = bridge_project::parse(&ProjectBlob(map)).expect("project").project;
    Arc::new(LoadedProject {
        revision: 1,
        project,
        issues: Vec::new(),
    })
}

/// A 320x180 document at `fps` with a black and a white scene and nothing in them.
fn flash_project(fps: f64) -> Arc<LoadedProject> {
    load(flash_document(fps, None))
}

/// `(pts_time, value)` pairs of a `metadata=mode=print` or `ametadata=mode=print` file.
fn read_prints(path: &std::path::Path) -> Vec<(f64, f64)> {
    let text = std::fs::read_to_string(path).expect("print file");
    let mut at = 0.0;
    let mut values = Vec::new();
    for line in text.lines() {
        if let Some(time) = line.split("pts_time:").nth(1) {
            at = time.trim().parse().expect("pts_time");
        } else if let Some((_, value)) = line.split_once('=') {
            values.push((at, value.trim().parse().expect("value")));
        }
    }
    values
}

/// Times at which `values` rise above `high` after having been at or below `low`.
fn rising_edges(values: &[(f64, f64)], low: f64, high: f64) -> Vec<f64> {
    let mut armed = false;
    let mut edges = Vec::new();
    for &(at, value) in values {
        if value <= low {
            armed = true;
        } else if value > high && armed {
            armed = false;
            edges.push(at);
        }
    }
    edges
}

/// Runs `ffmpeg` with `args` in `dir`, so the filters' file names stay relative.
async fn ffmpeg_in(ffmpeg: &std::path::Path, dir: &std::path::Path, args: &[&str]) {
    let output = timeout(
        Duration::from_secs(60),
        Command::new(ffmpeg).current_dir(dir).args(args).output(),
    )
    .await
    .expect("ffmpeg in time")
    .expect("ffmpeg");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
}

/// A mixer that plays only a 1 kHz tone from a fake session, silent in the `mutes`. The device
/// keeps sending packets there, as a microphone does; a gap would make the tone late (the mixer
/// primes its ring again).
fn tone_mixer(view: watch::Receiver<ProgramView>, mutes: &[(u64, u64)]) -> (Mixer, PcmBus) {
    tone_mixer_with(view, mutes, None)
}

/// [`tone_mixer`] that also feeds the recorder's bus.
fn tone_mixer_with(
    view: watch::Receiver<ProgramView>,
    mutes: &[(u64, u64)],
    record: Option<PcmBus>,
) -> (Mixer, PcmBus) {
    let fake = FakeAudioSessions::real_time();
    let key = test_tone_key();
    fake.script(
        key.clone(),
        FakeScript {
            signal: FakeSignal::Sine {
                hz: 1000.0,
                amplitude: 0.5,
            },
            ..test_tone_script()
        },
    );
    let sessions = AudioManager::spawn(Box::new(fake.clone())).expect("sessions");
    let pcm = PcmBus::new();
    let mixer = Mixer::spawn(MixerConfig {
        view,
        live: tokio::sync::watch::channel(bridge_session::LiveMix::default()).1,
        sessions: Arc::new(sessions),
        pcm: pcm.clone(),
        record,
        events: None,
        test_tone: Some(key.clone()),
        monitor: None,
        loopback: bridge_platform::LoopbackState::default(),
        voices: None,
        pages: bridge_platform::PageSound::default(),
        attended: None,
    })
    .expect("mixer");
    for &(from, to) in mutes {
        fake.mute(&key, from, to);
    }
    (mixer, pcm)
}

/// The times of the flashes in the picture and of the tone bursts in the sound of `av.mkv`.
async fn flash_edges(ffmpeg: &std::path::Path, dir: &std::path::Path) -> (Vec<f64>, Vec<f64>) {
    let video = "signalstats,metadata=mode=print:key=lavfi.signalstats.YAVG:file=video.txt";
    let audio = "asetnsamples=n=48:p=0,astats=metadata=1:reset=1,\
                 ametadata=mode=print:key=lavfi.astats.Overall.Peak_level:file=audio.txt";
    ffmpeg_in(
        ffmpeg,
        dir,
        &["-v", "error", "-i", "av.mkv", "-an", "-vf", video, "-f", "null", "-"],
    )
    .await;
    ffmpeg_in(
        ffmpeg,
        dir,
        &["-v", "error", "-i", "av.mkv", "-vn", "-af", audio, "-f", "null", "-"],
    )
    .await;
    (
        rising_edges(&read_prints(&dir.join("video.txt")), 126.0, 126.0),
        rising_edges(&read_prints(&dir.join("audio.txt")), -40.0, -20.0),
    )
}

/// The picture and the sound of one stream stay together (D12 and step K). A white flash and a
/// tone burst are made at the same media-clock moment, 14 times, 2.005 s apart so that the flashes
/// meet every phase of the frame grid. The test records the stream, finds both edges, and checks
/// how far the sound is from the picture: positive means the sound is late.
#[expect(
    clippy::print_stderr,
    clippy::cast_precision_loss,
    reason = "the measurement is the point of this test; small counts"
)]
async fn picture_and_sound_together(fps: f64, key: &str) {
    const SECOND: u64 = 1_000_000_000;
    const FLASH: u64 = SECOND / 2;
    const FLASHES: u64 = 14;
    const SPACING: u64 = 2_005_000_000;

    let ffmpeg = locate(None).expect("ffmpeg on PATH");
    let encoders = probe_encoders(&ffmpeg, candidates(), Duration::from_secs(5)).await;
    assert!(!encoders.is_empty(), "no working encoder");
    let url = std::env::var("MOONBASE_E2E_RTMP").unwrap_or_else(|_| "rtmp://127.0.0.1:1935/live".to_owned());

    let project = flash_project(fps);
    let view = |scene: &str| ProgramView {
        project: Some(Arc::clone(&project)),
        scene_id: Some(SceneId::from(scene)),
    };
    let (view_tx, view_rx) = watch::channel(view(BLACK_SCENE));

    // The tone sounds in two windows only: the mutes cover everything else. They are set before
    // the stream starts, so the times are fixed up front.
    let first_flash = MediaClock::now_ns() + 9 * SECOND;
    let times: Vec<u64> = (0..FLASHES).map(|i| first_flash + i * SPACING).collect();
    let mut mutes = vec![(0, first_flash)];
    mutes.extend(times.windows(2).map(|pair| (pair[0] + FLASH, pair[1])));
    mutes.push((times[times.len() - 1] + FLASH, u64::MAX));
    let (mixer, pcm) = tone_mixer(view_tx.subscribe(), &mutes);

    let gpu = Gpu::new().expect("GPU adapter");
    let bus = FrameBus::new();
    let renderer = ProgramRenderer::spawn(Compositor::new(gpu, Size::new(320.0, 180.0)), view_rx, bus.clone())
        .expect("render thread");
    let (reporter, mut reports) = Reporter::channel();
    let (telemetry_tx, _telemetry) = watch::channel(Telemetry::default());
    let config = FfmpegConfig::new(Some(ffmpeg.clone()), encoders)
        .with_program(bus)
        .with_audio(pcm);
    let mut output = FfmpegOutput::new(config, reporter, telemetry_tx, None);
    let mut stream = settings_key(&url, 320, 180, fps, key);
    stream.keyframe_interval_sec = 1.0;
    output.command(OutputCommand::Start(stream));
    let first = timeout(Duration::from_secs(15), reports.recv())
        .await
        .expect("report in time");
    assert_eq!(first, Some(OutputEvent::Live));

    if std::env::var("MOONBASE_E2E_PROBE").as_deref() != Ok("0") {
        let streams = probe_streams(&url, key).await;
        let audio = streams.iter().find(|s| s["codec_type"] == "audio").expect("audio");
        assert_eq!(audio["codec_name"], "aac");
        assert_eq!(audio["sample_rate"], "48000");
        assert_eq!(audio["channels"], 2);
    }

    let dir = tempfile::tempdir().expect("temp dir");
    let seconds = (times[times.len() - 1] + 3 * SECOND).saturating_sub(MediaClock::now_ns()) / SECOND + 1;
    let record = Command::new(&ffmpeg)
        .current_dir(dir.path())
        .args(["-v", "error", "-rw_timeout", "5000000", "-i"])
        .arg(format!("{url}/{key}"))
        .args(["-t", &seconds.to_string(), "-c", "copy", "-f", "matroska", "av.mkv"])
        .output();
    let recording = tokio::spawn(record);
    for (at, scene) in times.iter().flat_map(|&t| [(t, WHITE_SCENE), (t + FLASH, BLACK_SCENE)]) {
        tokio::time::sleep(Duration::from_nanos(at.saturating_sub(MediaClock::now_ns()))).await;
        view_tx.send_replace(view(scene));
    }
    let recorded = timeout(Duration::from_secs(seconds + 20), recording)
        .await
        .expect("the recording ends")
        .expect("task")
        .expect("ffmpeg");
    assert!(
        recorded.status.success(),
        "{}",
        String::from_utf8_lossy(&recorded.stderr)
    );

    let (video_edges, audio_edges) = flash_edges(&ffmpeg, dir.path()).await;
    assert!(video_edges.len() >= 12, "picture flashes at {video_edges:?}");
    assert_eq!(audio_edges.len(), video_edges.len(), "tone bursts at {audio_edges:?}");
    let offsets: Vec<f64> = audio_edges.iter().zip(&video_edges).map(|(a, v)| a - v).collect();
    let mean = offsets.iter().sum::<f64>() / offsets.len() as f64;
    let min = offsets.iter().copied().fold(f64::INFINITY, f64::min);
    let max = offsets.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    eprintln!(
        "{fps} fps: audio minus picture over {} flashes: mean {mean:+.4} s, min {min:+.4} s, max {max:+.4} s ({offsets:.4?})",
        offsets.len()
    );
    assert!(mean.abs() <= 0.008, "mean {mean} s: {offsets:?}");
    assert!(offsets.iter().all(|offset| offset.abs() <= 0.033), "{offsets:?}");

    output.command(OutputCommand::Stop);
    let stopped = timeout(Duration::from_secs(10), reports.recv())
        .await
        .expect("stop in time");
    assert_eq!(stopped, Some(OutputEvent::Stopped));
    drop((renderer, mixer));
}

#[tokio::test]
#[ignore = "needs a GPU, ffmpeg and an RTMP server; run with `just e2e-rtmp`"]
async fn publishes_program_audio_with_the_picture() {
    picture_and_sound_together(30.0, "e2e-av").await;
}

#[tokio::test]
#[ignore = "needs a GPU, ffmpeg and an RTMP server; run with `just e2e-rtmp`"]
async fn publishes_program_audio_with_the_picture_at_60_fps() {
    picture_and_sound_together(60.0, "e2e-av-60").await;
}

/// What the luma of the recording says about one fade from black to white.
#[derive(Debug, PartialEq)]
struct Ramp {
    /// Frames strictly between black and white.
    mixed: usize,
    /// The luma never fell by more than 2 levels from one frame to the next.
    rising: bool,
    /// Frames in the recording, and what its length says it should hold.
    frames: usize,
    expected_frames: f64,
}

/// Reads the `(pts_time, luma)` of a recording that starts black and ends white.
fn ramp(values: &[(f64, f64)], fps: f64) -> Ramp {
    let low = values.first().expect("frames").1;
    let high = values.last().expect("frames").1;
    Ramp {
        mixed: values
            .iter()
            .filter(|(_, luma)| *luma > low + 3.0 && *luma < high - 3.0)
            .count(),
        rising: values.windows(2).all(|pair| pair[1].1 >= pair[0].1 - 2.0),
        frames: values.len(),
        expected_frames: (values[values.len() - 1].0 - values[0].0) * fps + 1.0,
    }
}

#[test]
#[expect(clippy::cast_precision_loss, reason = "small counts")]
fn a_ramp_is_read_from_the_luma() {
    // What `signalstats` prints for 30 fps video fading from black to white in 500 ms.
    let fade = [31, 45, 60, 74, 89, 104, 118, 133, 147, 162, 177, 191, 206, 220];
    let values: Vec<(f64, f64)> = std::iter::repeat_n(16, 7)
        .chain(fade)
        .chain(std::iter::repeat_n(235, 5))
        .enumerate()
        .map(|(index, luma)| (index as f64 / 30.0, f64::from(luma)))
        .collect();
    let read = ramp(&values, 30.0);
    assert_eq!(read.mixed, 14);
    assert!(read.rising);
    assert_eq!(read.frames, 26);
    assert!((read.expected_frames - 26.0).abs() < 1e-9);
    // A frame that jumps back, and a dropped frame, show.
    let mut broken = values.clone();
    broken.swap(12, 14);
    assert!(!ramp(&broken, 30.0).rising);
    broken.remove(20);
    let read = ramp(&broken, 30.0);
    assert!((read.expected_frames - read.frames as f64 - 1.0).abs() < 1e-9);
}

/// Black to white with a 500 ms fade, through the encoder and the RTMP server. The recording
/// is copied, so what it holds is what the encoder made: 12 to 16 mixed frames, none brighter
/// than the next, and every frame of the length there.
#[tokio::test]
#[ignore = "needs a GPU, ffmpeg and an RTMP server; run with `just e2e-rtmp`"]
#[expect(clippy::cast_precision_loss, reason = "small counts")]
async fn publishes_a_fade_from_black_to_white() {
    const FPS: f64 = 30.0;
    const KEY: &str = "e2e-fade";
    let ffmpeg = locate(None).expect("ffmpeg on PATH");
    let encoders = probe_encoders(&ffmpeg, candidates(), Duration::from_secs(5)).await;
    assert!(!encoders.is_empty(), "no working encoder");
    let url = std::env::var("MOONBASE_E2E_RTMP").unwrap_or_else(|_| "rtmp://127.0.0.1:1935/live".to_owned());

    let project = load(flash_document(FPS, Some(500.0)));
    let view = |scene: &str| ProgramView {
        project: Some(Arc::clone(&project)),
        scene_id: Some(SceneId::from(scene)),
    };
    let (view_tx, view_rx) = watch::channel(view(BLACK_SCENE));
    let gpu = Gpu::new().expect("GPU adapter");
    let bus = FrameBus::new();
    let renderer = ProgramRenderer::spawn(Compositor::new(gpu, Size::new(320.0, 180.0)), view_rx, bus.clone())
        .expect("render thread");
    let (reporter, mut reports) = Reporter::channel();
    let (telemetry_tx, _telemetry) = watch::channel(Telemetry::default());
    let config = FfmpegConfig::new(Some(ffmpeg.clone()), encoders).with_program(bus);
    let mut output = FfmpegOutput::new(config, reporter, telemetry_tx, None);
    let mut stream = settings_key(&url, 320, 180, FPS, KEY);
    stream.keyframe_interval_sec = 1.0;
    output.command(OutputCommand::Start(stream));
    let first = timeout(Duration::from_secs(15), reports.recv())
        .await
        .expect("report in time");
    assert_eq!(first, Some(OutputEvent::Live));
    // The server lists the stream a moment after `Live`, and refuses a reader before that.
    probe_streams(&url, KEY).await;

    let dir = tempfile::tempdir().expect("temp dir");
    let record = Command::new(&ffmpeg)
        .current_dir(dir.path())
        .args(["-v", "error", "-rw_timeout", "5000000", "-i"])
        .arg(format!("{url}/{KEY}"))
        .args(["-t", "8", "-an", "-c", "copy", "-f", "matroska", "av.mkv"])
        .output();
    let recording = tokio::spawn(record);
    // The recording takes a moment to connect and wait for a key frame.
    tokio::time::sleep(Duration::from_secs(4)).await;
    let renderer_frames = renderer.stats().frames();
    view_tx.send_replace(view(WHITE_SCENE));
    let recorded = timeout(Duration::from_secs(30), recording)
        .await
        .expect("the recording ends")
        .expect("task")
        .expect("ffmpeg");
    assert!(
        recorded.status.success(),
        "{}",
        String::from_utf8_lossy(&recorded.stderr)
    );
    assert!(renderer.stats().frames() > renderer_frames, "the renderer stopped");
    assert_eq!(renderer.stats().transitions(), 1, "the fade did not start");

    let luma = "signalstats,metadata=mode=print:key=lavfi.signalstats.YAVG:file=video.txt";
    ffmpeg_in(
        &ffmpeg,
        dir.path(),
        &["-v", "error", "-i", "av.mkv", "-vf", luma, "-f", "null", "-"],
    )
    .await;
    let values = read_prints(&dir.path().join("video.txt"));
    let read = ramp(&values, FPS);
    eprintln!("fade: {read:?}");
    assert!((12..=16).contains(&read.mixed), "mixed frames: {read:?}");
    assert!(read.rising, "the luma fell: {values:?}");
    assert!(
        (read.frames as f64 - read.expected_frames).abs() <= 1.0,
        "frames lost or doubled: {read:?}"
    );

    output.command(OutputCommand::Stop);
    let stopped = timeout(Duration::from_secs(10), reports.recv())
        .await
        .expect("stop in time");
    assert_eq!(stopped, Some(OutputEvent::Stopped));
}

// Recording to a file with the real `ffmpeg`. These need no RTMP server, except the one that
// streams as well.

fn recording_settings(width: u32, height: u32, frame_rate: f64) -> RecordingSettings {
    RecordingSettings {
        project_name: "e2e".to_owned(),
        width,
        height,
        frame_rate,
        encoder: std::env::var("MOONBASE_E2E_ENCODER").unwrap_or_else(|_| "auto".to_owned()),
    }
}

struct Recording {
    recorder: FfmpegRecorder,
    reports: tokio::sync::mpsc::UnboundedReceiver<RecorderEvent>,
    // Read by the test that kills `ffmpeg`, which runs on Unix only.
    #[cfg_attr(not(unix), expect(dead_code, reason = "only the Unix kill test reads it"))]
    telemetry: watch::Receiver<Telemetry>,
    _dir: tempfile::TempDir,
}

impl Recording {
    async fn new(frames: FrameBus, audio: PcmBus) -> Self {
        let ffmpeg = locate(None).expect("ffmpeg on PATH");
        let encoders = probe_encoders(&ffmpeg, candidates(), Duration::from_secs(5)).await;
        assert!(!encoders.is_empty(), "no working encoder");
        let dir = tempfile::tempdir().expect("temp dir");
        let config = RecorderConfig::new(
            ffmpeg,
            encoders,
            frames,
            audio,
            dir.path().join("recordings"),
            Arc::new(|| "20260101-120000".to_owned()),
        );
        let (reporter, reports) = RecorderReporter::channel();
        let (telemetry_tx, telemetry) = watch::channel(Telemetry::default());
        Self {
            recorder: FfmpegRecorder::new(config, reporter, telemetry_tx, None),
            reports,
            telemetry,
            _dir: dir,
        }
    }

    async fn next(&mut self) -> RecorderEvent {
        timeout(Duration::from_secs(20), self.reports.recv())
            .await
            .expect("a report in time")
            .expect("reporter alive")
    }

    /// Starts and waits for `Started`. Returns the file.
    async fn start(&mut self, settings: RecordingSettings) -> std::path::PathBuf {
        self.recorder.command(RecorderCommand::Start(settings));
        let RecorderEvent::Opening { folder, file } = self.next().await else {
            panic!("expected Opening");
        };
        assert_eq!(self.next().await, RecorderEvent::Started);
        std::path::Path::new(&folder).join(file)
    }

    async fn stop(&mut self) {
        self.recorder.command(RecorderCommand::Stop);
        assert_eq!(self.next().await, RecorderEvent::Stopped);
    }
}

/// Draws a solid `color` on `bus` at about 30 fps until the task is aborted.
fn draw_solid(bus: FrameBus, width: u32, height: u32, color: [u8; 3]) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut data = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..width * height {
            data.extend([color[0], color[1], color[2], 255]);
        }
        for seq in 0..=u64::MAX {
            bus.publish(Some(Arc::new(Frame {
                seq,
                width,
                height,
                drawn_ns: 0,
                data: data.clone(),
            })));
            tokio::time::sleep(Duration::from_millis(33)).await;
        }
    })
}

async fn ffprobe_file(file: &std::path::Path) -> Vec<Value> {
    let output = Command::new("ffprobe")
        .args(["-v", "error", "-show_streams", "-of", "json"])
        .arg(file)
        .output();
    let output = timeout(Duration::from_secs(20), output)
        .await
        .expect("ffprobe in time")
        .expect("ffprobe");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let streams: Value = serde_json::from_slice(&output.stdout).expect("json");
    streams["streams"].as_array().expect("streams").clone()
}

/// The pixel in the middle of the first picture of `file`, read as BT.709 limited range.
async fn file_center(ffmpeg: &std::path::Path, file: &std::path::Path, width: u32, height: u32) -> [u8; 3] {
    let output = Command::new(ffmpeg)
        .args(["-v", "error", "-i"])
        .arg(file)
        .args(["-frames:v", "1", "-vf", "scale=in_color_matrix=bt709:in_range=tv"])
        .args(["-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"])
        .output();
    let output = timeout(Duration::from_secs(20), output)
        .await
        .expect("ffmpeg in time")
        .expect("ffmpeg");
    assert_eq!(output.stdout.len(), (width * height * 3) as usize);
    let index = ((height / 2 * width + width / 2) * 3) as usize;
    [output.stdout[index], output.stdout[index + 1], output.stdout[index + 2]]
}

/// What the file is: H.264 and AAC in the size and at the rate of the profile, with the colours
/// of a BT.709 picture, and a Matroska file that ends properly.
#[tokio::test]
#[ignore = "needs ffmpeg and ffprobe; run with `just e2e-rtmp`"]
async fn records_a_valid_file_with_bt709_colors() {
    const WIDTH: u32 = 1280;
    const HEIGHT: u32 = 720;
    const GREEN: [u8; 3] = [33, 255, 136];
    let ffmpeg = locate(None).expect("ffmpeg on PATH");
    let bus = FrameBus::new();
    let drawing = draw_solid(bus.clone(), WIDTH, HEIGHT, GREEN);
    let mut recording = Recording::new(bus, PcmBus::new()).await;
    let file = recording.start(recording_settings(WIDTH, HEIGHT, 30.0)).await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    recording.stop().await;
    drawing.abort();

    let streams = ffprobe_file(&file).await;
    let video = streams.iter().find(|s| s["codec_type"] == "video").expect("video");
    assert_eq!(video["codec_name"], "h264");
    assert_eq!(video["width"], WIDTH);
    assert_eq!(video["height"], HEIGHT);
    assert_eq!(video["r_frame_rate"], "30/1");
    assert_eq!(video["color_space"], "bt709");
    assert_eq!(video["pix_fmt"], "yuv420p");
    let audio = streams.iter().find(|s| s["codec_type"] == "audio").expect("audio");
    assert_eq!(audio["codec_name"], "aac");
    assert_eq!(audio["sample_rate"], "48000");
    assert_eq!(audio["channels"], 2);

    let pixel = file_center(&ffmpeg, &file, WIDTH, HEIGHT).await;
    eprintln!("BT.709 decode of {GREEN:?} from the file: {pixel:?}");
    for (channel, (got, want)) in pixel.into_iter().zip(GREEN).enumerate() {
        assert!(
            got.abs_diff(want) <= 4,
            "channel {channel} is {got}, want {want} ± 4 ({pixel:?})"
        );
    }
}

/// The `time=` of the last progress line of a decode, in seconds.
#[cfg(unix)]
fn decoded_seconds(stderr: &str) -> f64 {
    let time = stderr
        .rsplit("time=")
        .next()
        .expect("a time")
        .split_whitespace()
        .next()
        .expect("a value");
    let mut parts = time.split(':').map(|part| part.parse::<f64>().expect("number"));
    let (hours, minutes, seconds) = (
        parts.next().unwrap_or(0.0),
        parts.next().unwrap_or(0.0),
        parts.next().unwrap_or(0.0),
    );
    hours * 3600.0 + minutes * 60.0 + seconds
}

/// `ffmpeg` is killed without a chance to write its trailer: Bridge's end can look like this. The
/// file has no index but plays, and loses only the last second or two.
#[cfg(unix)]
#[tokio::test]
#[ignore = "needs ffmpeg; run with `just e2e-rtmp`"]
async fn a_killed_ffmpeg_leaves_a_file_that_plays() {
    let ffmpeg = locate(None).expect("ffmpeg on PATH");
    let bus = FrameBus::new();
    let drawing = draw_solid(bus.clone(), 640, 360, [200, 40, 40]);
    let mut recording = Recording::new(bus, PcmBus::new()).await;
    let file = recording.start(recording_settings(640, 360, 30.0)).await;
    tokio::time::sleep(Duration::from_secs(10)).await;
    let pid = recording.telemetry.borrow().pid.expect("ffmpeg pid");
    Command::new("kill")
        .args(["-9", &pid.to_string()])
        .status()
        .await
        .expect("kill");
    let RecorderEvent::Failed(error) = recording.next().await else {
        panic!("a killed ffmpeg is a failure");
    };
    assert_eq!(error.code, bridge_contract::ErrorCode::RecordingFailed);
    drawing.abort();

    let output = Command::new(&ffmpeg)
        .args(["-v", "error", "-stats", "-i"])
        .arg(&file)
        .args(["-f", "null", "-"])
        .output()
        .await
        .expect("decode");
    let seconds = decoded_seconds(&String::from_utf8_lossy(&output.stderr));
    eprintln!("killed after 10 s: {seconds:.2} s decode");
    assert!(seconds >= 7.0, "only {seconds} s are left");
}

/// The picture and the sound of a recording stay together, as they do on the stream (step K): the
/// flash and the tone burst are made at the same media-clock moment, and the file is measured
/// with the same filters.
#[tokio::test]
#[ignore = "needs a GPU, ffmpeg and ffprobe; run with `just e2e-rtmp`"]
#[expect(clippy::cast_precision_loss, reason = "small counts")]
async fn records_program_audio_with_the_picture() {
    const SECOND: u64 = 1_000_000_000;
    const FLASH: u64 = SECOND / 2;
    const FLASHES: u64 = 14;
    const SPACING: u64 = 2_005_000_000;
    const FPS: f64 = 30.0;

    let ffmpeg = locate(None).expect("ffmpeg on PATH");
    let project = flash_project(FPS);
    let view = |scene: &str| ProgramView {
        project: Some(Arc::clone(&project)),
        scene_id: Some(SceneId::from(scene)),
    };
    let (view_tx, view_rx) = watch::channel(view(BLACK_SCENE));
    let first_flash = MediaClock::now_ns() + 9 * SECOND;
    let times: Vec<u64> = (0..FLASHES).map(|i| first_flash + i * SPACING).collect();
    let mut mutes = vec![(0, first_flash)];
    mutes.extend(times.windows(2).map(|pair| (pair[0] + FLASH, pair[1])));
    mutes.push((times[times.len() - 1] + FLASH, u64::MAX));
    let record_pcm = PcmBus::new();
    let (mixer, _stream_pcm) = tone_mixer_with(view_tx.subscribe(), &mutes, Some(record_pcm.clone()));

    let gpu = Gpu::new().expect("GPU adapter");
    let bus = FrameBus::new();
    let renderer = ProgramRenderer::spawn(Compositor::new(gpu, Size::new(320.0, 180.0)), view_rx, bus.clone())
        .expect("render thread");
    let mut recording = Recording::new(bus, record_pcm).await;
    let file = recording.start(recording_settings(320, 180, FPS)).await;

    for (at, scene) in times.iter().flat_map(|&t| [(t, WHITE_SCENE), (t + FLASH, BLACK_SCENE)]) {
        tokio::time::sleep(Duration::from_nanos(at.saturating_sub(MediaClock::now_ns()))).await;
        view_tx.send_replace(view(scene));
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    recording.stop().await;

    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::copy(&file, dir.path().join("av.mkv")).expect("copy");
    let (video_edges, audio_edges) = flash_edges(&ffmpeg, dir.path()).await;
    assert!(video_edges.len() >= 12, "picture flashes at {video_edges:?}");
    assert_eq!(audio_edges.len(), video_edges.len(), "tone bursts at {audio_edges:?}");
    let offsets: Vec<f64> = audio_edges.iter().zip(&video_edges).map(|(a, v)| a - v).collect();
    let mean = offsets.iter().sum::<f64>() / offsets.len() as f64;
    eprintln!("recording, {FPS} fps: audio minus picture: mean {mean:+.4} s ({offsets:.4?})");
    assert!(mean.abs() <= 0.008, "mean {mean} s: {offsets:?}");
    assert!(offsets.iter().all(|offset| offset.abs() <= 0.033), "{offsets:?}");
    drop((renderer, mixer));
}

/// Record and stream the same Program. Both have the right colours, the stream is not disturbed
/// by three start and stop cycles of the recorder, and its counters do not move.
#[tokio::test]
#[ignore = "needs ffmpeg, ffprobe and an RTMP server; run with `just e2e-rtmp`"]
async fn records_while_streaming_without_disturbing_the_stream() {
    const KEY: &str = "e2e-record-stream";
    const WIDTH: u32 = 1280;
    const HEIGHT: u32 = 720;
    let ffmpeg = locate(None).expect("ffmpeg on PATH");
    let encoders = probe_encoders(&ffmpeg, candidates(), Duration::from_secs(5)).await;
    assert!(!encoders.is_empty(), "no working encoder");
    let url = std::env::var("MOONBASE_E2E_RTMP").unwrap_or_else(|_| "rtmp://127.0.0.1:1935/live".to_owned());

    let bus = FrameBus::new();
    let drawing = draw_solid(bus.clone(), WIDTH, HEIGHT, [33, 255, 136]);
    let (reporter, mut reports) = Reporter::channel();
    let (telemetry_tx, telemetry) = watch::channel(Telemetry::default());
    let config = FfmpegConfig::new(Some(ffmpeg.clone()), encoders).with_program(bus.clone());
    let mut output = FfmpegOutput::new(config, reporter, telemetry_tx, None);
    output.command(OutputCommand::Start(settings_key(&url, WIDTH, HEIGHT, 30.0, KEY)));
    let first = timeout(Duration::from_secs(15), reports.recv())
        .await
        .expect("report in time");
    assert_eq!(first, Some(OutputEvent::Live));

    let mut recording = Recording::new(bus, PcmBus::new()).await;
    for cycle in 0..3 {
        let file = recording.start(recording_settings(WIDTH, HEIGHT, 30.0)).await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        recording.stop().await;
        let pixel = file_center(&ffmpeg, &file, WIDTH, HEIGHT).await;
        assert!(
            pixel[1] > 240 && pixel[0] < 50,
            "cycle {cycle}: the file shows {pixel:?}"
        );
        let skipped = telemetry.borrow().skipped_frames;
        assert_eq!(skipped, Some(0), "cycle {cycle}: the stream skipped frames");
        assert!(
            reports.try_recv().is_err(),
            "cycle {cycle}: the stream noticed the recorder"
        );
    }
    let pixel = grab_center_with(
        &ffmpeg,
        &url,
        KEY,
        WIDTH,
        HEIGHT,
        &["-vf", "scale=in_color_matrix=bt709:in_range=tv"],
    )
    .await;
    assert!(pixel[1] > 240 && pixel[0] < 50, "the stream shows {pixel:?}");
    output.command(OutputCommand::Stop);
    let stopped = timeout(Duration::from_secs(10), reports.recv())
        .await
        .expect("stop in time");
    assert_eq!(stopped, Some(OutputEvent::Stopped));
    drawing.abort();
}
