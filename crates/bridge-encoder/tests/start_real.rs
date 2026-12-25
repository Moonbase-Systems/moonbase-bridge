//! A stream and a recording start with the real `ffmpeg`, when there is one. No graphics card and no
//! network: the stream is written into a file.
//!
//! `ffmpeg` 8 and 9 stop taking pictures until the first packet of sound is there. Before Bridge sent
//! sound ahead, a run stood still after one to three pictures and ended with "did not connect in time".

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bridge_audio::PcmBus;
use bridge_contract::EncoderInfo;
use bridge_encoder::{FfmpegConfig, FfmpegOutput, FfmpegRecorder, LIBX264, RecorderConfig, Telemetry, probe_encoders};
use bridge_render::FrameBus;
use bridge_session::{
    Output, OutputCommand, OutputEvent, Recorder, RecorderCommand, RecorderEvent, RecorderReporter, RecordingSettings,
    Reporter, StreamSettings,
};
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;

const SIZES: [(u32, u32); 2] = [(320, 180), (640, 360)];
const RATES: [f64; 4] = [24.0, 29.97, 30.0, 60.0];

/// The system's `ffmpeg` with `libx264`, or `None`.
#[expect(clippy::print_stderr, reason = "tells why the test did nothing")]
async fn real() -> Option<(PathBuf, Vec<EncoderInfo>)> {
    let Some(ffmpeg) = bridge_encoder::locate(None) else {
        eprintln!("skipping: no ffmpeg");
        return None;
    };
    let encoders = probe_encoders(&ffmpeg, &[LIBX264], Duration::from_secs(5)).await;
    if encoders.is_empty() {
        eprintln!("skipping: this ffmpeg has no libx264");
        return None;
    }
    Some((ffmpeg, encoders))
}

async fn next<T>(reports: &mut mpsc::UnboundedReceiver<T>) -> T {
    timeout(Duration::from_secs(20), reports.recv())
        .await
        .expect("a report in time")
        .expect("reporter alive")
}

#[tokio::test]
async fn a_stream_starts_at_every_rate() {
    let Some((ffmpeg, encoders)) = real().await else { return };
    let dir = tempfile::tempdir().expect("temp dir");
    for (width, height) in SIZES {
        for frame_rate in RATES {
            let config = FfmpegConfig::new(Some(ffmpeg.clone()), encoders.clone())
                .with_program(FrameBus::new())
                .with_audio(PcmBus::new());
            let (reporter, mut reports) = Reporter::channel();
            let mut output = FfmpegOutput::new(config, reporter, watch::channel(Telemetry::default()).0, None);
            output.command(OutputCommand::Start(StreamSettings {
                width,
                height,
                frame_rate,
                url: format!("file:{}", dir.path().display()),
                stream_key: format!("{width}-{frame_rate}.flv"),
                encoder: "auto".to_owned(),
                video_bitrate_kbps: 4500,
                keyframe_interval_sec: 1.0,
                audio_bitrate_kbps: 160,
                sample_rate: 48_000,
                channels: 2,
            }));
            let what = format!("{width}x{height} at {frame_rate} fps");
            assert_eq!(next(&mut reports).await, OutputEvent::Live, "{what}");
            output.command(OutputCommand::Stop);
            assert_eq!(next(&mut reports).await, OutputEvent::Stopped, "{what}");
        }
    }
}

#[tokio::test]
async fn a_recording_starts_at_every_rate() {
    let Some((ffmpeg, encoders)) = real().await else { return };
    for (width, height) in SIZES {
        for frame_rate in RATES {
            let dir = tempfile::tempdir().expect("temp dir");
            let config = RecorderConfig::new(
                ffmpeg.clone(),
                encoders.clone(),
                FrameBus::new(),
                PcmBus::new(),
                dir.path().join("recordings"),
                Arc::new(|| "20260101-120000".to_owned()),
            );
            let (reporter, mut reports) = RecorderReporter::channel();
            let recorder = FfmpegRecorder::new(config, reporter, watch::channel(Telemetry::default()).0, None);
            recorder.command(RecorderCommand::Start(RecordingSettings {
                project_name: "Start".to_owned(),
                width,
                height,
                frame_rate,
                encoder: "auto".to_owned(),
            }));
            let what = format!("{width}x{height} at {frame_rate} fps");
            assert!(
                matches!(next(&mut reports).await, RecorderEvent::Opening { .. }),
                "{what}"
            );
            assert_eq!(next(&mut reports).await, RecorderEvent::Started, "{what}");
            recorder.command(RecorderCommand::Stop);
            assert_eq!(next(&mut reports).await, RecorderEvent::Stopped, "{what}");
        }
    }
}
