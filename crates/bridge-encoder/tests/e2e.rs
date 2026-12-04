//! Real `ffmpeg` publishing to a real RTMP server, checked with `ffprobe`.
//!
//! Ignored by default. `just e2e-rtmp` starts `MediaMTX` and runs it. The address comes from
//! `MOONBASE_E2E_RTMP` (default `rtmp://127.0.0.1:1935/live`, key `e2e`).

use std::time::Duration;

use bridge_encoder::{FfmpegConfig, FfmpegOutput, Telemetry, candidates, locate, probe_encoders};
use bridge_session::{Output, OutputCommand, OutputEvent, Reporter, StreamSettings};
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
    output.command(OutputCommand::Start(StreamSettings {
        width: 1280,
        height: 720,
        frame_rate: 29.97,
        url: url.clone(),
        stream_key: "e2e".to_owned(),
        encoder: "auto".to_owned(),
        video_bitrate_kbps: 2500,
        keyframe_interval_sec: 1.0,
        audio_bitrate_kbps: 128,
        sample_rate: 48_000,
        channels: 2,
    }));
    let first = timeout(Duration::from_secs(15), reports.recv())
        .await
        .expect("report in time");
    assert_eq!(first, Some(OutputEvent::Live));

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
    let streams = streams["streams"].as_array().expect("streams");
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
