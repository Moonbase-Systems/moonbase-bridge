//! The noise gate: a port of Studio's `noise-gate-processor.js`.
//!
//! The envelope of the gain slews to the open or the closed level, with the attack when the gate
//! opens and while the hold lasts, and the release after. The detector is the largest `|x|` of the
//! channels, so both channels get the same gain.

use bridge_project::NoiseGate;

use super::smooth::{KEEP_128, RATE, Smooth, narrow, within};

/// Frames of Chrome's render quantum: the worklet reads its parameters once per quantum.
const QUANTUM: usize = 128;

/// What the parameters mean in samples and linear gain, recomputed once per quantum.
#[derive(Debug, Clone, Copy)]
struct Step {
    threshold: f64,
    closed: f64,
    attack: f64,
    release: f64,
    hold_samples: f64,
}

/// `1 − e^(−1 / (seconds · rate))`, with the 0.1 ms floor of the worklet.
fn one_pole(ms: f64) -> f64 {
    1.0 - (-1.0 / ((ms / 1000.0).max(0.0001) * RATE)).exp()
}

#[derive(Debug, Clone)]
pub(super) struct Gate {
    envelope: f64,
    /// Samples left of the hold. Not rounded, as in the worklet.
    hold: f64,
    quantum_left: usize,
    threshold_db: Smooth,
    attack_ms: Smooth,
    hold_ms: Smooth,
    release_ms: Smooth,
    range_db: Smooth,
    step: Step,
}

impl Gate {
    pub(super) fn new(params: &NoiseGate) -> Self {
        let mut gate = Self {
            envelope: 1.0,
            hold: 0.0,
            quantum_left: 0,
            threshold_db: Smooth::new(within(params.threshold_db, -80.0, 0.0)),
            attack_ms: Smooth::new(within(params.attack_ms, 0.1, 200.0)),
            hold_ms: Smooth::new(within(params.hold_ms, 0.0, 2000.0)),
            release_ms: Smooth::new(within(params.release_ms, 5.0, 2000.0)),
            range_db: Smooth::new(within(params.range_db, -80.0, 0.0)),
            step: Step {
                threshold: 0.0,
                closed: 0.0,
                attack: 0.0,
                release: 0.0,
                hold_samples: 0.0,
            },
        };
        gate.update_step();
        gate
    }

    fn update_step(&mut self) {
        self.step = Step {
            threshold: 10f64.powf(self.threshold_db.value() / 20.0),
            closed: 10f64.powf(self.range_db.value() / 20.0),
            attack: one_pole(self.attack_ms.value()),
            release: one_pole(self.release_ms.value()),
            // Milliseconds times 48 stay exact for whole milliseconds.
            hold_samples: self.hold_ms.value() * (RATE / 1000.0),
        };
    }

    fn moving(&self) -> bool {
        [
            &self.threshold_db,
            &self.attack_ms,
            &self.hold_ms,
            &self.release_ms,
            &self.range_db,
        ]
        .iter()
        .any(|smooth| smooth.is_moving())
    }

    /// One sample of the envelope. `peak` is the largest `|x|` of the channels.
    pub(super) fn step(&mut self, peak: f64) -> f64 {
        let open = peak >= self.step.threshold;
        let mut target = self.step.closed;
        if open {
            target = 1.0;
            self.hold = self.step.hold_samples;
        } else if self.hold > 0.0 {
            target = 1.0;
            self.hold -= 1.0;
        }
        // After the decrement, as in the worklet.
        let rate = if open || self.hold > 0.0 {
            self.step.attack
        } else {
            self.step.release
        };
        self.envelope += (target - self.envelope) * rate;
        self.envelope
    }

    /// Gates `frames` frames of `channels` interleaved channels in place. Returns `channels`.
    pub(super) fn process(&mut self, buffer: &mut [f32], frames: usize, channels: usize) -> usize {
        for frame in buffer.chunks_exact_mut(channels).take(frames) {
            if self.quantum_left == 0 {
                if self.moving() {
                    for smooth in [
                        &mut self.threshold_db,
                        &mut self.attack_ms,
                        &mut self.hold_ms,
                        &mut self.release_ms,
                        &mut self.range_db,
                    ] {
                        smooth.advance(KEEP_128);
                    }
                    self.update_step();
                }
                self.quantum_left = QUANTUM;
            }
            self.quantum_left -= 1;
            let peak = frame
                .iter()
                .fold(0.0_f64, |peak, sample| peak.max(f64::from(sample.abs())));
            let envelope = self.step(peak);
            for sample in frame {
                *sample = narrow(f64::from(*sample) * envelope);
            }
        }
        channels
    }

    /// Copies the running state of the same gate. The parameters glide from the old values.
    pub(super) fn carry_from(&mut self, old: &Self) {
        self.threshold_db.start_at(&old.threshold_db);
        self.attack_ms.start_at(&old.attack_ms);
        self.hold_ms.start_at(&old.hold_ms);
        self.release_ms.start_at(&old.release_ms);
        self.range_db.start_at(&old.range_db);
        self.update_step();
        self.envelope = old.envelope;
        self.hold = old.hold;
        self.quantum_left = old.quantum_left;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defaults() -> NoiseGate {
        NoiseGate {
            threshold_db: -40.0,
            attack_ms: 5.0,
            hold_ms: 80.0,
            release_ms: 150.0,
            range_db: -60.0,
        }
    }

    #[test]
    fn it_holds_for_the_hold_time_and_then_releases() {
        let mut gate = Gate::new(&defaults());
        assert!((gate.step(0.5) - 1.0).abs() < f64::EPSILON);
        for _ in 0..3840 {
            assert_eq!(
                gate.step(0.0).to_bits(),
                1.0_f64.to_bits(),
                "exactly open during the hold"
            );
        }
        let mut last = 1.0;
        for _ in 0..7200 {
            last = gate.step(0.0);
        }
        assert!((last - 0.368_511_6).abs() < 1e-6, "{last}");
    }

    #[test]
    fn both_channels_get_the_gain_of_the_louder_one() {
        let mut gate = Gate::new(&defaults());
        // 0.001 is below the threshold of 0.01, 0.5 is above it.
        let mut buffer = vec![0.5_f32, 0.001, 0.5, 0.001];
        gate.process(&mut buffer, 2, 2);
        assert!((buffer[0] - 0.5).abs() < 1e-6 && (buffer[1] - 0.001).abs() < 1e-8);
    }

    #[test]
    fn the_quantum_phase_runs_across_blocks() {
        let mut moving = Gate::new(&defaults());
        let mut target = defaults();
        target.threshold_db = -20.0;
        let mut new = Gate::new(&target);
        new.carry_from(&moving);
        let mut buffer = vec![0.0_f32; 480];
        // 480 frames are 3.75 quanta, so the next block starts a quarter in.
        moving.process(&mut buffer, 480, 1);
        assert_eq!(moving.quantum_left, 32);
        new.carry_from(&moving);
        assert_eq!(new.quantum_left, 32);
    }

    #[test]
    fn the_limits_hold_for_out_of_range_values() {
        let mut gate = Gate::new(&NoiseGate {
            threshold_db: f64::NAN,
            attack_ms: -5.0,
            hold_ms: 1e9,
            release_ms: 0.0,
            range_db: 1e9,
        });
        let mut buffer = vec![0.3_f32; 960];
        gate.process(&mut buffer, 480, 2);
        assert!(buffer.iter().all(|sample| sample.is_finite()));
    }
}
