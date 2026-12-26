//! `runtime.stats` once a second while the program runs (STU-31).
//!
//! FPS, bitrate, speed, and dropped frames come from `ffmpeg -progress` of the stream. CPU and
//! memory are Bridge and every `ffmpeg` of it together. The recorder's own numbers are in
//! `recording` and never mix with the stream's. A sample goes out while the stream or a recording
//! runs. A measurement Bridge does not have is `null`.

use std::time::{Duration, Instant};

use std::collections::HashMap;
use std::sync::Arc;

use bridge_audio::{MixStats, SAMPLE_RATE};
use bridge_contract::{
    AudioSourceStats, AudioStats, CapturePath, Measured, PreviewStats, RecordingState, RecordingStats, RuntimeStats,
    ServerFrame, SessionState, SourceId, SourceStats,
};
use bridge_encoder::Telemetry;
use bridge_platform::{CpuReason, MediaClock};
use bridge_render::ProgramStats;
use bridge_server::{PreviewMeter, Publisher};
use bridge_session::Clock;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use tokio::sync::watch;

/// How often a sample goes out.
const PERIOD: Duration = Duration::from_secs(1);

/// What the sampler reads. `render` is `None` while Program Output does not run.
pub(crate) struct Inputs {
    pub(crate) publisher: Publisher,
    pub(crate) session: watch::Receiver<SessionState>,
    pub(crate) telemetry: watch::Receiver<Telemetry>,
    pub(crate) render: Option<ProgramStats>,
    pub(crate) mix: Option<MixStats>,
    pub(crate) previews: Option<Arc<PreviewMeter>>,
    pub(crate) clock: Clock,
    /// `None` when Bridge cannot record.
    pub(crate) recording: Option<RecordingFeed>,
}

/// The recorder's side of the numbers.
pub(crate) struct RecordingFeed {
    pub(crate) state: watch::Receiver<RecordingState>,
    pub(crate) telemetry: watch::Receiver<Telemetry>,
    pub(crate) free: watch::Receiver<Option<u64>>,
}

/// Whether a recording is starting, running, or ending: it has a process and a file.
const fn recording_active(state: RecordingState) -> bool {
    matches!(
        state,
        RecordingState::Starting | RecordingState::Recording | RecordingState::Stopping
    )
}

/// Whether a sample goes out: the stream runs, or a recording does. `None` is a Bridge that
/// cannot record.
pub(crate) const fn wanted(session: SessionState, recording: Option<RecordingState>) -> bool {
    if matches!(session, SessionState::Running | SessionState::Stopping) {
        return true;
    }
    match recording {
        Some(state) => recording_active(state),
        None => false,
    }
}

/// The recorder as the sampler sees it in one tick.
struct RecorderNow {
    telemetry: Telemetry,
    free: Option<u64>,
}

/// The recorder's numbers, but only while a recording is starting, running, or ending. After it,
/// `recording` is `null` and the old numbers are not shown.
fn recorder_now(feed: &RecordingFeed) -> Option<RecorderNow> {
    recording_active(*feed.state.borrow()).then(|| RecorderNow {
        telemetry: feed.telemetry.borrow().clone(),
        free: *feed.free.borrow(),
    })
}

/// Starts the sampler task.
pub(crate) fn spawn(inputs: Inputs) {
    let Inputs {
        publisher,
        session,
        telemetry,
        render,
        mix,
        previews,
        clock,
        recording,
    } = inputs;
    tokio::spawn(async move {
        let mut sampler = Sampler::new(render, mix, previews);
        let mut interval = tokio::time::interval(PERIOD);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let recording_state = recording.as_ref().map(|feed| *feed.state.borrow());
            if !wanted(*session.borrow(), recording_state) {
                continue;
            }
            // A late sample of a recording that just ended must not show the old numbers.
            sampler.recorder = recording.as_ref().and_then(recorder_now);
            let telemetry = telemetry.borrow().clone();
            let stats = sampler.sample(&telemetry, clock());
            publisher.publish(&ServerFrame::RuntimeStats { payload: stats });
        }
    });
}

struct Sampler {
    /// `None` when the system cannot be queried. CPU and memory are then `null`.
    system: Option<System>,
    bridge: Pid,
    cores: f32,
    render: Option<RenderSampler>,
    /// The program mixer, `None` when it did not start.
    mix: Option<MixStats>,
    /// Newest frame number and when it was seen, per source, for frames per second.
    sources: HashMap<SourceId, (Instant, u64)>,
    previews: Option<PreviewSampler>,
    /// The recorder of this tick. `None` unless a recording is starting, running, or ending.
    recorder: Option<RecorderNow>,
}

/// Turns the preview counters into the mean encode time of the last second.
struct PreviewSampler {
    meter: Arc<PreviewMeter>,
    last_encode: (u64, u64),
    last_delivery: (u64, u64, u64),
    last_dropped: u64,
    /// Raw RGBA parts sent at the last sample. They count toward the real rate, not the encode time.
    last_raw: u64,
    last_prepare: (u64, u64, u64, u64),
}

impl PreviewSampler {
    fn sample(&mut self) -> Option<PreviewStats> {
        let open = self.meter.open();
        let (ns, count) = self.meter.encode_totals();
        let (last_ns, last_count) = std::mem::replace(&mut self.last_encode, (ns, count));
        let encoded = count.saturating_sub(last_count);
        let raw = self.meter.raw_totals();
        let sent = encoded + raw.saturating_sub(std::mem::replace(&mut self.last_raw, raw));
        #[expect(clippy::cast_precision_loss, reason = "a second of encode time is far below 2^52 ns")]
        let encode_ms = (encoded > 0).then(|| ns.saturating_sub(last_ns) as f64 / encoded as f64 / 1_000_000.0);
        let (noticed, delivery_ns, deliveries) = self.meter.delivery_totals();
        let (last_noticed, last_delivery_ns, last_deliveries) =
            std::mem::replace(&mut self.last_delivery, (noticed, delivery_ns, deliveries));
        let noticed_delta = noticed.saturating_sub(last_noticed);
        let delivered = deliveries.saturating_sub(last_deliveries);
        #[expect(
            clippy::cast_precision_loss,
            reason = "a second of preview time is far below 2^52 ns"
        )]
        let frame_delivery_ms = (delivered > 0)
            .then(|| delivery_ns.saturating_sub(last_delivery_ns) as f64 / delivered as f64 / 1_000_000.0);
        let dropped = self.meter.dropped_frames();
        let dropped_delta = dropped.saturating_sub(self.last_dropped);
        self.last_dropped = dropped;
        let (requested, width) = self.meter.request();
        let (resize_ns, resizes, readback_ns, readbacks, skipped, height, path) = self.meter.prepare_totals();
        let (last_resize_ns, last_resizes, last_readback_ns, last_readbacks) =
            std::mem::replace(&mut self.last_prepare, (resize_ns, resizes, readback_ns, readbacks));
        let resize_count = resizes.saturating_sub(last_resizes);
        let read_count = readbacks.saturating_sub(last_readbacks);
        #[expect(clippy::cast_precision_loss, reason = "a second of GPU time is far below 2^52 ns")]
        let gpu_resize_ms = (resize_count > 0)
            .then(|| resize_ns.saturating_sub(last_resize_ns) as f64 / resize_count as f64 / 1_000_000.0);
        #[expect(
            clippy::cast_precision_loss,
            reason = "a second of readback time is far below 2^52 ns"
        )]
        let mean_readback_ms = (read_count > 0)
            .then(|| readback_ns.saturating_sub(last_readback_ns) as f64 / read_count as f64 / 1_000_000.0);
        #[expect(clippy::cast_precision_loss, reason = "frame counts stay far below 2^52")]
        let source_fps = (open > 0 && noticed_delta > 0).then(|| {
            let noticed = noticed_delta as f64;
            noticed / f64::from(open)
        });
        #[expect(clippy::cast_precision_loss, reason = "a second of frames stays far below 2^52")]
        let actual_fps = (sent > 0).then_some(sent as f64);
        let preview_status = (open > 0 || sent > 0).then(|| {
            if dropped_delta > 0 {
                "behind".to_owned()
            } else if sent == 0 {
                "starved".to_owned()
            } else {
                "streaming".to_owned()
            }
        });
        // Nothing open and nothing encoded: there is nothing to report.
        (open > 0 || sent > 0).then(|| PreviewStats {
            open,
            encode_ms: Measured(encode_ms),
            dropped_frames: dropped,
            requested_fps: Measured((requested > 0).then_some(requested)),
            actual_fps: Measured(actual_fps),
            source_fps: Measured(source_fps),
            frame_delivery_ms: Measured(frame_delivery_ms),
            preview_width: Measured((width > 0).then_some(width)),
            preview_status,
            gpu_resize_ms: Measured(gpu_resize_ms),
            readback_ms: Measured(mean_readback_ms),
            skipped_readbacks: skipped,
            preview_height: Measured((height > 0).then_some(height)),
            capture_path: path,
        })
    }
}

/// Turns the renderer's growing frame counter into frames per second.
struct RenderSampler {
    stats: ProgramStats,
    last: Option<(Instant, u64)>,
}

impl RenderSampler {
    /// Frames per second since the last call, `None` on the first one.
    fn fps(&mut self) -> Option<f64> {
        let now = (Instant::now(), self.stats.frames());
        let fps = self.last.and_then(|(at, frames)| {
            let seconds = now.0.duration_since(at).as_secs_f64();
            #[expect(clippy::cast_precision_loss, reason = "frame counts stay far below 2^52")]
            let drawn = now.1.saturating_sub(frames) as f64;
            (seconds > 0.0).then(|| drawn / seconds)
        });
        self.last = Some(now);
        fps
    }
}

impl Sampler {
    fn new(render: Option<ProgramStats>, mix: Option<MixStats>, previews: Option<Arc<PreviewMeter>>) -> Self {
        #[expect(clippy::cast_precision_loss, reason = "core counts are small")]
        let cores = std::thread::available_parallelism().map_or(1, std::num::NonZero::get) as f32;
        Self {
            system: System::new()
                .inspect_err(|error| tracing::warn!(%error, "cannot read process statistics"))
                .ok(),
            bridge: Pid::from_u32(std::process::id()),
            cores,
            render: render.map(|stats| RenderSampler { stats, last: None }),
            mix,
            sources: HashMap::new(),
            previews: previews.map(|meter| PreviewSampler {
                meter,
                last_encode: (0, 0),
                last_delivery: (0, 0, 0),
                last_dropped: 0,
                last_raw: 0,
                last_prepare: (0, 0, 0, 0),
            }),
            recorder: None,
        }
    }

    fn sample(&mut self, telemetry: &Telemetry, at: String) -> RuntimeStats {
        let mut pids = vec![self.bridge];
        pids.extend(telemetry.pid.map(Pid::from_u32));
        pids.extend(
            self.recorder
                .as_ref()
                .and_then(|recorder| recorder.telemetry.pid)
                .map(Pid::from_u32),
        );
        let mut cpu = None;
        let mut memory = None;
        if let Some(system) = &mut self.system {
            system.refresh_processes_specifics(
                ProcessesToUpdate::Some(&pids),
                true,
                ProcessRefreshKind::nothing().with_cpu().with_memory(),
            );
            for pid in &pids {
                if let Some(process) = system.process(*pid) {
                    *cpu.get_or_insert(0.0) += process.cpu_usage();
                    *memory.get_or_insert(0) += process.memory();
                }
            }
        }
        let progress = telemetry.progress.as_ref();
        RuntimeStats {
            at,
            fps: Measured(progress.and_then(|p| p.fps)),
            bitrate_kbps: Measured(progress.and_then(|p| p.bitrate_kbps)),
            speed: Measured(progress.and_then(|p| p.speed)),
            dropped_frames: Measured(progress.and_then(|p| p.dropped_frames)),
            cpu_percent: Measured(cpu.map(|cpu: f32| f64::from((cpu / self.cores).clamp(0.0, 100.0)))),
            memory_bytes: Measured(memory),
            render_fps: Measured(self.render.as_mut().and_then(RenderSampler::fps)),
            render_late_frames: Measured(self.render.as_ref().map(|render| render.stats.late_frames())),
            encoder_skipped_frames: Measured(telemetry.skipped_frames),
            sources: self.source_stats(),
            previews: Measured(self.previews.as_mut().and_then(PreviewSampler::sample)),
            audio: Measured(self.audio_stats(telemetry)),
            recording: Measured(
                self.recorder
                    .as_ref()
                    .map(|recorder| Box::new(recording_stats(recorder))),
            ),
        }
    }

    /// The program mix as the writer sent it to `ffmpeg` in this run, and the mixer's sources.
    /// `None` without a mixer.
    #[expect(clippy::cast_precision_loss, reason = "frame counts stay far below 2^52")]
    fn audio_stats(&self, telemetry: &Telemetry) -> Option<AudioStats> {
        let mix = self.mix.as_ref()?;
        let pcm = telemetry.audio.unwrap_or_default();
        let ms = |frames: u64| frames * 1000 / u64::from(SAMPLE_RATE);
        let mut sources: Vec<AudioSourceStats> = mix
            .sources()
            .into_iter()
            .map(|source| AudioSourceStats {
                source_id: source.source_id,
                drift_ppm: source.drift_ppm,
                buffer_ms: source.buffer_ms,
            })
            .collect();
        sources.sort_by(|a, b| a.source_id.0.cmp(&b.source_id.0));
        Some(AudioStats {
            filled_ms: ms(pcm.filled_frames),
            dropped_ms: ms(pcm.dropped_frames),
            program_delay_ms: pcm.queued_frames as f64 * 1000.0 / f64::from(SAMPLE_RATE),
            sources,
        })
    }

    /// One entry per live source the Program scene shows.
    fn source_stats(&mut self) -> Vec<SourceStats> {
        let Some(render) = &self.render else {
            return Vec::new();
        };
        let now = Instant::now();
        let mut stats = Vec::new();
        let mut seen = HashMap::new();
        for (source_id, source) in render.stats.live_sources() {
            let frame = source.frames.borrow().clone();
            let seq = frame.as_ref().map(|frame| frame.seq);
            let fps = match (self.sources.get(&source_id), seq) {
                (Some(&(at, before)), Some(seq)) => {
                    let seconds = now.duration_since(at).as_secs_f64();
                    #[expect(clippy::cast_precision_loss, reason = "frame counts stay far below 2^52")]
                    let frames = seq.saturating_sub(before) as f64;
                    (seconds > 0.0).then(|| frames / seconds)
                }
                _ => None,
            };
            if let Some(seq) = seq {
                seen.insert(source_id.clone(), (now, seq));
            }
            // Capture time on the media clock, so the age is the delay since the device delivered.
            #[expect(
                clippy::cast_precision_loss,
                reason = "nanoseconds in a process lifetime fit f64 well enough"
            )]
            let age_ms = frame
                .as_ref()
                .map(|frame| MediaClock::now_ns().saturating_sub(frame.captured_ns) as f64 / 1_000_000.0);
            let (path, reason) = match *source.path.borrow() {
                bridge_platform::CapturePath::Gpu => (CapturePath::Gpu, None),
                bridge_platform::CapturePath::Cpu(reason) => (CapturePath::Cpu, Some(reason_text(reason))),
            };
            stats.push(SourceStats {
                source_id,
                path,
                reason,
                fps: Measured(fps),
                age_ms: Measured(age_ms),
            });
        }
        self.sources = seen;
        stats.sort_by(|a, b| a.source_id.0.cmp(&b.source_id.0));
        stats
    }
}

/// The recorder's numbers. Everything comes from the recorder's own `ffmpeg`, never from the stream.
fn recording_stats(recorder: &RecorderNow) -> RecordingStats {
    let progress = recorder.telemetry.progress.as_ref();
    let ms = |frames: u64| frames * 1000 / u64::from(SAMPLE_RATE);
    RecordingStats {
        bytes: Measured(progress.and_then(|p| p.total_size)),
        fps: Measured(progress.and_then(|p| p.fps)),
        speed: Measured(progress.and_then(|p| p.speed)),
        skipped_frames: Measured(recorder.telemetry.skipped_frames),
        filled_ms: Measured(recorder.telemetry.audio.map(|audio| ms(audio.filled_frames))),
        dropped_ms: Measured(recorder.telemetry.audio.map(|audio| ms(audio.dropped_frames))),
        free_bytes: Measured(recorder.free),
    }
}

fn reason_text(reason: CpuReason) -> String {
    reason.as_str().to_owned()
}

#[cfg(test)]
mod tests {
    use bridge_encoder::{AudioTelemetry, EncoderProgress};

    use super::*;

    #[test]
    fn a_sample_goes_out_while_the_stream_or_a_recording_runs() {
        use RecordingState::{Error, Idle, Recording, Starting, Stopping};
        use SessionState::{Error as Failed, Ready, Running};
        let cases = [
            (Ready, None, false),
            (Ready, Some(Idle), false),
            (Ready, Some(Error), false),
            (Ready, Some(Starting), true),
            (Ready, Some(Recording), true),
            (Ready, Some(Stopping), true),
            (Running, None, true),
            (Running, Some(Idle), true),
            (SessionState::Stopping, Some(Idle), true),
            (Failed, Some(Idle), false),
        ];
        for (session, recording, want) in cases {
            assert_eq!(wanted(session, recording), want, "{session:?} {recording:?}");
        }
    }

    #[test]
    fn the_recorder_is_read_only_while_a_recording_is_active() {
        let (state, state_rx) = watch::channel(RecordingState::Idle);
        let (telemetry, telemetry_rx) = watch::channel(Telemetry::default());
        let (free, free_rx) = watch::channel(Some(9_u64));
        let feed = RecordingFeed {
            state: state_rx,
            telemetry: telemetry_rx,
            free: free_rx,
        };
        for idle in [RecordingState::Idle, RecordingState::Error] {
            state.send_replace(idle);
            assert!(recorder_now(&feed).is_none(), "{idle:?}");
        }
        for busy in [
            RecordingState::Starting,
            RecordingState::Recording,
            RecordingState::Stopping,
        ] {
            state.send_replace(busy);
            assert_eq!(recorder_now(&feed).expect("active").free, Some(9), "{busy:?}");
        }
        free.send_replace(None);
        telemetry.send_replace(Telemetry::default());
        assert_eq!(recorder_now(&feed).expect("active").free, None);
    }

    fn sample_recorder() -> RecorderNow {
        RecorderNow {
            telemetry: Telemetry {
                pid: None,
                encoder: Some("libx264".to_owned()),
                progress: Some(EncoderProgress {
                    fps: Some(29.5),
                    speed: Some(1.1),
                    total_size: Some(4096),
                    ..EncoderProgress::default()
                }),
                skipped_frames: Some(2),
                audio: Some(AudioTelemetry {
                    filled_frames: 4_800,
                    dropped_frames: 48_000,
                    queued_frames: 0,
                }),
            },
            free: Some(7_000),
        }
    }

    #[test]
    fn the_recorders_numbers_are_in_recording_and_the_streams_stay_null() {
        let mut sampler = Sampler::new(None, None, None);
        sampler.recorder = Some(sample_recorder());
        let stats = sampler.sample(&Telemetry::default(), "2026-12-17T12:00:00Z".to_owned());
        assert_eq!(stats.fps, Measured(None));
        assert_eq!(stats.speed, Measured(None));
        assert_eq!(stats.encoder_skipped_frames, Measured(None));
        assert_eq!(stats.audio, Measured(None));
        let recording = stats.recording.0.expect("recording");
        assert_eq!(recording.bytes, Measured(Some(4096)));
        assert_eq!(recording.fps, Measured(Some(29.5)));
        assert_eq!(recording.speed, Measured(Some(1.1)));
        assert_eq!(recording.skipped_frames, Measured(Some(2)));
        assert_eq!(recording.filled_ms, Measured(Some(100)));
        assert_eq!(recording.dropped_ms, Measured(Some(1000)));
        assert_eq!(recording.free_bytes, Measured(Some(7_000)));
    }

    #[test]
    fn the_stream_does_not_leak_into_recording_and_recording_is_null_without_a_recorder() {
        let stream = Telemetry {
            progress: Some(EncoderProgress {
                fps: Some(60.0),
                total_size: Some(1),
                ..EncoderProgress::default()
            }),
            skipped_frames: Some(9),
            ..Telemetry::default()
        };
        let mut sampler = Sampler::new(None, None, None);
        let stats = sampler.sample(&stream, "2026-12-17T12:00:00Z".to_owned());
        assert_eq!(stats.recording, Measured(None));
        assert_eq!(stats.fps, Measured(Some(60.0)));
        sampler.recorder = Some(RecorderNow {
            telemetry: Telemetry::default(),
            free: None,
        });
        let recording = sampler
            .sample(&stream, "2026-12-17T12:00:01Z".to_owned())
            .recording
            .0
            .expect("recording");
        assert_eq!(recording.bytes, Measured(None));
        assert_eq!(recording.fps, Measured(None));
        assert_eq!(recording.skipped_frames, Measured(None));
    }

    #[test]
    fn previews_are_null_until_one_is_open_or_encoded() {
        let meter = Arc::new(PreviewMeter::default());
        let mut sampler = Sampler::new(None, None, Some(Arc::clone(&meter)));
        let stats = sampler.sample(&Telemetry::default(), "2026-12-09T12:00:00Z".to_owned());
        assert_eq!(stats.previews, Measured(None));
    }

    #[test]
    fn without_ffmpeg_only_the_process_is_measured() {
        let stats = Sampler::new(None, None, None).sample(&Telemetry::default(), "2026-12-04T12:00:00Z".to_owned());
        assert_eq!(stats.fps, Measured(None));
        assert_eq!(stats.bitrate_kbps, Measured(None));
        assert!(stats.memory_bytes.0.is_some_and(|bytes| bytes > 0));
        assert!(stats.cpu_percent.0.is_some());
    }

    #[test]
    fn progress_fills_the_encoder_fields() {
        let telemetry = Telemetry {
            pid: None,
            encoder: Some("libx264".to_owned()),
            progress: Some(EncoderProgress {
                fps: Some(29.9),
                bitrate_kbps: Some(4480.0),
                speed: Some(1.0),
                dropped_frames: Some(0),
                ..EncoderProgress::default()
            }),
            skipped_frames: Some(3),
            audio: None,
        };
        let stats = Sampler::new(None, None, None).sample(&telemetry, "2026-12-04T12:00:00Z".to_owned());
        assert_eq!(stats.fps, Measured(Some(29.9)));
        assert_eq!(stats.dropped_frames, Measured(Some(0)));
        assert_eq!(stats.encoder_skipped_frames, Measured(Some(3)));
    }

    #[test]
    fn render_counters_need_two_samples_for_fps() {
        let mut sampler = Sampler::new(Some(ProgramStats::default()), None, None);
        let first = sampler.sample(&Telemetry::default(), "2026-12-04T12:00:00Z".to_owned());
        assert_eq!(first.render_fps, Measured(None));
        assert_eq!(first.render_late_frames, Measured(Some(0)));
        let second = sampler.sample(&Telemetry::default(), "2026-12-04T12:00:01Z".to_owned());
        assert_eq!(second.render_fps, Measured(Some(0.0)));
    }

    #[test]
    fn audio_is_null_without_a_mixer() {
        let telemetry = Telemetry {
            audio: Some(AudioTelemetry::default()),
            ..Telemetry::default()
        };
        let stats = Sampler::new(None, None, None).sample(&telemetry, "2026-12-14T12:00:00Z".to_owned());
        assert_eq!(stats.audio, Measured(None));
    }

    #[test]
    fn audio_comes_from_the_writer_and_the_mixer() {
        let telemetry = Telemetry {
            audio: Some(AudioTelemetry {
                filled_frames: 96_000,
                dropped_frames: 4_800,
                queued_frames: 1_760,
            }),
            ..Telemetry::default()
        };
        let stats =
            Sampler::new(None, Some(MixStats::default()), None).sample(&telemetry, "2026-12-14T12:00:00Z".to_owned());
        let audio = stats.audio.0.expect("audio");
        assert_eq!((audio.filled_ms, audio.dropped_ms), (2000, 100));
        assert!(
            (audio.program_delay_ms - 36.667).abs() < 0.001,
            "{}",
            audio.program_delay_ms
        );
        assert_eq!(audio.sources, vec![]);
    }
}
