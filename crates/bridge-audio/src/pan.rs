//! Panning as Web Audio's `StereoPannerNode` does it, in f64 and rounded to f32.

use std::f64::consts::FRAC_PI_2;

/// Gains of a mono input: `(left, right)`.
fn mono_gains(pan: f64) -> (f64, f64) {
    let x = f64::midpoint(pan.clamp(-1.0, 1.0), 1.0);
    let (sin, cos) = (x * FRAC_PI_2).sin_cos();
    (cos, sin)
}

/// The matrix of a stereo input: `[left to left, right to left, left to right, right to right]`.
fn stereo_matrix(pan: f64) -> [f64; 4] {
    let pan = pan.clamp(-1.0, 1.0);
    if pan <= 0.0 {
        let (sin, cos) = ((pan + 1.0) * FRAC_PI_2).sin_cos();
        [1.0, cos, 0.0, sin]
    } else {
        let (sin, cos) = (pan * FRAC_PI_2).sin_cos();
        [cos, 0.0, sin, 1.0]
    }
}

/// A mono sample panned to `(left, right)`.
pub(crate) fn pan_mono(input: f32, pan: f32) -> (f32, f32) {
    let (left, right) = mono_gains(f64::from(pan));
    #[expect(clippy::cast_possible_truncation, reason = "a sample is f32")]
    let panned = ((f64::from(input) * left) as f32, (f64::from(input) * right) as f32);
    panned
}

/// A stereo sample panned to `(left, right)`.
pub(crate) fn pan_stereo(left: f32, right: f32, pan: f32) -> (f32, f32) {
    let [ll, rl, lr, rr] = stereo_matrix(f64::from(pan));
    let (left, right) = (f64::from(left), f64::from(right));
    #[expect(clippy::cast_possible_truncation, reason = "a sample is f32")]
    let panned = ((left * ll + right * rl) as f32, (left * lr + right * rr) as f32);
    panned
}

/// The gains for one pan value, kept while the pan does not move.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PanGains {
    pan: f32,
    pub(crate) mono: [f32; 2],
    /// `[left to left, right to left, left to right, right to right]`.
    pub(crate) stereo: [f32; 4],
}

impl PanGains {
    pub(crate) fn new(pan: f32) -> Self {
        let (left, right) = mono_gains(f64::from(pan));
        let matrix = stereo_matrix(f64::from(pan));
        #[expect(clippy::cast_possible_truncation, reason = "gains are f32")]
        Self {
            pan,
            mono: [left as f32, right as f32],
            stereo: matrix.map(|gain| gain as f32),
        }
    }

    /// Recomputes only when the pan changed.
    pub(crate) fn set(&mut self, pan: f32) {
        if pan.to_bits() != self.pan.to_bits() {
            *self = Self::new(pan);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f64, tolerance: f64) {
        assert!((f64::from(a) - b).abs() < tolerance, "{a} is not {b}");
    }

    #[test]
    fn mono_pan_matches_web_audio() {
        for pan in [-1.0_f32, -0.5, 0.0, 0.25, 1.0] {
            let x = f64::midpoint(f64::from(pan), 1.0);
            let (left, right) = pan_mono(0.8, pan);
            close(left, 0.8 * (x * FRAC_PI_2).cos(), 1e-6);
            close(right, 0.8 * (x * FRAC_PI_2).sin(), 1e-6);
        }
    }

    #[test]
    fn stereo_pan_matches_web_audio() {
        let (input_left, input_right) = (0.6_f64, -0.4_f64);
        for pan in [-1.0_f32, -0.3, 0.0, 0.3, 1.0] {
            let (left, right) = pan_stereo(0.6, -0.4, pan);
            let pan = f64::from(pan);
            if pan <= 0.0 {
                let x = pan + 1.0;
                close(left, input_left + input_right * (x * FRAC_PI_2).cos(), 1e-6);
                close(right, input_right * (x * FRAC_PI_2).sin(), 1e-6);
            } else {
                let x = pan;
                close(left, input_left * (x * FRAC_PI_2).cos(), 1e-6);
                close(right, input_right + input_left * (x * FRAC_PI_2).sin(), 1e-6);
            }
        }
    }

    #[test]
    fn centre_mono_is_minus_3_db() {
        let (left, right) = pan_mono(1.0, 0.0);
        let db = 20.0 * f64::from(left).log10();
        assert!((db + 3.0103).abs() < 1e-4, "{db} dB");
        assert!((left - right).abs() < 1e-6);
    }

    #[test]
    fn cached_gains_follow_the_formulas() {
        let mut gains = PanGains::new(0.0);
        gains.set(0.25);
        let (left, right) = pan_mono(1.0, 0.25);
        assert!((gains.mono[0] - left).abs() < 1e-7 && (gains.mono[1] - right).abs() < 1e-7);
        let (stereo_left, _) = pan_stereo(1.0, 0.0, 0.25);
        assert!((gains.stereo[0] - stereo_left).abs() < 1e-7);
    }
}
