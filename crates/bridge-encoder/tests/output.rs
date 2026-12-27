//! `FfmpegOutput` against `fake-ffmpeg`: no network, no real encoder.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bridge_audio::{Mixer, MixerConfig, PROGRAM_RESERVE_FRAMES, PcmBus, samples_for_tick};
use bridge_contract::ErrorCode;
use bridge_encoder::{
    FfmpegConfig, FfmpegOutput, Input, LIBX264, RENDER_UNAVAILABLE, Telemetry, info, probe_encoders, shutdown_pair,
    spec,
};
use bridge_platform::{AudioManager, FakeAudioSessions, test_tone_key, test_tone_script};
use bridge_project::Rate;
use bridge_render::FrameBus;
use bridge_session::{Output, OutputCommand, OutputEvent, ProgramView, Reporter, StreamSettings};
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
        Some("ffmpeg version fake-7.1 Copyright (c) the Moonbase tests")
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

// Program audio: the mix reaches `fake-ffmpeg` over the loopback socket, frame by frame.

/// A mixer that plays only the test tone, and its bus.
async fn mixer_with_tone() -> (Mixer, PcmBus) {
    let fake = FakeAudioSessions::real_time();
    fake.script(test_tone_key(), test_tone_script());
    let sessions = AudioManager::spawn(Box::new(fake)).expect("sessions");
    let pcm = PcmBus::new();
    let mixer = Mixer::spawn(MixerConfig {
        view: watch::channel(ProgramView::default()).1,
        live: watch::channel(bridge_session::LiveMix::default()).1,
        sessions: std::sync::Arc::new(sessions),
        pcm: pcm.clone(),
        record: None,
        events: None,
        test_tone: Some(test_tone_key()),
        monitor: None,
        loopback: bridge_platform::LoopbackState::default(),
        voices: None,
        pages: bridge_platform::PageSound::default(),
        attended: None,
    })
    .expect("mixer");
    tokio::time::sleep(Duration::from_millis(200)).await;
    (mixer, pcm)
}

/// The audio frames of the first `video` frames: `floor(video * 48000 * den / num)`.
fn s(rate: Rate, video: u64) -> u64 {
    (0..video).map(|tick| samples_for_tick(rate, tick) as u64).sum()
}

/// Part of a report's name. It keeps two tests apart that the same timer tick wakes: on Windows
/// they can read the same time, and then one takes the report of the other.
static NEXT_REPORT: AtomicU64 = AtomicU64::new(0);

/// A stream of the `report` family: the report file is named after the key.
struct Reported {
    h: Harness,
    report: PathBuf,
}

impl Reported {
    fn start(scenario: &str, fps: f64, config: FfmpegConfig) -> Self {
        let mut h = harness_with(config);
        let name = format!(
            "audio-{scenario}-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos(),
            NEXT_REPORT.fetch_add(1, Ordering::Relaxed)
        );
        let report = std::env::temp_dir().join(format!("fake-ffmpeg-{name}.report"));
        h.output.command(OutputCommand::Start(StreamSettings {
            frame_rate: fps,
            url: format!("rtmp://fake/{scenario}"),
            stream_key: name,
            ..raw_settings(scenario)
        }));
        Self { h, report }
    }

    /// Stops the stream and returns what the fake saw.
    async fn stop(mut self) -> std::collections::HashMap<String, f64> {
        self.h.output.command(OutputCommand::Stop);
        assert_eq!(self.h.report().await, OutputEvent::Stopped);
        let text = std::fs::read_to_string(&self.report).expect("report");
        let _ = std::fs::remove_file(&self.report);
        text.lines()
            .filter_map(|line| line.split_once('='))
            .map(|(key, value)| (key.to_owned(), value.parse().expect("number")))
            .collect()
    }
}

/// A whole number from the report.
fn count(seen: &std::collections::HashMap<String, f64>, key: &str) -> u64 {
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a frame count")]
    let value = seen[key] as u64;
    value
}

fn audio_config(pcm: &PcmBus) -> FfmpegConfig {
    let mut config = config().with_program(FrameBus::new()).with_audio(pcm.clone());
    config.stop_grace = Duration::from_secs(3);
    config
}

/// Runs a `report` stream for three seconds at `fps` and checks that the audio kept in step.
async fn audio_keeps_in_step(fps: f64, rate: Rate) {
    let (_mixer, pcm) = mixer_with_tone().await;
    let mut stream = Reported::start("report", fps, audio_config(&pcm));
    assert_eq!(stream.h.report().await, OutputEvent::Live);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let audio = stream.h.telemetry.borrow().audio.expect("audio telemetry");
    let seen = stream.stop().await;
    assert_eq!(count(&seen, "audio_connected"), 1);
    assert_eq!(count(&seen, "audio_eof"), 1);
    let (video, audio_frames) = (count(&seen, "frames"), count(&seen, "audio_frames"));
    assert!(video > 60, "{video} frames");
    assert!(
        [s(rate, video), s(rate, video + 1)].contains(&audio_frames),
        "{audio_frames} audio frames for {video} video frames"
    );
    assert!(
        (0.24..=0.26).contains(&seen["audio_peak"]),
        "peak {}",
        seen["audio_peak"]
    );
    assert!(audio.filled_frames <= 3200, "{audio:?}");
    assert!(audio.dropped_frames <= 3200, "{audio:?}");
    assert!((960..=4000).contains(&audio.queued_frames), "{audio:?}");
}

#[tokio::test]
async fn program_audio_reaches_ffmpeg_in_step_with_the_frames() {
    audio_keeps_in_step(30.0, Rate { num: 30, den: 1 }).await;
}

#[tokio::test]
async fn program_audio_at_29_97_follows_the_frame_count() {
    audio_keeps_in_step(29.97, Rate { num: 30_000, den: 1001 }).await;
}

/// `ffmpeg` 8 and 9 take no second picture before the first packet of sound, which is longer than a
/// tick. Bridge writes the sound of a tick only after the picture before it, so without sound ahead
/// each waits for the other.
#[tokio::test]
async fn a_stream_starts_when_ffmpeg_wants_a_packet_of_sound_first() {
    for (fps, rate) in [
        (24.0, Rate { num: 24, den: 1 }),
        (29.97, Rate { num: 30_000, den: 1001 }),
        (60.0, Rate { num: 60, den: 1 }),
    ] {
        let (_mixer, pcm) = mixer_with_tone().await;
        let mut stream = Reported::start("packets", fps, audio_config(&pcm));
        assert_eq!(stream.h.report().await, OutputEvent::Live, "{fps} fps");
        let moves = |t: &Telemetry| {
            t.progress
                .as_ref()
                .and_then(|p| p.frame)
                .is_some_and(|frame| frame > 10)
        };
        timeout(Duration::from_secs(5), stream.h.telemetry.wait_for(moves))
            .await
            .unwrap_or_else(|_| panic!("the pictures stand still at {fps} fps"))
            .expect("telemetry");
        let seen = stream.stop().await;
        // The sound ahead is paid back: from then on every picture has exactly its own sound.
        let (video, audio_frames) = (count(&seen, "frames"), count(&seen, "audio_frames"));
        assert!(
            [s(rate, video), s(rate, video + 1)].contains(&audio_frames),
            "{audio_frames} audio frames for {video} video frames at {fps} fps"
        );
        assert!(
            seen["audio_peak"] > 0.24,
            "the mix follows, peak {}",
            seen["audio_peak"]
        );
    }
}

#[tokio::test]
async fn a_stopped_mixer_fills_silence_and_the_stream_goes_on() {
    let pcm = PcmBus::new();
    let mut stream = Reported::start("report", 30.0, audio_config(&pcm));
    assert_eq!(stream.h.report().await, OutputEvent::Live);
    let frame = |h: &Harness| {
        h.telemetry
            .borrow()
            .progress
            .as_ref()
            .and_then(|p| p.frame)
            .unwrap_or(0)
    };
    let before = frame(&stream.h);
    tokio::time::sleep(Duration::from_secs(2)).await;
    let audio = stream.h.telemetry.borrow().audio.expect("audio telemetry");
    let rose = frame(&stream.h) - before;
    let seen = stream.stop().await;
    assert!(audio.filled_frames >= 72_000, "{audio:?}");
    assert!(rose >= 50, "{rose} frames in 2 s");
    assert!(seen["audio_peak"] < 1e-9, "peak {}", seen["audio_peak"]);
    let (video, audio_frames) = (count(&seen, "frames"), count(&seen, "audio_frames"));
    let rate = Rate { num: 30, den: 1 };
    assert!([s(rate, video), s(rate, video + 1)].contains(&audio_frames));
}

#[tokio::test]
async fn skipped_ticks_skip_their_audio() {
    let (_mixer, pcm) = mixer_with_tone().await;
    let mut stream = Reported::start("slowreport", 30.0, audio_config(&pcm));
    assert_eq!(stream.h.report().await, OutputEvent::Live);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let skipped = stream.h.telemetry.borrow().skipped_frames.expect("skipped");
    let seen = stream.stop().await;
    assert!(skipped > 10, "{skipped} skipped ticks");
    let (video, audio_frames) = (count(&seen, "frames"), count(&seen, "audio_frames"));
    assert!((15..=45).contains(&video), "{video} frames");
    let rate = Rate { num: 30, den: 1 };
    assert!(
        [s(rate, video), s(rate, video + 1)].contains(&audio_frames),
        "{audio_frames} audio frames for {video} video frames"
    );
}

#[tokio::test]
async fn a_reader_that_takes_audio_slowly_makes_the_writer_skip() {
    let (_mixer, pcm) = mixer_with_tone().await;
    let mut h = harness_with(audio_config(&pcm));
    h.output.command(OutputCommand::Start(raw_settings("slowaudio")));
    assert_eq!(h.report().await, OutputEvent::Live);
    timeout(
        Duration::from_secs(10),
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
async fn ffmpeg_that_never_opens_the_audio_input_fails_as_spawn_failed() {
    let pcm = PcmBus::new();
    let mut config = audio_config(&pcm);
    config.pcm_accept_timeout = Duration::from_secs(1);
    let mut h = harness_with(config);
    h.output.command(OutputCommand::Start(raw_settings("noaudio")));
    loop {
        match h.report().await {
            OutputEvent::Live => {}
            event => {
                assert_eq!(Harness::failure_reason(&event), "spawn_failed");
                break;
            }
        }
    }
    assert!(
        pcm.subscribe(PROGRAM_RESERVE_FRAMES, 1600).is_some(),
        "the failed run let the bus go"
    );
}

#[tokio::test]
async fn a_failed_run_resumes_with_a_new_audio_connection() {
    let pcm = PcmBus::new();
    let mut h = harness_with(audio_config(&pcm));
    h.output.command(OutputCommand::Start(raw_settings("drop")));
    assert_eq!(h.report().await, OutputEvent::Live);
    assert_eq!(Harness::failure_reason(&h.report().await), "exited");
    drop(
        pcm.subscribe(PROGRAM_RESERVE_FRAMES, 1600)
            .expect("the dead run let the bus go"),
    );

    h.output.command(OutputCommand::Resume);
    assert_eq!(h.report().await, OutputEvent::Live);
    assert!(
        pcm.subscribe(PROGRAM_RESERVE_FRAMES, 1600).is_none(),
        "the second run holds the bus"
    );
    h.output.command(OutputCommand::Stop);
    loop {
        match h.report().await {
            OutputEvent::Stopped => break,
            OutputEvent::Failed(_) => {}
            other => panic!("unexpected {other:?}"),
        }
    }
    assert!(pcm.subscribe(PROGRAM_RESERVE_FRAMES, 1600).is_some());
}
