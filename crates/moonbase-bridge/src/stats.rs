//! `runtime.stats` once a second while the program runs (STU-31).
//!
//! FPS, bitrate, speed, and dropped frames come from `ffmpeg -progress`. CPU and memory are
//! Bridge and `ffmpeg` together. A measurement Bridge does not have is `null`.

use std::time::{Duration, Instant};

use std::collections::HashMap;
use std::sync::Arc;

use bridge_contract::{
    CapturePath, Measured, PreviewStats, RuntimeStats, ServerFrame, SessionState, SourceId, SourceStats,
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

/// Starts the sampler task. `render` is `None` while Program Output does not run.
pub(crate) fn spawn(
    publisher: Publisher,
    session: watch::Receiver<SessionState>,
    telemetry: watch::Receiver<Telemetry>,
    render: Option<ProgramStats>,
    previews: Option<Arc<PreviewMeter>>,
    clock: Clock,
) {
    tokio::spawn(async move {
        let mut sampler = Sampler::new(render, previews);
        let mut interval = tokio::time::interval(PERIOD);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            if !matches!(*session.borrow(), SessionState::Running | SessionState::Stopping) {
                continue;
            }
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
    /// Newest frame number and when it was seen, per source, for frames per second.
    sources: HashMap<SourceId, (Instant, u64)>,
    previews: Option<PreviewSampler>,
}

/// Turns the preview counters into the mean encode time of the last second.
struct PreviewSampler {
    meter: Arc<PreviewMeter>,
    last: (u64, u64),
}

impl PreviewSampler {
    fn sample(&mut self) -> Option<PreviewStats> {
        let open = self.meter.open();
        let (ns, count) = self.meter.encode_totals();
        let (last_ns, last_count) = std::mem::replace(&mut self.last, (ns, count));
        let encoded = count.saturating_sub(last_count);
        #[expect(clippy::cast_precision_loss, reason = "a second of encode time is far below 2^52 ns")]
        let encode_ms = (encoded > 0).then(|| ns.saturating_sub(last_ns) as f64 / encoded as f64 / 1_000_000.0);
        // Nothing open and nothing encoded: there is nothing to report.
        (open > 0 || encoded > 0).then(|| PreviewStats {
            open,
            encode_ms: Measured(encode_ms),
            dropped_frames: self.meter.dropped_frames(),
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
    fn new(render: Option<ProgramStats>, previews: Option<Arc<PreviewMeter>>) -> Self {
        #[expect(clippy::cast_precision_loss, reason = "core counts are small")]
        let cores = std::thread::available_parallelism().map_or(1, std::num::NonZero::get) as f32;
        Self {
            system: System::new()
                .inspect_err(|error| tracing::warn!(%error, "cannot read process statistics"))
                .ok(),
            bridge: Pid::from_u32(std::process::id()),
            cores,
            render: render.map(|stats| RenderSampler { stats, last: None }),
            sources: HashMap::new(),
            previews: previews.map(|meter| PreviewSampler { meter, last: (0, 0) }),
        }
    }

    fn sample(&mut self, telemetry: &Telemetry, at: String) -> RuntimeStats {
        let mut pids = vec![self.bridge];
        pids.extend(telemetry.pid.map(Pid::from_u32));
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
        }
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

fn reason_text(reason: CpuReason) -> String {
    reason.as_str().to_owned()
}

#[cfg(test)]
mod tests {
    use bridge_encoder::EncoderProgress;

    use super::*;

    #[test]
    fn previews_are_null_until_one_is_open_or_encoded() {
        let meter = Arc::new(PreviewMeter::default());
        let mut sampler = Sampler::new(None, Some(Arc::clone(&meter)));
        let stats = sampler.sample(&Telemetry::default(), "2026-12-09T12:00:00Z".to_owned());
        assert_eq!(stats.previews, Measured(None));
    }

    #[test]
    fn without_ffmpeg_only_the_process_is_measured() {
        let stats = Sampler::new(None, None).sample(&Telemetry::default(), "2026-12-04T12:00:00Z".to_owned());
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
        };
        let stats = Sampler::new(None, None).sample(&telemetry, "2026-12-04T12:00:00Z".to_owned());
        assert_eq!(stats.fps, Measured(Some(29.9)));
        assert_eq!(stats.dropped_frames, Measured(Some(0)));
        assert_eq!(stats.encoder_skipped_frames, Measured(Some(3)));
    }

    #[test]
    fn render_counters_need_two_samples_for_fps() {
        let mut sampler = Sampler::new(Some(ProgramStats::default()), None);
        let first = sampler.sample(&Telemetry::default(), "2026-12-04T12:00:00Z".to_owned());
        assert_eq!(first.render_fps, Measured(None));
        assert_eq!(first.render_late_frames, Measured(Some(0)));
        let second = sampler.sample(&Telemetry::default(), "2026-12-04T12:00:01Z".to_owned());
        assert_eq!(second.render_fps, Measured(Some(0.0)));
    }
}
