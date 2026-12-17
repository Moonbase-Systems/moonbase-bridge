//! The limiter: a port of Studio's `limiter-processor.js` and the `DelayNode` it drives.
//!
//! The detector reads the input as it arrives and sets the gain at once when a peak is above the
//! ceiling, and releases it slowly. The output is the input delayed by the lookahead, times that
//! gain, so the gain is already down when the peak comes out. A lone peak can still get through:
//! the release starts at once, before the delayed peak arrives. Studio does the same.

use bridge_project::Limiter as LimiterParams;

use super::smooth::{KEEP_1, KEEP_128, RATE, Smooth, narrow, within};

/// Frames of Chrome's render quantum: the worklet reads its parameters once per quantum.
const QUANTUM: usize = 128;
/// Frames of the delay line. A power of two above the longest lookahead, 20 ms.
const RING: usize = 1024;
const MASK: usize = RING - 1;

/// The parameters of the detector, recomputed once per quantum.
#[derive(Debug, Clone, Copy)]
struct Cached {
    ceiling: f64,
    release: f64,
}

#[derive(Debug, Clone)]
pub(super) struct Limiter {
    gain: f64,
    ring: Box<[[f32; 2]; RING]>,
    /// Index of the newest frame.
    write: usize,
    /// The lookahead, in samples.
    delay: Smooth,
    ceiling_db: Smooth,
    release_ms: Smooth,
    cached: Cached,
    quantum_left: usize,
    /// Channels of the last run. 0 before the first.
    width: usize,
}

/// The lookahead of `params` in whole frames: 1 to 20 ms.
pub(super) fn lookahead_frames(params: &LimiterParams) -> usize {
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "48 to 960")]
    let frames = (within(params.lookahead_ms, 1.0, 20.0) * (RATE / 1000.0)).round() as usize;
    frames
}

impl Limiter {
    pub(super) fn new(params: &LimiterParams) -> Self {
        let mut limiter = Self {
            gain: 1.0,
            ring: Box::new([[0.0; 2]; RING]),
            write: 0,
            delay: Smooth::new(within(params.lookahead_ms, 1.0, 20.0) * (RATE / 1000.0)),
            ceiling_db: Smooth::new(within(params.ceiling_db, -24.0, 0.0)),
            release_ms: Smooth::new(within(params.release_ms, 5.0, 500.0)),
            cached: Cached {
                ceiling: 1.0,
                release: 0.0,
            },
            quantum_left: 0,
            width: 0,
        };
        limiter.update_cached();
        limiter
    }

    fn update_cached(&mut self) {
        self.cached = Cached {
            ceiling: 10f64.powf(self.ceiling_db.value() / 20.0),
            release: 1.0 - (-1.0 / ((self.release_ms.value() / 1000.0).max(0.0001) * RATE)).exp(),
        };
    }

    /// One sample of the detector. Returns the applied gain.
    pub(super) fn step(&mut self, peak: f64) -> f64 {
        let needed = if peak > self.cached.ceiling && peak > 0.0 {
            self.cached.ceiling / peak
        } else {
            1.0
        };
        if needed < self.gain {
            self.gain = needed;
        } else {
            self.gain += (needed - self.gain) * self.cached.release;
        }
        self.gain
    }

    /// The channel count changed: a mono signal fills both sides of the ring, so mono to stereo
    /// needs nothing, and stereo to mono averages the sides.
    fn adapt_width(&mut self, channels: usize) {
        if self.width == 2 && channels == 1 {
            for frame in self.ring.iter_mut() {
                let mean = f32::midpoint(frame[0], frame[1]);
                *frame = [mean, mean];
            }
        }
        self.width = channels;
    }

    /// The input of `back` frames ago, for channel `channel`, at the fractional delay.
    fn delayed(&self, channel: usize) -> f64 {
        let delay = self.delay.value();
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the delay is clamped to 48 to 960 samples"
        )]
        let whole = delay as usize;
        #[expect(clippy::cast_precision_loss, reason = "a small whole number")]
        let fraction = delay - whole as f64;
        let newer = f64::from(self.ring[self.write.wrapping_sub(whole) & MASK][channel]);
        if fraction == 0.0 {
            return newer;
        }
        let older = f64::from(self.ring[self.write.wrapping_sub(whole + 1) & MASK][channel]);
        newer * (1.0 - fraction) + older * fraction
    }

    /// Limits `frames` frames of `channels` interleaved channels in place. Returns `channels`.
    pub(super) fn process(&mut self, buffer: &mut [f32], frames: usize, channels: usize) -> usize {
        self.adapt_width(channels);
        for frame in buffer.chunks_exact_mut(channels).take(frames) {
            if self.quantum_left == 0 {
                if self.ceiling_db.is_moving() || self.release_ms.is_moving() {
                    self.ceiling_db.advance(KEEP_128);
                    self.release_ms.advance(KEEP_128);
                    self.update_cached();
                }
                self.quantum_left = QUANTUM;
            }
            self.quantum_left -= 1;
            self.delay.advance(KEEP_1);
            self.write = self.write.wrapping_add(1) & MASK;
            let left = frame[0];
            self.ring[self.write] = [left, frame[channels - 1]];
            let peak = frame
                .iter()
                .fold(0.0_f64, |peak, sample| peak.max(f64::from(sample.abs())));
            let gain = self.step(peak);
            for (channel, sample) in frame.iter_mut().enumerate() {
                *sample = narrow(self.delayed(channel) * gain);
            }
        }
        channels
    }

    /// Copies the running state of the same limiter. The parameters glide from the old values.
    pub(super) fn carry_from(&mut self, old: &Self) {
        self.delay.start_at(&old.delay);
        self.ceiling_db.start_at(&old.ceiling_db);
        self.release_ms.start_at(&old.release_ms);
        self.update_cached();
        self.gain = old.gain;
        self.ring.copy_from_slice(&old.ring[..]);
        self.write = old.write;
        self.quantum_left = old.quantum_left;
        self.width = old.width;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defaults() -> LimiterParams {
        LimiterParams {
            ceiling_db: -1.0,
            release_ms: 80.0,
            lookahead_ms: 5.0,
        }
    }

    #[test]
    fn a_lone_peak_is_cut_at_once_and_comes_out_late() {
        let mut limiter = Limiter::new(&defaults());
        let mut buffer = vec![0.0_f32; 480];
        buffer[0] = 2.0;
        // The gain at the first sample is the ceiling over the peak.
        let mut check = limiter.clone();
        assert!((check.step(2.0) - 0.445_625_5).abs() < 1e-6);
        limiter.process(&mut buffer, 480, 1);
        assert!(buffer[..240].iter().all(|sample| sample.to_bits() == 0));
        assert!((f64::from(buffer[240]) - 0.958_426_6).abs() < 1e-5, "{}", buffer[240]);
    }

    #[test]
    fn steady_input_settles_at_the_ceiling() {
        let mut limiter = Limiter::new(&LimiterParams {
            ceiling_db: -6.0,
            ..defaults()
        });
        let mut buffer = vec![1.0_f32; 960];
        for _ in 0..50 {
            buffer.fill(1.0);
            limiter.process(&mut buffer, 480, 2);
        }
        for sample in &buffer {
            assert!((f64::from(*sample) - 0.501_187_2).abs() < 1e-6, "{sample}");
        }
    }

    #[test]
    fn both_channels_get_the_same_gain() {
        let mut limiter = Limiter::new(&defaults());
        let mut buffer = vec![0.0_f32; 960];
        for frame in buffer.as_chunks_mut::<2>().0 {
            *frame = [1.5, 0.3];
        }
        limiter.process(&mut buffer, 480, 2);
        let frame = buffer.as_chunks::<2>().0[400];
        assert!((frame[0] / frame[1] - 5.0).abs() < 1e-3, "{frame:?}");
    }

    #[test]
    fn the_lookahead_glides_when_it_changes() {
        let old = Limiter::new(&defaults());
        let mut new = Limiter::new(&LimiterParams {
            lookahead_ms: 10.0,
            ..defaults()
        });
        new.carry_from(&old);
        assert!(new.delay.is_moving());
        let mut buffer = vec![0.1_f32; 480];
        new.process(&mut buffer, 480, 1);
        assert!(new.delay.value() > 240.0 && new.delay.value() < 480.0);
    }

    #[test]
    fn the_limits_hold_for_out_of_range_values() {
        let mut limiter = Limiter::new(&LimiterParams {
            ceiling_db: 1e9,
            release_ms: -1.0,
            lookahead_ms: f64::NAN,
        });
        let mut buffer = vec![0.7_f32; 960];
        limiter.process(&mut buffer, 480, 2);
        assert!(buffer.iter().all(|sample| sample.is_finite()));
    }
}
