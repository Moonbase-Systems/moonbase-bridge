//! 48 kHz to 16 kHz for the microphone sound of a director plugin: a windowed-sinc low pass of
//! 121 taps, computed only at every third sample. It runs on the thread of the request that asks
//! for the sound, never on the mixer's: one second of one microphone is 2 million multiplications.

use std::f64::consts::PI;
use std::sync::OnceLock;

/// Taps on each side of the middle one. The filter is symmetric, so it delays nothing: sample `k`
/// at 16 kHz is the moment of sample `3 k` at 48 kHz.
pub(crate) const HALF_TAPS: usize = 60;
const TAPS: usize = 2 * HALF_TAPS + 1;
/// Middle of the transition band. The band runs from about 6.4 to 8 kHz: what would fold back
/// below 6 kHz is down by 60 dB.
const CUTOFF_HZ: f64 = 7_200.0;
/// Shape of the Kaiser window: about 60 dB in the stop band.
const BETA: f64 = 6.0;

/// The modified Bessel function of the first kind, order 0.
fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    for k in 1..40 {
        let half = x / (2.0 * f64::from(k));
        term *= half * half;
        sum += term;
    }
    sum
}

fn taps() -> &'static [f32; TAPS] {
    static TAPS_ONCE: OnceLock<[f32; TAPS]> = OnceLock::new();
    TAPS_ONCE.get_or_init(|| {
        let mut raw = [0.0_f64; TAPS];
        #[expect(clippy::cast_precision_loss, reason = "at most 121")]
        for (index, tap) in raw.iter_mut().enumerate() {
            let n = index as f64 - HALF_TAPS as f64;
            let turns = 2.0 * CUTOFF_HZ / 48_000.0;
            let sinc = if index == HALF_TAPS {
                turns
            } else {
                (PI * turns * n).sin() / (PI * n)
            };
            let r = n / HALF_TAPS as f64;
            *tap = sinc * bessel_i0(BETA * (1.0 - r * r).max(0.0).sqrt()) / bessel_i0(BETA);
        }
        let sum: f64 = raw.iter().sum();
        #[expect(clippy::cast_possible_truncation, reason = "taps are below 1")]
        let normalized = raw.map(|tap| (tap / sum) as f32);
        normalized
    })
}

/// Every third sample of `input`, filtered. `input` starts `HALF_TAPS` samples before the first
/// output's moment and ends `HALF_TAPS` after the last one's.
pub(crate) fn decimate_by_3(input: &[i16]) -> Vec<i16> {
    let taps = taps();
    input
        .windows(TAPS)
        .step_by(3)
        .map(|window| {
            let sum: f32 = window
                .iter()
                .zip(taps)
                .map(|(&sample, &tap)| f32::from(sample) * tap)
                .sum();
            #[expect(clippy::cast_possible_truncation, reason = "clamped to the range of i16")]
            let sample = sum.round().clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
            sample
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Level in dB of a tone of `hz` after the filter, against the level before it.
    fn gain_db(hz: f64) -> f64 {
        #[expect(clippy::cast_possible_truncation, reason = "a test signal inside i16")]
        let input: Vec<i16> = (0..48_000)
            .map(|n| (20_000.0 * (2.0 * PI * hz * f64::from(n) / 48_000.0).sin()).round() as i16)
            .collect();
        let rms = |samples: &[i16]| {
            #[expect(clippy::cast_precision_loss, reason = "a few thousand samples")]
            let count = samples.len() as f64;
            (samples.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / count).sqrt()
        };
        let output = decimate_by_3(&input);
        20.0 * (rms(&output) / rms(&input)).log10()
    }

    #[test]
    fn speech_keeps_its_level() {
        for hz in [100.0, 1_000.0, 3_000.0, 6_000.0] {
            let gain = gain_db(hz);
            assert!(gain.abs() < 0.1, "{hz} Hz: {gain} dB");
        }
    }

    #[test]
    fn what_would_fold_back_is_gone() {
        for hz in [8_500.0, 10_000.0, 14_000.0, 22_000.0] {
            let gain = gain_db(hz);
            assert!(gain < -40.0, "{hz} Hz: {gain} dB");
        }
    }

    #[test]
    fn an_output_is_at_the_moment_of_its_input() {
        let mut input = vec![0_i16; 3 * 100 + 2 * HALF_TAPS];
        // The moment of output 50.
        input[HALF_TAPS + 150] = 30_000;
        let output = decimate_by_3(&input);
        let loudest = output
            .iter()
            .enumerate()
            .max_by_key(|(_, s)| s.unsigned_abs())
            .map(|(i, _)| i);
        assert_eq!(loudest, Some(50));
    }
}
