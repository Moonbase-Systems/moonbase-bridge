// Ported from Chromium: third_party/blink/renderer/platform/audio/dynamics_compressor.cc
//
// Copyright (C) 2011 Google Inc. All rights reserved.
//
// Redistribution and use in source and binary forms, with or without
// modification, are permitted provided that the following conditions
// are met:
//
// 1.  Redistributions of source code must retain the above copyright
//     notice, this list of conditions and the following disclaimer.
// 2.  Redistributions in binary form must reproduce the above copyright
//     notice, this list of conditions and the following disclaimer in the
//     documentation and/or other materials provided with the distribution.
// 3.  Neither the name of Apple Computer, Inc. ("Apple") nor the names of
//     its contributors may be used to endorse or promote products derived
//     from this software without specific prior written permission.
//
// THIS SOFTWARE IS PROVIDED BY APPLE AND ITS CONTRIBUTORS "AS IS" AND ANY
// EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED
// WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
// DISCLAIMED. IN NO EVENT SHALL APPLE OR ITS CONTRIBUTORS BE LIABLE FOR ANY
// DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES
// (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES;
// LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND
// ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
// (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF
// THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

//! The compressor of Chrome's `DynamicsCompressorNode`, followed by Studio's make-up gain.
//!
//! Chromium delays the signal by 6 ms, measures the level of the undelayed signal through a
//! saturating curve (threshold, soft knee, ratio), and steers a gain to it with an attack that
//! depends on how far the gain has to fall and a release that depends on how far it has fallen.
//! The numbers and the order of the arithmetic are Chromium's, in f32. Only `exp`, the `sin` of the
//! gain warp and the `x * 1.001` step of the knee search are computed in f64 and rounded.
//!
//! Chrome's compressor always outputs two channels, so a mono input leaves as stereo.

#![expect(
    clippy::many_single_char_names,
    clippy::unreadable_literal,
    clippy::excessive_precision,
    clippy::float_cmp,
    reason = "the names, coefficients and exact comparisons are those of Chromium's dynamics compressor"
)]

use std::f32::consts::{FRAC_PI_2, PI};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use bridge_project::Compressor as CompressorParams;

use super::smooth::{KEEP_1, KEEP_128, RATE, Smooth, flush, narrow, within};

/// Frames of the pre-delay: 6 ms.
pub(super) const PRE_DELAY: usize = 288;
/// Frames of the delay line.
const RING: usize = 1024;
const MASK: usize = RING - 1;
/// Frames the gain is steered for in one go.
const DIVISION: usize = 32;
/// Divisions in Chrome's render quantum of 128 frames.
const DIVISIONS_PER_QUANTUM: usize = 4;
/// Frames of the release of the level detector: 2.5 ms.
const SAT_RELEASE_FRAMES: f32 = 120.0;
/// Seconds the reduction meter takes to release.
const METERING_RELEASE: f64 = 0.325;
const ZONES: [f32; 4] = [0.09, 0.16, 0.42, 0.98];

/// The reduction of one compressor, shared with whoever reads it. The mixer only stores an atomic.
#[derive(Debug, Clone, Default)]
pub(crate) struct ReductionCell(Arc<AtomicU32>);

impl ReductionCell {
    /// Stores `db`, the gain reduction, 0 or less.
    pub(crate) fn store(&self, db: f32) {
        self.0.store(db.to_bits(), Ordering::Relaxed);
    }

    pub(crate) fn load(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
}

/// Moves mono samples to both sides of a stereo buffer, back to front.
pub(super) fn upmix(buffer: &mut [f32], frames: usize) {
    for frame in (0..frames).rev() {
        let sample = buffer[frame];
        buffer[frame * 2] = sample;
        buffer[frame * 2 + 1] = sample;
    }
}

fn db(linear: f32) -> f32 {
    if linear > 0.0 { 20.0 * linear.log10() } else { -1000.0 }
}

fn lin(db: f32) -> f32 {
    10f32.powf(0.05 * db)
}

/// The static curve: linear up to the threshold, then a soft knee, then the ratio.
#[derive(Debug, Clone, Copy)]
struct Curve {
    slope: f32,
    threshold: f32,
    k: f32,
    knee_end_db: f32,
    knee_end: f32,
    knee_out_db: f32,
    /// The gain that brings full scale back to full scale, to the power 0.6.
    post_gain: f32,
}

impl Curve {
    fn knee(threshold: f32, x: f32, k: f32) -> f32 {
        if x < threshold {
            return x;
        }
        threshold + (1.0 - narrow(f64::from(-k * (x - threshold)).exp())) / k
    }

    /// The `k` that gives the knee the slope of the ratio at its end.
    fn k_at_slope(threshold: f32, threshold_db: f32, knee_db: f32, slope: f32) -> f32 {
        let x = lin(threshold_db + knee_db);
        let x2 = narrow(f64::from(x) * 1.001);
        let (mut min, mut max) = (0.1_f32, 10_000.0_f32);
        let (mut k, mut s) = (5.0_f32, 1.0_f32);
        for _ in 0..15 {
            if x >= threshold {
                s = (db(Self::knee(threshold, x2, k)) - db(Self::knee(threshold, x, k)))
                    / (db(x2) - (threshold_db + knee_db));
            }
            if s < slope {
                max = k;
            } else {
                min = k;
            }
            k = (min * max).sqrt();
        }
        k
    }

    fn new(threshold_db: f32, knee_db: f32, ratio: f32) -> Self {
        let slope = 1.0 / ratio;
        let threshold = lin(threshold_db);
        let k = Self::k_at_slope(threshold, threshold_db, knee_db, slope);
        let knee_end_db = threshold_db + knee_db;
        let knee_end = lin(knee_end_db);
        let knee_out_db = db(Self::knee(threshold, knee_end, k));
        let mut curve = Self {
            slope,
            threshold,
            k,
            knee_end_db,
            knee_end,
            knee_out_db,
            post_gain: 1.0,
        };
        curve.post_gain = (1.0 / curve.saturate(1.0)).powf(0.6);
        curve
    }

    fn saturate(&self, x: f32) -> f32 {
        if x < self.knee_end {
            Self::knee(self.threshold, x, self.k)
        } else {
            lin(self.knee_out_db + self.slope * (db(x) - self.knee_end_db))
        }
    }
}

/// The state that carries over from one graph to the next.
#[derive(Debug)]
struct Run {
    detector: f32,
    gain: f32,
    /// The reduction meter, in dB.
    meter: f32,
    max_attack_diff: f32,
    ring: Box<[[f32; 2]; RING]>,
    /// Index of the newest frame.
    write: usize,
    /// Divisions left in the current render quantum. 0: the next one starts a quantum.
    divisions_left: usize,
    attack_frames: f32,
    /// The release polynomial: `a + b x + c x² + d x³ + e x⁴` frames.
    release: [f32; 5],
    curve: Curve,
    /// Threshold, knee and ratio the curve was made for, as bits.
    curve_key: [u32; 3],
}

impl Run {
    /// `clone_from` without the allocation: the ring is copied in place.
    fn copy_from(&mut self, old: &Self) {
        self.detector = old.detector;
        self.gain = old.gain;
        self.meter = old.meter;
        self.max_attack_diff = old.max_attack_diff;
        self.ring.copy_from_slice(&old.ring[..]);
        self.write = old.write;
        self.divisions_left = old.divisions_left;
        self.attack_frames = old.attack_frames;
        self.release = old.release;
        self.curve = old.curve;
        self.curve_key = old.curve_key;
    }
}

#[derive(Debug)]
pub(super) struct Compressor {
    threshold_db: Smooth,
    knee_db: Smooth,
    ratio: Smooth,
    attack_s: Smooth,
    release_s: Smooth,
    /// Linear make-up gain, which Studio sets with a `GainNode` after the compressor.
    makeup: Smooth,
    meter_k: f32,
    run: Run,
    reduction: ReductionCell,
}

impl Compressor {
    pub(super) fn new(params: &CompressorParams) -> Self {
        let threshold_db = within(params.threshold_db, -100.0, 0.0);
        let knee_db = within(params.knee_db, 0.0, 40.0);
        let ratio = within(params.ratio, 1.0, 20.0);
        let key = [
            narrow(threshold_db).to_bits(),
            narrow(knee_db).to_bits(),
            narrow(ratio).to_bits(),
        ];
        let mut compressor = Self {
            threshold_db: Smooth::new(threshold_db),
            knee_db: Smooth::new(knee_db),
            ratio: Smooth::new(ratio),
            attack_s: Smooth::new(within(params.attack_ms, 0.0, 1000.0) / 1000.0),
            release_s: Smooth::new(within(params.release_ms, 0.0, 1000.0) / 1000.0),
            makeup: Smooth::new(10f64.powf(within(params.makeup_db, -12.0, 24.0) / 20.0)),
            meter_k: narrow(1.0 - (-1.0 / (RATE * METERING_RELEASE)).exp()),
            run: Run {
                detector: 0.0,
                gain: 1.0,
                meter: 1.0,
                max_attack_diff: -1.0,
                ring: Box::new([[0.0; 2]; RING]),
                write: 0,
                divisions_left: 0,
                attack_frames: 0.0,
                release: [0.0; 5],
                curve: Curve::new(narrow(threshold_db), narrow(knee_db), narrow(ratio)),
                curve_key: key,
            },
            reduction: ReductionCell::default(),
        };
        compressor.start_quantum();
        // `start_quantum` runs again when the first division begins, with nothing moving.
        compressor
    }

    /// The cell the reduction in dB is stored in after every block.
    pub(super) fn reduction(&self) -> &ReductionCell {
        &self.reduction
    }

    fn moving(&self) -> bool {
        [
            &self.threshold_db,
            &self.knee_db,
            &self.ratio,
            &self.attack_s,
            &self.release_s,
        ]
        .iter()
        .any(|smooth| smooth.is_moving())
    }

    /// What Chrome reads and computes once per render quantum.
    fn start_quantum(&mut self) {
        if self.moving() {
            for smooth in [
                &mut self.threshold_db,
                &mut self.knee_db,
                &mut self.ratio,
                &mut self.attack_s,
                &mut self.release_s,
            ] {
                smooth.advance(KEEP_128);
            }
        }
        let threshold_db = narrow(self.threshold_db.value());
        let knee_db = narrow(self.knee_db.value());
        let ratio = narrow(self.ratio.value());
        let key = [threshold_db.to_bits(), knee_db.to_bits(), ratio.to_bits()];
        if key != self.run.curve_key {
            self.run.curve = Curve::new(threshold_db, knee_db, ratio);
            self.run.curve_key = key;
        }
        let sample_rate = narrow(RATE);
        self.run.attack_frames = narrow(self.attack_s.value()).max(0.001) * sample_rate;
        let release_frames = sample_rate * narrow(self.release_s.value());
        let [y1, y2, y3, y4] = ZONES.map(|zone| release_frames * zone);
        self.run.release = [
            0.9999999999999998 * y1 + 1.8432219684323923e-16 * y2 - 1.9373394351676423e-16 * y3
                + 8.824516011816245e-18 * y4,
            -1.5788320352845888 * y1 + 2.3305837032074286 * y2 - 0.9141194204840429 * y3 + 0.1623677525612032 * y4,
            0.5334142869106424 * y1 - 1.272736789213631 * y2 + 0.9258856042207512 * y3 - 0.18656310191776226 * y4,
            0.08783463138207234 * y1 - 0.1694162967925622 * y2 + 0.08588057951595272 * y3 - 0.00429891410546283 * y4,
            -0.042416883008123074 * y1 + 0.1115693827987602 * y2 - 0.09764676325265872 * y3 + 0.028494263462021576 * y4,
        ];
    }

    /// Steers the gain for one division of 32 frames. `frames` holds them as stereo.
    fn division(&mut self, frames: &mut [f32]) {
        let run = &mut self.run;
        if !run.detector.is_finite() {
            run.detector = 1.0;
        }
        let desired = run.detector.asin() / (0.5 * PI);
        let releasing = desired > run.gain;
        let mut diff = if desired == 0.0 {
            if releasing { -1.0 } else { 1.0 }
        } else {
            db(run.gain / desired)
        };
        let rate = if releasing {
            run.max_attack_diff = -1.0;
            if !diff.is_finite() {
                diff = -1.0;
            }
            let x = 0.25 * (diff.clamp(-12.0, 0.0) + 12.0);
            let [a, b, c, d, e] = run.release;
            let x2 = x * x;
            let frames = a + b * x + c * x2 + d * x2 * x + e * x2 * x2;
            lin(5.0 / frames)
        } else {
            if !diff.is_finite() {
                diff = 1.0;
            }
            if run.max_attack_diff == -1.0 || run.max_attack_diff < diff {
                run.max_attack_diff = diff;
            }
            1.0 - (0.25 / run.max_attack_diff.max(0.5)).powf(1.0 / run.attack_frames)
        };
        let curve = run.curve;
        for frame in frames.as_chunks_mut::<2>().0 {
            run.write = (run.write + 1) & MASK;
            run.ring[run.write] = *frame;
            let peak = frame[0].abs().max(frame[1].abs());
            let attenuation = if peak <= 0.0001 {
                1.0
            } else {
                curve.saturate(peak) / peak
            };
            let sat_rate = lin(f32::max(2.0, -db(attenuation)) / SAT_RELEASE_FRAMES) - 1.0;
            let follow = if attenuation > run.detector { sat_rate } else { 1.0 };
            run.detector += (attenuation - run.detector) * follow;
            run.detector = run.detector.min(1.0);
            if rate < 1.0 {
                run.gain += (desired - run.gain) * rate;
            } else {
                run.gain = (run.gain * rate).min(1.0);
            }
            let warped = narrow((f64::from(FRAC_PI_2) * f64::from(run.gain)).sin());
            let real = db(warped);
            if real < run.meter {
                run.meter = real;
            } else {
                run.meter += (real - run.meter) * self.meter_k;
            }
            if self.makeup.is_moving() {
                self.makeup.advance(KEEP_1);
            }
            let makeup = narrow(self.makeup.value());
            let delayed = run.ring[run.write.wrapping_sub(PRE_DELAY) & MASK];
            let total = curve.post_gain * warped;
            frame[0] = delayed[0] * total * makeup;
            frame[1] = delayed[1] * total * makeup;
        }
        // Chromium's gain can stick at 0, because the release multiplies it. Keep it above zero.
        // Chromium has no such floor; it is the one difference of this port.
        run.gain = narrow(flush(f64::from(run.gain))).max(1e-9);
        run.detector = narrow(flush(f64::from(run.detector)));
    }

    /// Compresses `frames` frames of `channels` interleaved channels in place. A mono buffer must
    /// have room for twice the frames, and is stereo afterwards. Returns 2.
    pub(super) fn process(&mut self, buffer: &mut [f32], frames: usize, channels: usize) -> usize {
        if channels == 1 {
            upmix(buffer, frames);
        }
        let mut at = 0;
        while at < frames {
            if self.run.divisions_left == 0 {
                self.start_quantum();
                self.run.divisions_left = DIVISIONS_PER_QUANTUM;
            }
            self.run.divisions_left -= 1;
            let end = (at + DIVISION).min(frames);
            self.division(&mut buffer[at * 2..end * 2]);
            at = end;
        }
        self.reduction.store(self.run.meter.min(0.0));
        2
    }

    /// Copies the running state of the same compressor. The parameters glide from the old values.
    pub(super) fn carry_from(&mut self, old: &Self) {
        self.threshold_db.start_at(&old.threshold_db);
        self.knee_db.start_at(&old.knee_db);
        self.ratio.start_at(&old.ratio);
        self.attack_s.start_at(&old.attack_s);
        self.release_s.start_at(&old.release_s);
        self.makeup.start_at(&old.makeup);
        self.run.copy_from(&old.run);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(threshold_db: f64, knee_db: f64, ratio: f64, attack_ms: f64, release_ms: f64) -> CompressorParams {
        CompressorParams {
            threshold_db,
            knee_db,
            ratio,
            attack_ms,
            release_ms,
            makeup_db: 0.0,
        }
    }

    /// A 1 kHz sine at -40 dBFS for 0.5 s, -6 for 0.5 s, -40 for 0.5 s, through the compressor
    /// in blocks of 480 frames. Returns the stereo output and the meter at each block's end.
    fn run_steps(compressor: &mut Compressor) -> (Vec<f32>, Vec<f32>) {
        let mut out = Vec::new();
        let mut meters = Vec::new();
        for block in 0..150 {
            let mut buffer = vec![0.0_f32; 960];
            for (frame, sample) in buffer.iter_mut().enumerate().take(480) {
                let n = block * 480 + frame;
                let db = if (24_000..48_000).contains(&n) { -6.0 } else { -40.0 };
                let amplitude = 10f64.powf(db / 20.0);
                #[expect(clippy::cast_precision_loss, reason = "small index")]
                let phase = 2.0 * std::f64::consts::PI * 1000.0 * n as f64 / 48_000.0;
                *sample = narrow(amplitude * phase.sin());
            }
            compressor.process(&mut buffer, 480, 1);
            out.extend_from_slice(&buffer);
            meters.push(compressor.reduction().load());
        }
        (out, meters)
    }

    fn rms_db(output: &[f32], from: usize, to: usize) -> f64 {
        let sum: f64 = (from..to).map(|frame| f64::from(output[frame * 2]).powi(2)).sum();
        #[expect(clippy::cast_precision_loss, reason = "small count")]
        let mean = sum / (to - from) as f64;
        10.0 * mean.log10()
    }

    #[test]
    fn the_release_polynomial_hits_its_zones() {
        let mut compressor = Compressor::new(&params(-18.0, 12.0, 3.0, 10.0, 1000.0));
        compressor.start_quantum();
        let [a, b, c, d, e] = compressor.run.release;
        let at = |x: f32| a + b * x + c * x * x + d * x * x * x + e * x * x * x * x;
        for (x, zone) in ZONES.iter().enumerate() {
            #[expect(clippy::cast_precision_loss, reason = "0 to 3")]
            let x = x as f32;
            assert!((at(x) / 48_000.0 - zone).abs() < 1e-4, "{x}: {}", at(x) / 48_000.0);
        }
    }

    #[test]
    fn the_first_288_frames_are_silent_and_mono_comes_out_stereo() {
        let mut compressor = Compressor::new(&params(-18.0, 12.0, 3.0, 10.0, 120.0));
        let mut buffer = vec![0.0_f32; 960];
        buffer[..480].fill(0.3);
        assert_eq!(compressor.process(&mut buffer, 480, 1), 2);
        assert!(buffer[..288 * 2].iter().all(|sample| sample.to_bits() == 0));
        assert!(buffer[288 * 2] > 0.0);
        assert!(
            buffer
                .as_chunks::<2>()
                .0
                .iter()
                .all(|frame| frame[0].to_bits() == frame[1].to_bits())
        );
    }

    /// RMS in dBFS at 0.45-0.5 s, 0.51-0.52 s, 0.95-1.0 s, 1.01-1.02 s and 1.45-1.5 s, the make-up
    /// of the curve, and the meter at 1.0 s. They come from a model of the algorithm; the golden
    /// test compares with Chrome itself.
    #[test]
    fn the_levels_follow_the_model_of_the_algorithm() {
        let cases = [
            (
                params(-18.0, 12.0, 3.0, 10.0, 120.0),
                4.804,
                [-38.206, -8.033, -8.101, -41.310, -38.206],
                -3.905,
            ),
            (
                params(-30.0, 0.0, 20.0, 0.0, 50.0),
                17.100,
                [-25.910, -14.304, -14.308, -35.239, -25.910],
                -22.480,
            ),
            (
                params(-40.0, 40.0, 4.0, 50.0, 500.0),
                4.831,
                [-38.179, -5.673, -8.477, -42.248, -38.179],
                -4.301,
            ),
            (
                params(-24.0, 30.0, 12.0, 3.0, 250.0),
                3.661,
                [-39.350, -8.213, -8.211, -41.881, -39.350],
                -3.038,
            ),
        ];
        for (index, (setting, makeup, levels, meter)) in cases.into_iter().enumerate() {
            let mut compressor = Compressor::new(&setting);
            let post = 20.0 * f64::from(compressor.run.curve.post_gain).log10();
            assert!((post - makeup).abs() < 0.01, "case {index}: make-up {post}");
            let (output, meters) = run_steps(&mut compressor);
            let windows = [
                (21_600, 24_000),
                (24_480, 24_960),
                (45_600, 48_000),
                (48_480, 48_960),
                (69_600, 72_000),
            ];
            for ((from, to), want) in windows.into_iter().zip(levels) {
                let got = rms_db(&output, from, to);
                assert!(
                    (got - want).abs() < 0.05,
                    "case {index} {from}-{to}: {got} against {want}"
                );
            }
            let got = f64::from(meters[99]);
            assert!((got - meter).abs() < 0.05, "case {index}: meter {got} against {meter}");
        }
    }

    #[test]
    fn with_ratio_1_at_0_db_the_signal_passes_at_full_level() {
        let mut compressor = Compressor::new(&params(0.0, 0.0, 1.0, 10.0, 120.0));
        let mut buffer = vec![0.0_f32; 960];
        for _ in 0..100 {
            buffer[..480].fill(0.5);
            compressor.process(&mut buffer, 480, 1);
        }
        for sample in &buffer {
            assert!((sample - 0.5).abs() < 1e-3, "{sample}");
        }
    }

    #[test]
    fn a_rebuild_with_carry_every_block_equals_no_rebuild() {
        let setting = params(-30.0, 6.0, 4.0, 5.0, 100.0);
        let mut rebuilt = Compressor::new(&setting);
        let mut straight = Compressor::new(&setting);
        let signal: Vec<f32> = (0..480 * 40)
            .map(|n| narrow(0.4 * (f64::from(n) * 0.13).sin()))
            .collect();
        for block in signal.chunks(480) {
            let mut next = Compressor::new(&setting);
            next.carry_from(&rebuilt);
            rebuilt = next;
            let mut a = vec![0.0_f32; 960];
            a[..480].copy_from_slice(block);
            let mut b = a.clone();
            rebuilt.process(&mut a, 480, 1);
            straight.process(&mut b, 480, 1);
            assert_eq!(
                a.iter().map(|x| x.to_bits()).collect::<Vec<_>>(),
                b.iter().map(|x| x.to_bits()).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn the_limits_hold_for_out_of_range_values() {
        for setting in [
            CompressorParams {
                threshold_db: -1e9,
                knee_db: -5.0,
                ratio: 0.0,
                attack_ms: -1.0,
                release_ms: 0.0,
                makeup_db: 1e9,
            },
            CompressorParams {
                threshold_db: f64::NAN,
                knee_db: 1e9,
                ratio: 1e9,
                attack_ms: 1e9,
                release_ms: 1e9,
                makeup_db: -1e9,
            },
        ] {
            let mut compressor = Compressor::new(&setting);
            let mut buffer = vec![0.0_f32; 960];
            for block in 0..200 {
                for (n, sample) in buffer[..480].iter_mut().enumerate() {
                    *sample = if (block / 50) % 2 == 0 && n % 20 < 10 { 1.0 } else { 0.0 };
                }
                compressor.process(&mut buffer, 480, 1);
                assert!(buffer.iter().all(|sample| sample.is_finite()), "block {block}");
            }
            assert!(compressor.reduction().load().is_finite());
        }
    }

    #[test]
    fn the_reduction_cell_shares_its_value() {
        let cell = ReductionCell::default();
        let other = cell.clone();
        cell.store(-4.5);
        assert!((other.load() + 4.5).abs() < f32::EPSILON);
    }
}
