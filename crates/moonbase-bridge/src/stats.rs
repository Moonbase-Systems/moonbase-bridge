//! `runtime.stats` once a second while the program runs (STU-31).
//!
//! FPS, bitrate, speed, and dropped frames come from `ffmpeg -progress`. CPU and memory are
//! Bridge and `ffmpeg` together. A measurement Bridge does not have is `null`.

use std::time::{Duration, Instant};

use bridge_contract::{Measured, RuntimeStats, ServerFrame, SessionState};
use bridge_encoder::Telemetry;
use bridge_render::ProgramStats;
use bridge_server::Publisher;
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
    clock: Clock,
) {
    tokio::spawn(async move {
        let mut sampler = Sampler::new(render);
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
    fn new(render: Option<ProgramStats>) -> Self {
        #[expect(clippy::cast_precision_loss, reason = "core counts are small")]
        let cores = std::thread::available_parallelism().map_or(1, std::num::NonZero::get) as f32;
        Self {
            system: System::new()
                .inspect_err(|error| tracing::warn!(%error, "cannot read process statistics"))
                .ok(),
            bridge: Pid::from_u32(std::process::id()),
            cores,
            render: render.map(|stats| RenderSampler { stats, last: None }),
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
            sources: Vec::new(),
            previews: Measured(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use bridge_encoder::EncoderProgress;

    use super::*;

    #[test]
    fn without_ffmpeg_only_the_process_is_measured() {
        let stats = Sampler::new(None).sample(&Telemetry::default(), "2026-12-04T12:00:00Z".to_owned());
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
        let stats = Sampler::new(None).sample(&telemetry, "2026-12-04T12:00:00Z".to_owned());
        assert_eq!(stats.fps, Measured(Some(29.9)));
        assert_eq!(stats.dropped_frames, Measured(Some(0)));
        assert_eq!(stats.encoder_skipped_frames, Measured(Some(3)));
    }

    #[test]
    fn render_counters_need_two_samples_for_fps() {
        let mut sampler = Sampler::new(Some(ProgramStats::default()));
        let first = sampler.sample(&Telemetry::default(), "2026-12-04T12:00:00Z".to_owned());
        assert_eq!(first.render_fps, Measured(None));
        assert_eq!(first.render_late_frames, Measured(Some(0)));
        let second = sampler.sample(&Telemetry::default(), "2026-12-04T12:00:01Z".to_owned());
        assert_eq!(second.render_fps, Measured(Some(0.0)));
    }
}
