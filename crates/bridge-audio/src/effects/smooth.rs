//! Parameter smoothing as Studio does it: `setTargetAtTime(value, now, 0.015)`.
//!
//! A parameter moves along `value = target + (value − target) · keep`, with `keep` the share that
//! is left after one step. At 48 kHz a 15 ms time constant is 720 samples, so one step of `n`
//! samples keeps `e^(−n / 720)`.

/// The rate the mixer works at, as f64 for the DSP.
pub(super) const RATE: f64 = 48_000.0;
/// `e^(−1 / 720)`: one sample of a 15 ms time constant at 48 kHz.
pub(super) const KEEP_1: f64 = 0.998_612_075_170_908_3;
/// `e^(−32 / 720)`.
pub(super) const KEEP_32: f64 = 0.956_528_739_103_029_3;
/// `e^(−128 / 720)`: one render quantum of Chrome.
pub(super) const KEEP_128: f64 = 0.837_128_431_360_763_6;

/// A parameter that glides to its target.
#[derive(Debug, Clone, Copy)]
pub(super) struct Smooth {
    value: f64,
    target: f64,
}

impl Smooth {
    /// Steady at `value`.
    pub(super) const fn new(value: f64) -> Self {
        Self { value, target: value }
    }

    pub(super) const fn value(&self) -> f64 {
        self.value
    }

    pub(super) const fn is_moving(&self) -> bool {
        self.value.to_bits() != self.target.to_bits()
    }

    /// `value = target + (value − target) · keep`. Snaps to the target once
    /// `|value − target| <= 1e-6 · max(1, |target|)`, so a parameter does end. Returns whether the
    /// value changed.
    pub(super) fn advance(&mut self, keep: f64) -> bool {
        if !self.is_moving() {
            return false;
        }
        let next = self.target + (self.value - self.target) * keep;
        self.value = if (next - self.target).abs() <= 1e-6 * self.target.abs().max(1.0) {
            self.target
        } else {
            next
        };
        true
    }

    /// Continues from the value of the old graph. The target stays.
    pub(super) const fn start_at(&mut self, old: &Self) {
        self.value = old.value;
    }
}

/// A computed sample as f32. The mixer works in f32 and the DSP state in f64.
#[expect(clippy::cast_possible_truncation, reason = "a sample is f32")]
pub(super) const fn narrow(value: f64) -> f32 {
    value as f32
}

/// Clamps a document value. NaN gives `min`.
pub(super) fn within(value: f64, min: f64, max: f64) -> f64 {
    if value.is_nan() { min } else { value.clamp(min, max) }
}

/// 0 below 1e-20, so state never decays into denormals.
pub(super) const fn flush(value: f64) -> f64 {
    if value.abs() < 1e-20 { 0.0 } else { value }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_keep_constants_are_the_exponentials() {
        for (keep, samples) in [(KEEP_1, 1.0), (KEEP_32, 32.0), (KEEP_128, 128.0)] {
            assert!((keep - (-samples / 720.0_f64).exp()).abs() < 1e-15, "{samples}");
        }
    }

    #[test]
    fn one_time_constant_covers_63_percent_and_the_end_snaps() {
        let mut smooth = Smooth::new(0.0);
        smooth.target = 1.0;
        assert!(smooth.is_moving());
        for _ in 0..720 {
            assert!(smooth.advance(KEEP_1));
        }
        assert!((smooth.value() - 0.632_120_559).abs() < 1e-9, "{}", smooth.value());
        let mut steps = 0;
        while smooth.advance(KEEP_1) {
            steps += 1;
            assert!(steps < 100_000);
        }
        assert_eq!(smooth.value().to_bits(), 1.0_f64.to_bits());
        assert!(!smooth.is_moving());
        assert!(!smooth.advance(KEEP_1));
    }

    #[test]
    fn start_at_keeps_the_target() {
        let mut next = Smooth::new(5.0);
        next.start_at(&Smooth::new(2.0));
        assert!(next.is_moving());
        assert!((next.value() - 2.0).abs() < f64::EPSILON);
        while next.advance(KEEP_128) {}
        assert!((next.value() - 5.0).abs() < f64::EPSILON);
    }

    #[test]
    fn within_clamps_and_maps_nan_to_the_minimum() {
        assert!((within(5.0, 0.0, 1.0) - 1.0).abs() < f64::EPSILON);
        assert!((within(-5.0, 0.0, 1.0)).abs() < f64::EPSILON);
        assert!((within(f64::NAN, -3.0, 1.0) + 3.0).abs() < f64::EPSILON);
        assert!((within(f64::INFINITY, 0.0, 9.0) - 9.0).abs() < f64::EPSILON);
    }

    #[test]
    fn flush_zeroes_tiny_values_only() {
        assert!(flush(1e-21).abs() < f64::EPSILON && flush(-1e-30).abs() < f64::EPSILON);
        assert!((flush(1e-19) - 1e-19).abs() < f64::EPSILON);
    }
}
