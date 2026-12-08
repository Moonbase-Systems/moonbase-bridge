//! `FfmpegOutput` against `fake-ffmpeg`: no network, no real encoder.

use std::path::PathBuf;
use std::time::Duration;

use bridge_contract::ErrorCode;
use bridge_encoder::{
    FfmpegConfig, FfmpegOutput, Input, LIBX264, RENDER_UNAVAILABLE, Telemetry, info, probe_encoders, shutdown_pair,
    spec,
};
use bridge_render::FrameBus;
use bridge_session::{Output, OutputCommand, OutputEvent, Reporter, StreamSettings};
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;

fn fake() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fake-ffmpeg"))
}

fn settings(scenario: &str) -> StreamSettings {
    StreamSettings {
        width: 1280,
        height: 720,
        frame_rate: 30.0,
        url: format!("rtmp://fake/{scenario}"),
        stream_key: "secret-key".to_owned(),
        encoder: "auto".to_owned(),
        video_bitrate_kbps: 4500,
        keyframe_interval_sec: 2.0,
        audio_bitrate_kbps: 160,
        sample_rate: 48_000,
        channels: 2,
    }
}

struct Harness {
    output: FfmpegOutput,
    reports: mpsc::UnboundedReceiver<OutputEvent>,
    telemetry: watch::Receiver<Telemetry>,
}

fn harness_with(config: FfmpegConfig) -> Harness {
    let (reporter, reports) = Reporter::channel();
    let (telemetry_tx, telemetry) = watch::channel(Telemetry::default());
    let output = FfmpegOutput::new(config, reporter, telemetry_tx, None);
    Harness {
        output,
        reports,
        telemetry,
    }
}

fn config() -> FfmpegConfig {
    let mut config = FfmpegConfig::new(Some(fake()), vec![info(spec(LIBX264).expect("x264"))]);
    config.connect_timeout = Duration::from_millis(600);
    config.stop_grace = Duration::from_millis(400);
    config
}

fn harness() -> Harness {
    harness_with(config())
}

impl Harness {
    async fn report(&mut self) -> OutputEvent {
        timeout(Duration::from_secs(5), self.reports.recv())
            .await
            .expect("a report in time")
            .expect("reporter alive")
    }

    async fn no_report(&mut self, wait: Duration) {
        if let Ok(Some(event)) = timeout(wait, self.reports.recv()).await {
            panic!("unexpected report {event:?}");
        }
    }

    fn failure_reason(event: &OutputEvent) -> String {
        let OutputEvent::Failed(error) = event else {
            panic!("expected a failure, got {event:?}");
        };
        assert_eq!(error.code, ErrorCode::OutputFailed);
        let details = error.details.as_ref().expect("details");
        assert!(!serde_json::to_string(details).expect("json").contains("secret-key"));
        details["reason"].as_str().expect("reason").to_owned()
    }
}

#[tokio::test]
async fn goes_live_reports_progress_and_stops() {
    let mut h = harness();
    assert!(h.output.available());
    h.output.command(OutputCommand::Start(settings("live")));
    assert_eq!(h.report().await, OutputEvent::Live);

    timeout(
        Duration::from_secs(2),
        h.telemetry
            .wait_for(|t| t.progress.as_ref().is_some_and(|p| p.fps.is_some())),
    )
    .await
    .expect("progress")
    .expect("telemetry");
    let telemetry = h.telemetry.borrow().clone();
    assert!(telemetry.pid.is_some());
    assert_eq!(telemetry.encoder.as_deref(), Some(LIBX264));

    h.output.command(OutputCommand::Stop);
    assert_eq!(h.report().await, OutputEvent::Stopped);
    assert_eq!(*h.telemetry.borrow(), Telemetry::default());
}

#[tokio::test]
async fn a_refused_connection_is_classified() {
    let mut h = harness();
    h.output.command(OutputCommand::Start(settings("refuse")));
    let event = h.report().await;
    assert_eq!(Harness::failure_reason(&event), "connection_refused");
    let OutputEvent::Failed(error) = event else {
        unreachable!()
    };
    let details = error.details.expect("details");
    assert_eq!(details["exitCode"], 1);
    assert_eq!(details["url"], "rtmp://fake/refuse/****");
}

#[tokio::test]
async fn rejected_credentials_are_classified() {
    let mut h = harness();
    h.output.command(OutputCommand::Start(settings("auth")));
    assert_eq!(Harness::failure_reason(&h.report().await), "auth_failed");
}

#[tokio::test]
async fn no_data_in_time_is_a_connect_timeout() {
    let mut h = harness();
    h.output.command(OutputCommand::Start(settings("slow")));
    assert_eq!(Harness::failure_reason(&h.report().await), "connect_timeout");
}

#[tokio::test]
async fn losing_a_live_publication_fails_and_resume_reconnects() {
    let mut h = harness();
    h.output.command(OutputCommand::Start(settings("drop")));
    assert_eq!(h.report().await, OutputEvent::Live);
    assert_eq!(Harness::failure_reason(&h.report().await), "exited");

    h.output.command(OutputCommand::Resume);
    assert_eq!(h.report().await, OutputEvent::Live);
    h.output.command(OutputCommand::Stop);
    // The resumed run may drop again before the stop lands; the stop still finishes.
    loop {
        match h.report().await {
            OutputEvent::Stopped => break,
            OutputEvent::Failed(_) => {}
            other => panic!("unexpected {other:?}"),
        }
    }
}

#[tokio::test]
async fn pause_ends_the_process_quietly_and_resume_starts_a_new_one() {
    let mut h = harness();
    h.output.command(OutputCommand::Start(settings("live")));
    assert_eq!(h.report().await, OutputEvent::Live);
    let first = h.telemetry.borrow().pid;

    h.output.command(OutputCommand::Pause);
    h.no_report(Duration::from_millis(400)).await;
    assert_eq!(h.telemetry.borrow().pid, None);

    h.output.command(OutputCommand::Resume);
    assert_eq!(h.report().await, OutputEvent::Live);
    let second = h.telemetry.borrow().pid;
    assert!(second.is_some());
    assert_ne!(first, second);

    h.output.command(OutputCommand::Stop);
    assert_eq!(h.report().await, OutputEvent::Stopped);
}

#[tokio::test]
async fn a_process_that_ignores_q_is_killed() {
    let mut h = harness();
    h.output.command(OutputCommand::Start(settings("hang")));
    assert_eq!(h.report().await, OutputEvent::Live);
    h.output.command(OutputCommand::Stop);
    assert_eq!(h.report().await, OutputEvent::Stopped);
}

#[tokio::test]
async fn stopping_after_a_failure_reports_stopped_at_once() {
    let mut h = harness();
    h.output.command(OutputCommand::Start(settings("refuse")));
    let _ = h.report().await;
    h.output.command(OutputCommand::Stop);
    assert_eq!(h.report().await, OutputEvent::Stopped);
}

#[tokio::test]
async fn a_report_from_a_stopped_run_never_arrives() {
    let mut h = harness();
    // `drop` fails 300 ms after start. Stopping first means its failure belongs to an old run.
    h.output.command(OutputCommand::Start(settings("drop")));
    assert_eq!(h.report().await, OutputEvent::Live);
    h.output.command(OutputCommand::Stop);
    assert_eq!(h.report().await, OutputEvent::Stopped);
    h.no_report(Duration::from_millis(500)).await;
}

#[tokio::test]
async fn without_ffmpeg_the_output_is_unavailable() {
    let h = harness_with(FfmpegConfig::new(None, Vec::new()));
    assert!(!h.output.available());
}

#[tokio::test]
async fn a_missing_executable_fails_the_start() {
    let mut config = config();
    config.ffmpeg = Some(PathBuf::from("/definitely/not/ffmpeg"));
    let mut h = harness_with(config);
    h.output.command(OutputCommand::Start(settings("live")));
    assert_eq!(Harness::failure_reason(&h.report().await), "ffmpeg_missing");
}

#[tokio::test]
async fn shutdown_stops_a_running_stream() {
    let (reporter, mut reports) = Reporter::channel();
    let (telemetry_tx, telemetry) = watch::channel(Telemetry::default());
    let (trigger, signal) = shutdown_pair();
    let mut output = FfmpegOutput::new(config(), reporter, telemetry_tx, Some(signal));
    output.command(OutputCommand::Start(settings("live")));
    let live = timeout(Duration::from_secs(5), reports.recv()).await.expect("in time");
    assert_eq!(live, Some(OutputEvent::Live));

    timeout(Duration::from_secs(3), trigger.shutdown(Duration::from_secs(2)))
        .await
        .expect("shutdown in time");
    assert_eq!(telemetry.borrow().pid, None);
}

#[tokio::test]
async fn the_probe_keeps_only_encoders_that_encode() {
    let working = probe_encoders(&fake(), &["h264_nvenc", "h264_qsv", LIBX264], Duration::from_secs(5)).await;
    let ids: Vec<&str> = working.iter().map(|encoder| encoder.id.as_str()).collect();
    assert_eq!(ids, [LIBX264]);
    assert_eq!(
        bridge_encoder::version(&fake(), Duration::from_secs(5))
            .await
            .as_deref(),
        Some("ffmpeg version fake-7.1 Copyright (c) the MoonBase tests")
    );
}

/// Small raw frames keep the pipe cheap in debug builds.
fn raw_settings(scenario: &str) -> StreamSettings {
    StreamSettings {
        width: 320,
        height: 181,
        ..settings(scenario)
    }
}

#[tokio::test]
async fn raw_frames_flow_at_the_stream_rate_and_stop_closes_stdin() {
    let bus = FrameBus::new();
    let mut h = harness_with(config().with_program(bus.clone()));
    assert!(h.output.available());
    h.output.command(OutputCommand::Start(raw_settings("live")));
    assert_eq!(h.report().await, OutputEvent::Live);
    assert_eq!(bus.consumers(), 1, "the writer wakes the renderer");

    let read = |h: &Harness| {
        h.telemetry
            .borrow()
            .progress
            .as_ref()
            .and_then(|p| p.frame)
            .unwrap_or(0)
    };
    let before = read(&h);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let frames = read(&h) - before;
    assert!((25..=35).contains(&frames), "{frames} frames in one second at 30 fps");
    assert_eq!(h.telemetry.borrow().skipped_frames, Some(0));

    // `fake-ffmpeg` ignores `q` in raw mode: only EOF on stdin ends it before the grace runs out.
    let stopping = std::time::Instant::now();
    h.output.command(OutputCommand::Stop);
    assert_eq!(h.report().await, OutputEvent::Stopped);
    assert!(
        stopping.elapsed() < Duration::from_millis(400),
        "ffmpeg had to be killed"
    );
    assert_eq!(bus.consumers(), 0, "the writer let the renderer sleep");
}

#[tokio::test]
async fn a_slow_reader_makes_the_writer_skip_ticks() {
    let bus = FrameBus::new();
    let mut h = harness_with(config().with_program(bus));
    h.output.command(OutputCommand::Start(raw_settings("slowread")));
    assert_eq!(h.report().await, OutputEvent::Live);
    timeout(
        Duration::from_secs(3),
        h.telemetry
            .wait_for(|t| t.skipped_frames.is_some_and(|skipped| skipped > 5)),
    )
    .await
    .expect("skipped ticks")
    .expect("telemetry");
    h.output.command(OutputCommand::Stop);
    assert_eq!(h.report().await, OutputEvent::Stopped);
}

#[tokio::test]
async fn program_output_without_a_renderer_is_unavailable() {
    let mut config = config();
    config.input = Input::RawPipe;
    let h = harness_with(config);
    assert!(!h.output.available());
    assert_eq!(h.output.unavailable_reason(), Some(RENDER_UNAVAILABLE));
}
