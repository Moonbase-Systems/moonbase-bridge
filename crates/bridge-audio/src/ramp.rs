//! Linear gain ramps over one block (D8): mute and fader never jump on air.

/// Frames a ramp takes: 10 ms.
pub(crate) const RAMP_FRAMES: u32 = 480;
// `set` divides by 480.0: the same number as f32.

/// A gain that moves to a new target in a straight line.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Ramp {
    current: f32,
    target: f32,
    step: f32,
    left: u32,
}

impl Ramp {
    /// Steady at `value`.
    pub(crate) const fn new(value: f32) -> Self {
        Self {
            current: value,
            target: value,
            step: 0.0,
            left: 0,
        }
    }

    /// Moves to `target` over [`RAMP_FRAMES`], starting from the current value.
    pub(crate) fn set(&mut self, target: f32) {
        self.target = target;
        if target.to_bits() == self.current.to_bits() {
            self.left = 0;
        } else {
            self.step = (target - self.current) / 480.0;
            self.left = RAMP_FRAMES;
        }
    }

    /// Carries the value of the old graph over, then runs to the target again.
    pub(crate) fn start_at(&mut self, value: f32) {
        let target = self.target;
        self.current = value;
        self.left = 0;
        self.set(target);
    }

    pub(crate) fn current(&self) -> f32 {
        self.current
    }

    pub(crate) fn is_steady(&self) -> bool {
        self.left == 0
    }

    /// The gain for the next frame. The last step lands on the target exactly.
    pub(crate) fn next(&mut self) -> f32 {
        if self.left == 0 {
            return self.current;
        }
        self.left -= 1;
        self.current = if self.left == 0 {
            self.target
        } else {
            self.current + self.step
        };
        self.current
    }

    /// Multiplies `buffer` (interleaved, `channels` per frame) by the gain, frame by frame.
    pub(crate) fn apply(&mut self, buffer: &mut [f32], channels: usize) {
        if self.is_steady() {
            if self.current.to_bits() != 1.0_f32.to_bits() {
                let gain = self.current;
                for sample in buffer {
                    *sample *= gain;
                }
            }
            return;
        }
        for frame in buffer.chunks_exact_mut(channels) {
            let gain = self.next();
            for sample in frame {
                *sample *= gain;
            }
        }
    }

    /// Adds `source * gain` to `destination`, frame by frame.
    pub(crate) fn add_scaled(&mut self, source: &[f32], destination: &mut [f32], channels: usize) {
        if self.is_steady() {
            let gain = self.current;
            if gain.to_bits() != 0.0_f32.to_bits() {
                for (to, from) in destination.iter_mut().zip(source) {
                    *to += from * gain;
                }
            }
            return;
        }
        for (to, from) in destination
            .chunks_exact_mut(channels)
            .zip(source.chunks_exact(channels))
        {
            let gain = self.next();
            for (to, from) in to.iter_mut().zip(from) {
                *to += from * gain;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ramp_reaches_its_target_after_480_samples_exactly() {
        let mut ramp = Ramp::new(1.0);
        ramp.set(0.0);
        assert!(!ramp.is_steady());
        let mut previous = 1.0;
        for index in 0..RAMP_FRAMES {
            let value = ramp.next();
            assert!(value < previous, "falls at sample {index}");
            previous = value;
        }
        assert_eq!(ramp.current().to_bits(), 0.0_f32.to_bits());
        assert!(ramp.is_steady());
        assert_eq!(ramp.next().to_bits(), 0.0_f32.to_bits());
    }

    #[test]
    fn a_ramp_is_linear() {
        let mut ramp = Ramp::new(0.0);
        ramp.set(1.0);
        for _ in 0..239 {
            ramp.next();
        }
        assert!((ramp.next() - 0.5).abs() < 1e-6);
    }

    #[test]
    fn a_new_target_mid_ramp_starts_from_the_current_value() {
        let mut ramp = Ramp::new(0.0);
        ramp.set(1.0);
        for _ in 0..240 {
            ramp.next();
        }
        let middle = ramp.current();
        ramp.set(0.0);
        let first = ramp.next();
        assert!(first < middle && middle - first < 0.01, "{middle} then {first}");
        for _ in 1..RAMP_FRAMES {
            ramp.next();
        }
        assert_eq!(ramp.current().to_bits(), 0.0_f32.to_bits());
    }

    #[test]
    fn start_at_carries_the_old_value_to_the_new_target() {
        let mut ramp = Ramp::new(1.0);
        ramp.start_at(0.25);
        assert!(ramp.is_steady() || ramp.current() < 1.0);
        let mut buffer = [1.0; 960];
        ramp.apply(&mut buffer, 2);
        assert!((buffer[0] - 0.25).abs() < 0.01);
        assert_eq!(buffer[958].to_bits(), 1.0_f32.to_bits());
    }

    #[test]
    fn a_steady_gain_scales_and_adds() {
        let mut gain = Ramp::new(0.5);
        let mut buffer = [1.0, 2.0, 3.0, 4.0];
        gain.apply(&mut buffer, 2);
        assert!(
            buffer
                .iter()
                .zip([0.5, 1.0, 1.5, 2.0])
                .all(|(a, b)| (a - b).abs() < 1e-6)
        );
        let mut sum = [1.0; 4];
        gain.add_scaled(&buffer, &mut sum, 2);
        assert!(
            sum.iter()
                .zip([1.25, 1.5, 1.75, 2.0])
                .all(|(a, b)| (a - b).abs() < 1e-6)
        );
    }
}
