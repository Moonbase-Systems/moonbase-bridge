//! Biquad filters with the coefficients of Chromium's `BiquadFilterNode`, for `eq-band` and
//! `high-pass`.
//!
//! The formulas are those of `third_party/blink/renderer/platform/audio/biquad.cc`, in f64. The
//! filter runs in Direct Form I and rounds only its output to f32.

#![expect(
    clippy::many_single_char_names,
    reason = "the filter formulas of the Web Audio specification use these names"
)]

use bridge_project::{EqBand, EqFilter, HighPass};
use std::f64::consts::PI;

use super::smooth::{KEEP_32, Smooth, flush, narrow, within};

/// Frames between two coefficient updates while a parameter glides.
const SEGMENT: usize = 32;
/// Half the sample rate: the frequency that is 1 normalised.
const NYQUIST: f64 = 24_000.0;

/// What kind of filter a `BiquadFilterNode` of this type is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Shape {
    Peaking,
    LowShelf,
    HighShelf,
    Notch,
    HighPass,
}

/// Normalised coefficients: `a0` is 1, and the feedback terms are added with a minus.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Coefficients {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

impl Coefficients {
    const PASS: Self = Self::flat(1.0);
    const ZERO: Self = Self::flat(0.0);

    /// A filter that only multiplies.
    const fn flat(gain: f64) -> Self {
        Self {
            b0: gain,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
        }
    }

    fn normalised(b: [f64; 3], a: [f64; 3]) -> Self {
        Self {
            b0: b[0] / a[0],
            b1: b[1] / a[0],
            b2: b[2] / a[0],
            a1: a[1] / a[0],
            a2: a[2] / a[0],
        }
    }

    /// `hz` against half the sample rate, `gain_db` for the peaking and shelving shapes, `q` as
    /// Web Audio defines it: linear, except for the high-pass, where it is in dB.
    pub(super) fn new(shape: Shape, hz: f64, gain_db: f64, q: f64) -> Self {
        let n = (hz / NYQUIST).clamp(0.0, 1.0);
        let a = 10f64.powf(gain_db / 40.0);
        match shape {
            Shape::Peaking => Self::peaking(n, a, q),
            Shape::Notch => Self::notch(n, q),
            Shape::HighPass => Self::high_pass(n, q),
            Shape::LowShelf => Self::low_shelf(n, a),
            Shape::HighShelf => Self::high_shelf(n, a),
        }
    }

    fn peaking(n: f64, a: f64, q: f64) -> Self {
        if !(n > 0.0 && n < 1.0) {
            return Self::PASS;
        }
        if q <= 0.0 {
            return Self::flat(a * a);
        }
        let w = PI * n;
        let alpha = w.sin() / (2.0 * q);
        let k = w.cos();
        Self::normalised(
            [1.0 + alpha * a, -2.0 * k, 1.0 - alpha * a],
            [1.0 + alpha / a, -2.0 * k, 1.0 - alpha / a],
        )
    }

    fn notch(n: f64, q: f64) -> Self {
        if !(n > 0.0 && n < 1.0) {
            return Self::PASS;
        }
        if q <= 0.0 {
            return Self::ZERO;
        }
        let w = PI * n;
        let alpha = w.sin() / (2.0 * q);
        let k = w.cos();
        Self::normalised([1.0, -2.0 * k, 1.0], [1.0 + alpha, -2.0 * k, 1.0 - alpha])
    }

    fn high_pass(n: f64, q_db: f64) -> Self {
        if n >= 1.0 {
            return Self::ZERO;
        }
        if n <= 0.0 {
            return Self::PASS;
        }
        let w = PI * n;
        let alpha = w.sin() / (2.0 * 10f64.powf(q_db / 20.0));
        let k = w.cos();
        let beta = f64::midpoint(1.0, k);
        Self::normalised([beta, -2.0 * beta, beta], [1.0 + alpha, -2.0 * k, 1.0 - alpha])
    }

    fn low_shelf(n: f64, a: f64) -> Self {
        if n >= 1.0 {
            return Self::flat(a * a);
        }
        if n <= 0.0 {
            return Self::PASS;
        }
        let w = PI * n;
        // The shelf slope is 1, so alpha is sin(w) / sqrt(2).
        let alpha = w.sin() * std::f64::consts::FRAC_1_SQRT_2;
        let k = w.cos();
        let k2 = 2.0 * a.sqrt() * alpha;
        let (p, m) = (a + 1.0, a - 1.0);
        Self::normalised(
            [a * (p - m * k + k2), 2.0 * a * (m - p * k), a * (p - m * k - k2)],
            [p + m * k + k2, -2.0 * (m + p * k), p + m * k - k2],
        )
    }

    fn high_shelf(n: f64, a: f64) -> Self {
        if n >= 1.0 {
            return Self::PASS;
        }
        if n <= 0.0 {
            return Self::flat(a * a);
        }
        let w = PI * n;
        let alpha = w.sin() * std::f64::consts::FRAC_1_SQRT_2;
        let k = w.cos();
        let k2 = 2.0 * a.sqrt() * alpha;
        let (p, m) = (a + 1.0, a - 1.0);
        Self::normalised(
            [a * (p + m * k + k2), -2.0 * a * (m + p * k), a * (p + m * k - k2)],
            [p - m * k + k2, 2.0 * (m - p * k), p - m * k - k2],
        )
    }

    /// The magnitude of the frequency response at `hz`, linear.
    #[cfg(test)]
    pub(super) fn magnitude(&self, hz: f64) -> f64 {
        let w = 2.0 * PI * hz / super::smooth::RATE;
        let (s1, c1) = w.sin_cos();
        let (s2, c2) = (2.0 * w).sin_cos();
        let (re_b, im_b) = (self.b0 + self.b1 * c1 + self.b2 * c2, -(self.b1 * s1 + self.b2 * s2));
        let (re_a, im_a) = (1.0 + self.a1 * c1 + self.a2 * c2, -(self.a1 * s1 + self.a2 * s2));
        (re_b.hypot(im_b)) / (re_a.hypot(im_a))
    }
}

/// The last two inputs and outputs of one channel.
#[derive(Debug, Clone, Copy, Default)]
struct History {
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

impl History {
    fn mean(self, other: Self) -> Self {
        Self {
            x1: f64::midpoint(self.x1, other.x1),
            x2: f64::midpoint(self.x2, other.x2),
            y1: f64::midpoint(self.y1, other.y1),
            y2: f64::midpoint(self.y2, other.y2),
        }
    }

    fn flushed(self) -> Self {
        Self {
            x1: flush(self.x1),
            x2: flush(self.x2),
            y1: flush(self.y1),
            y2: flush(self.y2),
        }
    }
}

/// One biquad: an `eq-band` or a `high-pass`.
#[derive(Debug, Clone)]
pub(super) struct Biquad {
    shape: Shape,
    hz: Smooth,
    gain_db: Smooth,
    q: Smooth,
    coefficients: Coefficients,
    history: [History; 2],
    /// Channels of the last run. 0 before the first.
    width: usize,
}

impl Biquad {
    fn new(shape: Shape, hz: f64, gain_db: f64, q: f64) -> Self {
        Self {
            shape,
            hz: Smooth::new(hz),
            gain_db: Smooth::new(gain_db),
            q: Smooth::new(q),
            coefficients: Coefficients::new(shape, hz, gain_db, q),
            history: [History::default(); 2],
            width: 0,
        }
    }

    /// `None` for a filter this Bridge does not know.
    pub(super) fn eq(band: &EqBand) -> Option<Self> {
        let shape = match band.filter {
            EqFilter::Peaking => Shape::Peaking,
            EqFilter::Lowshelf => Shape::LowShelf,
            EqFilter::Highshelf => Shape::HighShelf,
            EqFilter::Notch => Shape::Notch,
            EqFilter::Unknown => return None,
        };
        // Studio sets the gain of a notch to 0.
        let gain = if shape == Shape::Notch {
            0.0
        } else {
            within(band.gain_db, -18.0, 18.0)
        };
        Some(Self::new(
            shape,
            within(band.frequency_hz, 20.0, 20_000.0),
            gain,
            within(band.q, 0.1, 18.0),
        ))
    }

    pub(super) fn high_pass(params: &HighPass) -> Self {
        Self::new(
            Shape::HighPass,
            within(params.frequency_hz, 20.0, 20_000.0),
            0.0,
            within(params.q, 0.1, 10.0),
        )
    }

    pub(super) const fn shape(&self) -> Shape {
        self.shape
    }

    fn update_coefficients(&mut self) {
        self.coefficients = Coefficients::new(self.shape, self.hz.value(), self.gain_db.value(), self.q.value());
    }

    /// The channel count changed: the second channel starts as a copy of the first, or the first
    /// becomes the mean of both.
    fn adapt_width(&mut self, channels: usize) {
        match (self.width, channels) {
            (1, 2) => self.history[1] = self.history[0],
            (2, 1) => self.history[0] = self.history[0].mean(self.history[1]),
            _ => {}
        }
        self.width = channels;
    }

    /// Filters `frames` frames of `channels` interleaved channels in place. Returns `channels`.
    pub(super) fn process(&mut self, buffer: &mut [f32], frames: usize, channels: usize) -> usize {
        self.adapt_width(channels);
        let mut at = 0;
        while at < frames {
            if self.hz.is_moving() || self.gain_db.is_moving() || self.q.is_moving() {
                self.hz.advance(KEEP_32);
                self.gain_db.advance(KEEP_32);
                self.q.advance(KEEP_32);
                self.update_coefficients();
            }
            let end = (at + SEGMENT).min(frames);
            let c = self.coefficients;
            for (channel, state) in self.history.iter_mut().enumerate().take(channels) {
                let mut h = *state;
                for frame in at..end {
                    let sample = &mut buffer[frame * channels + channel];
                    let x = f64::from(*sample);
                    let y = c.b0 * x + c.b1 * h.x1 + c.b2 * h.x2 - c.a1 * h.y1 - c.a2 * h.y2;
                    h = History {
                        x1: x,
                        x2: h.x1,
                        y1: y,
                        y2: h.y1,
                    };
                    *sample = narrow(y);
                }
                *state = h.flushed();
            }
            at = end;
        }
        channels
    }

    /// Copies the running state of the same filter. The parameters glide from the old values.
    pub(super) fn carry_from(&mut self, old: &Self) {
        self.hz.start_at(&old.hz);
        self.gain_db.start_at(&old.gain_db);
        self.q.start_at(&old.q);
        self.update_coefficients();
        self.history = old.history;
        self.width = old.width;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db(coefficients: &Coefficients, hz: f64) -> f64 {
        20.0 * coefficients.magnitude(hz).log10()
    }

    fn check(coefficients: &Coefficients, expected: &[(f64, f64)]) {
        for &(hz, want) in expected {
            let got = db(coefficients, hz);
            assert!((got - want).abs() < 0.001, "{hz} Hz: {got} dB, expected {want}");
        }
    }

    #[test]
    fn high_pass_at_80_hz() {
        let c = Coefficients::new(Shape::HighPass, 80.0, 0.0, 0.707);
        check(&c, &[(20.0, -23.7768), (80.0, 0.7070), (1000.0, 0.0318)]);
    }

    #[test]
    fn peaking_at_1_khz() {
        let c = Coefficients::new(Shape::Peaking, 1000.0, 6.0, 1.0);
        check(&c, &[(500.0, 1.8794), (1000.0, 6.0), (4000.0, 0.4053)]);
    }

    #[test]
    fn low_shelf_at_200_hz() {
        let c = Coefficients::new(Shape::LowShelf, 200.0, 6.0, 1.0);
        check(&c, &[(20.0, 5.9994), (200.0, 3.0), (2000.0, 0.0006)]);
    }

    #[test]
    fn high_shelf_at_8_khz() {
        let c = Coefficients::new(Shape::HighShelf, 8000.0, -6.0, 1.0);
        check(&c, &[(500.0, -0.0001), (8000.0, -3.0), (20_000.0, -5.9963)]);
    }

    #[test]
    fn notch_at_1_khz() {
        let c = Coefficients::new(Shape::Notch, 1000.0, 0.0, 1.0);
        check(&c, &[(500.0, -1.5922)]);
        assert!(db(&c, 1000.0) < -100.0, "{}", db(&c, 1000.0));
    }

    #[test]
    fn shelves_ignore_q() {
        for shape in [Shape::LowShelf, Shape::HighShelf] {
            assert_eq!(
                Coefficients::new(shape, 1000.0, 6.0, 0.1),
                Coefficients::new(shape, 1000.0, 6.0, 18.0)
            );
        }
    }

    #[test]
    fn the_edges_follow_chromium() {
        let a = 10f64.powf(6.0 / 40.0);
        let flat = |gain| Coefficients::flat(gain);
        let at = |shape, hz, q| Coefficients::new(shape, hz, 6.0, q);
        // Frequency 0 and Nyquist.
        assert_eq!(at(Shape::Peaking, 0.0, 1.0), flat(1.0));
        assert_eq!(at(Shape::Peaking, 24_000.0, 1.0), flat(1.0));
        assert_eq!(at(Shape::Peaking, 90_000.0, 1.0), flat(1.0));
        assert_eq!(at(Shape::Notch, 0.0, 1.0), flat(1.0));
        assert_eq!(at(Shape::Notch, 24_000.0, 1.0), flat(1.0));
        assert_eq!(at(Shape::HighPass, 0.0, 1.0), flat(1.0));
        assert_eq!(at(Shape::HighPass, 24_000.0, 1.0), flat(0.0));
        assert_eq!(at(Shape::LowShelf, 0.0, 1.0), flat(1.0));
        assert_eq!(at(Shape::LowShelf, 24_000.0, 1.0), flat(a * a));
        assert_eq!(at(Shape::HighShelf, 0.0, 1.0), flat(a * a));
        assert_eq!(at(Shape::HighShelf, 24_000.0, 1.0), flat(1.0));
        // A Q at or below 0.
        assert_eq!(at(Shape::Peaking, 1000.0, 0.0), flat(a * a));
        assert_eq!(at(Shape::Notch, 1000.0, 0.0), flat(0.0));
        assert_eq!(at(Shape::Notch, 1000.0, -1.0), flat(0.0));
    }

    fn eq(filter: EqFilter, hz: f64, gain_db: f64, q: f64) -> EqBand {
        EqBand {
            filter,
            frequency_hz: hz,
            gain_db,
            q,
        }
    }

    #[test]
    fn an_unknown_filter_makes_no_biquad_and_a_notch_ignores_its_gain() {
        assert!(Biquad::eq(&eq(EqFilter::Unknown, 1000.0, 0.0, 1.0)).is_none());
        let notch = Biquad::eq(&eq(EqFilter::Notch, 1000.0, 12.0, 1.0)).expect("notch");
        assert_eq!(
            notch.coefficients,
            Coefficients::new(Shape::Notch, 1000.0, 0.0, 1.0),
            "no gain in a notch"
        );
    }

    #[test]
    fn the_document_values_are_clamped() {
        let low = Biquad::eq(&eq(EqFilter::Peaking, -5.0, -1e9, f64::NAN)).expect("peaking");
        assert!((low.hz.value() - 20.0).abs() < f64::EPSILON);
        assert!((low.gain_db.value() + 18.0).abs() < f64::EPSILON);
        assert!((low.q.value() - 0.1).abs() < f64::EPSILON);
        let high = Biquad::high_pass(&HighPass {
            frequency_hz: 1e9,
            q: 1e9,
        });
        assert!((high.hz.value() - 20_000.0).abs() < f64::EPSILON);
        assert!((high.q.value() - 10.0).abs() < f64::EPSILON);
    }

    /// The magnitude of the frequency response, from the impulse response by DFT.
    fn measured(biquad: &mut Biquad, hz: f64) -> f64 {
        let mut buffer = vec![0.0_f32; 8192];
        buffer[0] = 1.0;
        biquad.process(&mut buffer, 8192, 1);
        let w = 2.0 * PI * hz / super::super::smooth::RATE;
        let (mut re, mut im) = (0.0, 0.0);
        for (n, sample) in buffer.iter().enumerate() {
            #[expect(clippy::cast_precision_loss, reason = "small index")]
            let angle = w * n as f64;
            re += f64::from(*sample) * angle.cos();
            im -= f64::from(*sample) * angle.sin();
        }
        re.hypot(im)
    }

    #[test]
    fn the_impulse_response_matches_the_magnitude() {
        let band = eq(EqFilter::Peaking, 1000.0, 6.0, 1.0);
        for hz in [100.0, 1000.0, 10_000.0] {
            let mut biquad = Biquad::eq(&band).expect("peaking");
            let got = 20.0 * measured(&mut biquad, hz).log10();
            let want = db(&biquad.coefficients, hz);
            assert!((got - want).abs() < 0.01, "{hz} Hz: {got} against {want}");
        }
    }

    #[test]
    fn a_high_q_filter_rings_out_to_exact_zero() {
        let mut biquad = Biquad::eq(&eq(EqFilter::Peaking, 20.0, 18.0, 18.0)).expect("peaking");
        let mut buffer = vec![0.0_f32; 480];
        let mut phase = 0.0_f64;
        for _ in 0..100 {
            for sample in &mut buffer {
                *sample = narrow(phase.sin() * 0.5);
                phase += 2.0 * PI * 20.0 / 48_000.0;
            }
            biquad.process(&mut buffer, 480, 1);
        }
        for _ in 0..6000 {
            buffer.fill(0.0);
            biquad.process(&mut buffer, 480, 1);
        }
        assert!(buffer.iter().all(|sample| sample.to_bits() == 0), "silence is exact");
    }

    #[test]
    fn the_width_change_copies_or_averages_the_state() {
        let mut biquad = Biquad::eq(&eq(EqFilter::Peaking, 100.0, 12.0, 4.0)).expect("peaking");
        let mut mono: Vec<f32> = (0..480).map(|n| narrow((f64::from(n) * 0.05).sin() * 0.3)).collect();
        biquad.process(&mut mono, 480, 1);
        let before = biquad.history[0];
        let mut stereo = vec![0.0_f32; 960];
        biquad.process(&mut stereo, 480, 2);
        assert!(
            stereo
                .as_chunks::<2>()
                .0
                .iter()
                .all(|frame| frame[0].to_bits() == frame[1].to_bits())
        );
        assert!(before.y1.abs() > 1e-6);
    }

    #[test]
    fn carry_continues_from_the_old_state_and_glides_to_the_new_target() {
        let mut old = Biquad::eq(&eq(EqFilter::Peaking, 1000.0, 6.0, 1.0)).expect("peaking");
        let mut buffer = vec![0.5_f32; 480];
        old.process(&mut buffer, 480, 1);
        let mut new = Biquad::eq(&eq(EqFilter::Peaking, 2000.0, 6.0, 1.0)).expect("peaking");
        new.carry_from(&old);
        assert!(new.hz.is_moving());
        assert!((new.hz.value() - 1000.0).abs() < f64::EPSILON);
        assert_eq!(new.coefficients, old.coefficients);
        let mut next = vec![0.5_f32; 480];
        new.process(&mut next, 480, 1);
        assert!(new.hz.value() > 1000.0 && new.hz.value() < 2000.0);
    }
}
