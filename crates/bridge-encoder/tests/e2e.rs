//! Real `ffmpeg` publishing to a real RTMP server, checked with `ffprobe`.
//!
//! Ignored by default. `just e2e-rtmp` starts `MediaMTX` and runs it. The address comes from
//! `MOONBASE_E2E_RTMP` (default `rtmp://127.0.0.1:1935/live`, key `e2e`). The Program Output
//! test prints a measurement; `MOONBASE_E2E_SECONDS` and `MOONBASE_E2E_ENCODER` tune it.

use std::sync::Arc;
use std::time::Duration;

use bridge_contract::ProjectBlob;
use bridge_encoder::{FfmpegConfig, FfmpegOutput, Telemetry, candidates, locate, probe_encoders};
use bridge_render::{Compositor, FrameBus, Gpu, ProgramRenderer, Size};
use bridge_session::{LoadedProject, Output, OutputCommand, OutputEvent, ProgramView, Reporter, StreamSettings};
use serde_json::Value;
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

    let streams = probe_streams(&url).await;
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
    StreamSettings {
        width,
        height,
        frame_rate,
        url: url.to_owned(),
        stream_key: "e2e".to_owned(),
        encoder: std::env::var("MOONBASE_E2E_ENCODER").unwrap_or_else(|_| "auto".to_owned()),
        video_bitrate_kbps: 2500,
        keyframe_interval_sec: 1.0,
        audio_bitrate_kbps: 128,
        sample_rate: 48_000,
        channels: 2,
    }
}

async fn probe_streams(url: &str) -> Vec<Value> {
    // The server lists the path once it has seen packets of both tracks, a moment after the
    // publish itself is up. Retry for a few seconds.
    let mut probe = None;
    for _ in 0..10 {
        let output = Command::new("ffprobe")
            .args(["-v", "error", "-rw_timeout", "5000000", "-show_streams", "-of", "json"])
            .arg(format!("{url}/e2e"))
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
        let streams = probe_streams(&url).await;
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
