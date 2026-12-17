//! Effect chains: the inserts of a channel or of the master bus, in the order of the document.
//!
//! A chain is built off the mixer thread from the plan ([`build_chain`]). At a graph swap the new
//! chain copies the running state of every effect that is still there ([`EffectChain::carry_from`])
//! and its parameters glide from the old values. When the list itself changes, the old chain keeps
//! running next to the new one for 20 ms, and the two are crossfaded, as Studio does.
//!
//! Nothing here allocates, locks or logs once a chain is built.

mod biquad;
mod compressor;
mod gate;
#[cfg(test)]
mod goldens;
mod limiter;
mod smooth;

use std::fmt;

use bridge_project::EffectId;

use self::biquad::{Biquad, Shape};
use self::compressor::{Compressor, upmix};
use self::gate::Gate;
use self::limiter::Limiter;
use crate::block::{BLOCK_FRAMES, CHANNELS};
use crate::plan::{EffectParams, EffectPlan};

pub(crate) use self::compressor::ReductionCell;

/// Frames that `effects` delay the signal by: what a sound needs to come out of the chain, so
/// that a channel without such effects can be delayed to match. Only the compressor's pre-delay
/// and the limiter's lookahead are delays. A filter has a phase but no delay, and the gate
/// acts on the signal as it is. The plan holds enabled effects only, so a disabled one adds
/// nothing. A test measures each with an impulse.
pub(crate) fn latency_frames(effects: &[EffectPlan]) -> usize {
    effects
        .iter()
        .map(|effect| match &effect.params {
            EffectParams::Compressor(_) => compressor::PRE_DELAY,
            EffectParams::Limiter(params) => limiter::lookahead_frames(params),
            EffectParams::EqBand(_) | EffectParams::HighPass(_) | EffectParams::NoiseGate(_) => 0,
        })
        .sum()
}

/// Frames of the crossfade when the list of effects changes: 20 ms, Studio's `EFFECT_CROSSFADE_MS`.
const FADE_FRAMES: usize = 960;
/// A sample beyond this is not audio. It is clamped, so one wild sample cannot poison a filter.
const SANE: f32 = 1e6;

/// What an effect does. Two effects with the same id and kind keep their state across a rebuild.
/// A filter whose shape changed is another kind: Studio switches the type of a live node, and
/// Bridge crossfades instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Filter(Shape),
    Gate,
    Limiter,
    Compressor,
}

enum Unit {
    Biquad(Biquad),
    Gate(Gate),
    Limiter(Limiter),
    Compressor(Box<Compressor>),
}

impl Unit {
    fn from_params(params: &EffectParams) -> Option<Self> {
        Some(match params {
            EffectParams::EqBand(band) => Self::Biquad(Biquad::eq(band)?),
            EffectParams::HighPass(params) => Self::Biquad(Biquad::high_pass(params)),
            EffectParams::Compressor(params) => Self::Compressor(Box::new(Compressor::new(params))),
            EffectParams::NoiseGate(params) => Self::Gate(Gate::new(params)),
            EffectParams::Limiter(params) => Self::Limiter(Limiter::new(params)),
        })
    }

    const fn kind(&self) -> Kind {
        match self {
            Self::Biquad(biquad) => Kind::Filter(biquad.shape()),
            Self::Gate(_) => Kind::Gate,
            Self::Limiter(_) => Kind::Limiter,
            Self::Compressor(_) => Kind::Compressor,
        }
    }

    /// Returns the width of the result.
    fn process(&mut self, buffer: &mut [f32], frames: usize, channels: usize) -> usize {
        match self {
            Self::Biquad(unit) => unit.process(buffer, frames, channels),
            Self::Gate(unit) => unit.process(buffer, frames, channels),
            Self::Limiter(unit) => unit.process(buffer, frames, channels),
            Self::Compressor(unit) => unit.process(buffer, frames, channels),
        }
    }

    fn carry_from(&mut self, old: &Self) {
        match (self, old) {
            (Self::Biquad(new), Self::Biquad(old)) => new.carry_from(old),
            (Self::Gate(new), Self::Gate(old)) => new.carry_from(old),
            (Self::Limiter(new), Self::Limiter(old)) => new.carry_from(old),
            (Self::Compressor(new), Self::Compressor(old)) => new.carry_from(old),
            _ => {}
        }
    }
}

struct Slot {
    id: EffectId,
    unit: Unit,
}

impl Slot {
    fn is_like(&self, other: &Self) -> bool {
        self.id == other.id && self.unit.kind() == other.unit.kind()
    }
}

/// The same effects in the same order: no crossfade is needed between them.
fn same_chain(new: &[Slot], old: &[Slot]) -> bool {
    new.len() == old.len() && new.iter().zip(old).all(|(new, old)| new.is_like(old))
}

/// Copies the running state of every effect of `old` into the one of `new` that is like it.
fn copy_states(new: &mut [Slot], old: &[Slot]) {
    for slot in new {
        if let Some(before) = old.iter().find(|before| slot.is_like(before)) {
            slot.unit.carry_from(&before.unit);
        }
    }
}

/// Runs `chain` over `BLOCK_FRAMES` frames. Returns the width of the result.
fn run(chain: &mut [Slot], buffer: &mut [f32], channels: usize) -> usize {
    chain
        .iter_mut()
        .fold(channels, |width, slot| slot.unit.process(buffer, BLOCK_FRAMES, width))
}

/// The inserts of one strip, in order.
pub(crate) struct EffectChain {
    live: Vec<Slot>,
    /// The chain that fades out, while `fade_left > 0`.
    retiring: Vec<Slot>,
    /// Frames of the crossfade that are left.
    fade_left: usize,
    /// The retiring chain's copy of the block during a crossfade.
    scratch: Vec<f32>,
}

impl fmt::Debug for EffectChain {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EffectChain")
            .field("effects", &self.live.len())
            .field("retiring", &self.retiring.len())
            .field("fade_left", &self.fade_left)
            .finish_non_exhaustive()
    }
}

/// The chain for `effects`, in the plan's order. Runs off the mixer thread.
pub(crate) fn build_chain(effects: &[EffectPlan]) -> EffectChain {
    EffectChain {
        live: effects
            .iter()
            .filter_map(|effect| {
                Some(Slot {
                    id: effect.id.clone(),
                    unit: Unit::from_params(&effect.params)?,
                })
            })
            .collect(),
        retiring: Vec::new(),
        fade_left: 0,
        scratch: vec![0.0; BLOCK_FRAMES * CHANNELS],
    }
}

impl EffectChain {
    /// Processes one block in place. `buffer` is `BLOCK_FRAMES * 2` long, and its first
    /// `BLOCK_FRAMES * channels` samples are the signal. Returns the width of the result: a
    /// compressor makes a mono signal stereo, as Chrome's does.
    pub(crate) fn process(&mut self, buffer: &mut [f32], channels: usize) -> usize {
        if self.live.is_empty() && self.fade_left == 0 {
            return channels;
        }
        for sample in &mut buffer[..BLOCK_FRAMES * channels] {
            *sample = if sample.is_finite() {
                sample.clamp(-SANE, SANE)
            } else {
                0.0
            };
        }
        if self.fade_left == 0 {
            return run(&mut self.live, buffer, channels);
        }
        let used = BLOCK_FRAMES * channels;
        self.scratch[..used].copy_from_slice(&buffer[..used]);
        let old_width = run(&mut self.retiring, &mut self.scratch, channels);
        let new_width = run(&mut self.live, buffer, channels);
        let width = old_width.max(new_width);
        if old_width < width {
            upmix(&mut self.scratch, BLOCK_FRAMES);
        }
        if new_width < width {
            upmix(buffer, BLOCK_FRAMES);
        }
        let done = FADE_FRAMES - self.fade_left;
        let frames = buffer.chunks_exact_mut(width).zip(self.scratch.chunks_exact(width));
        for (index, (new, old)) in frames.take(BLOCK_FRAMES).enumerate() {
            #[expect(clippy::cast_precision_loss, reason = "at most 960")]
            let t = (done + index + 1) as f32 / FADE_FRAMES as f32;
            for (new, old) in new.iter_mut().zip(old) {
                *new = *old * (1.0 - t) + *new * t;
            }
        }
        self.fade_left = self.fade_left.saturating_sub(BLOCK_FRAMES);
        width
    }

    /// At a graph swap, on the mixer thread: takes the running state of the effects of the chain
    /// that is being replaced, and crossfades from it when the list changed. Only copies and
    /// swaps; nothing is allocated or freed.
    pub(crate) fn carry_from(&mut self, old: &mut Self) {
        if same_chain(&self.live, &old.live) {
            copy_states(&mut self.live, &old.live);
            // A fader move during a crossfade must not cut the crossfade short.
            std::mem::swap(&mut self.retiring, &mut old.retiring);
            self.fade_left = old.fade_left;
            return;
        }
        // The chain that is heard most now. This matters only when two graphs arrive in one
        // wake-up.
        let sounding = if old.fade_left > FADE_FRAMES / 2 {
            &mut old.retiring
        } else {
            &mut old.live
        };
        copy_states(&mut self.live, sounding);
        if same_chain(&self.live, sounding) {
            self.fade_left = 0;
        } else {
            std::mem::swap(&mut self.retiring, sounding);
            self.fade_left = FADE_FRAMES;
        }
    }

    /// The compressors of the live chain and where their reduction is published.
    pub(crate) fn reductions(&self) -> impl Iterator<Item = (&EffectId, &ReductionCell)> {
        self.live.iter().filter_map(|slot| match &slot.unit {
            Unit::Compressor(compressor) => Some((&slot.id, compressor.reduction())),
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use bridge_project::{
        Compressor as CompressorParams, EqBand, EqFilter, HighPass, Limiter as LimiterParams, NoiseGate,
    };

    use super::smooth::narrow;
    use super::*;
    use crate::test_alloc::assert_no_alloc;

    fn plan(id: &str, params: EffectParams) -> EffectPlan {
        EffectPlan {
            id: EffectId::from(id),
            params,
        }
    }

    fn band(id: &str, filter: EqFilter, hz: f64, gain_db: f64, q: f64) -> EffectPlan {
        plan(
            id,
            EffectParams::EqBand(EqBand {
                filter,
                frequency_hz: hz,
                gain_db,
                q,
            }),
        )
    }

    fn limiter(id: &str, ceiling_db: f64) -> EffectPlan {
        plan(
            id,
            EffectParams::Limiter(LimiterParams {
                ceiling_db,
                release_ms: 80.0,
                lookahead_ms: 5.0,
            }),
        )
    }

    fn compressor(id: &str, threshold_db: f64, ratio: f64) -> EffectPlan {
        plan(
            id,
            EffectParams::Compressor(CompressorParams {
                threshold_db,
                knee_db: 12.0,
                ratio,
                attack_ms: 10.0,
                release_ms: 120.0,
                makeup_db: 0.0,
            }),
        )
    }

    fn gate(id: &str) -> EffectPlan {
        plan(
            id,
            EffectParams::NoiseGate(NoiseGate {
                threshold_db: -40.0,
                attack_ms: 5.0,
                hold_ms: 80.0,
                release_ms: 150.0,
                range_db: -60.0,
            }),
        )
    }

    fn five() -> Vec<EffectPlan> {
        vec![
            plan(
                "hp",
                EffectParams::HighPass(HighPass {
                    frequency_hz: 80.0,
                    q: 0.707,
                }),
            ),
            band("eq", EqFilter::Peaking, 1000.0, 4.0, 1.0),
            gate("gate"),
            compressor("comp", -24.0, 4.0),
            limiter("lim", -3.0),
        ]
    }

    /// A block of a stereo sine, `block` blocks from the start. The sides differ.
    fn stereo_block(block: usize, hz: f64, amplitude: f64) -> Vec<f32> {
        let mut buffer = vec![0.0_f32; BLOCK_FRAMES * 2];
        for (frame, pair) in buffer.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            #[expect(clippy::cast_precision_loss, reason = "small index")]
            let n = (block * BLOCK_FRAMES + frame) as f64;
            let phase = 2.0 * std::f64::consts::PI * hz * n / 48_000.0;
            *pair = [
                narrow(amplitude * phase.sin()),
                narrow(amplitude * 0.7 * (phase * 1.5).sin()),
            ];
        }
        buffer
    }

    fn mono_block(block: usize, hz: f64, amplitude: f64) -> Vec<f32> {
        let mut buffer = vec![0.0_f32; BLOCK_FRAMES * 2];
        for (frame, sample) in buffer.iter_mut().take(BLOCK_FRAMES).enumerate() {
            #[expect(clippy::cast_precision_loss, reason = "small index")]
            let n = (block * BLOCK_FRAMES + frame) as f64;
            *sample = narrow(amplitude * (2.0 * std::f64::consts::PI * hz * n / 48_000.0).sin());
        }
        buffer
    }

    fn bits(samples: &[f32]) -> Vec<u32> {
        samples.iter().map(|sample| sample.to_bits()).collect()
    }

    #[test]
    fn an_empty_chain_passes_the_signal_and_its_width() {
        let mut chain = build_chain(&[]);
        let mut buffer = mono_block(0, 440.0, 0.5);
        let before = buffer.clone();
        assert_eq!(chain.process(&mut buffer, 1), 1);
        assert_eq!(bits(&buffer), bits(&before));
    }

    #[test]
    fn the_order_of_effects_matters() {
        let boost = band("eq", EqFilter::Peaking, 1000.0, 6.0, 1.0);
        let mut first = build_chain(&[limiter("lim", -12.0), boost.clone()]);
        let mut second = build_chain(&[boost, limiter("lim", -12.0)]);
        let (mut a, mut b) = (stereo_block(3, 1000.0, 0.8), stereo_block(3, 1000.0, 0.8));
        for _ in 0..20 {
            first.process(&mut a, 2);
            second.process(&mut b, 2);
            a = stereo_block(3, 1000.0, 0.8);
            b = stereo_block(3, 1000.0, 0.8);
        }
        first.process(&mut a, 2);
        second.process(&mut b, 2);
        let peak = |buffer: &[f32]| buffer.iter().fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        // Limiting first leaves 0.25 of headroom to boost; boosting first leaves the limiter the last word.
        assert!(peak(&a) > peak(&b) * 1.3, "{} against {}", peak(&a), peak(&b));
    }

    #[test]
    fn a_compressor_makes_a_mono_signal_stereo() {
        let mut chain = build_chain(&[compressor("comp", 0.0, 1.0)]);
        let mut buffer = mono_block(0, 440.0, 0.5);
        assert_eq!(chain.process(&mut buffer, 1), 2);
        assert!(
            buffer
                .as_chunks::<2>()
                .0
                .iter()
                .all(|frame| frame[0].to_bits() == frame[1].to_bits())
        );
    }

    #[test]
    fn rebuilding_and_carrying_every_block_changes_nothing() {
        let plans = five();
        let mut straight = build_chain(&plans);
        let mut rebuilt = build_chain(&plans);
        for block in 0..100 {
            let mut next = build_chain(&plans);
            next.carry_from(&mut rebuilt);
            rebuilt = next;
            let (mut a, mut b) = (stereo_block(block, 300.0, 0.6), stereo_block(block, 300.0, 0.6));
            assert_eq!(straight.process(&mut a, 2), rebuilt.process(&mut b, 2));
            assert_eq!(bits(&a), bits(&b), "block {block}");
        }
    }

    #[test]
    fn a_rebuild_in_the_middle_of_a_crossfade_changes_nothing() {
        let before = vec![band("eq", EqFilter::Peaking, 500.0, 6.0, 1.0)];
        let after = five();
        let mut old = build_chain(&before);
        let mut straight = build_chain(&after);
        let mut rebuilt = build_chain(&after);
        for block in 0..5 {
            old.process(&mut stereo_block(block, 300.0, 0.6), 2);
        }
        let mut copy = build_chain(&before);
        for block in 0..5 {
            copy.process(&mut stereo_block(block, 300.0, 0.6), 2);
        }
        straight.carry_from(&mut old);
        rebuilt.carry_from(&mut copy);
        assert_eq!(straight.fade_left, FADE_FRAMES);
        for block in 5..40 {
            let mut next = build_chain(&after);
            next.carry_from(&mut rebuilt);
            rebuilt = next;
            let (mut a, mut b) = (stereo_block(block, 300.0, 0.6), stereo_block(block, 300.0, 0.6));
            straight.process(&mut a, 2);
            rebuilt.process(&mut b, 2);
            assert_eq!(bits(&a), bits(&b), "block {block}");
        }
        assert_eq!(rebuilt.fade_left, 0);
    }

    #[test]
    fn adding_an_effect_fades_in_without_a_step() {
        let mut old = build_chain(&[]);
        let mut buffer = vec![0.5_f32; BLOCK_FRAMES * 2];
        old.process(&mut buffer, 1);
        let mut new = build_chain(&[band("shelf", EqFilter::Lowshelf, 200.0, 6.0, 1.0)]);
        new.carry_from(&mut old);
        let mut last = 0.5_f32;
        let mut largest = 0.0_f32;
        let mut end = 0.0;
        for _ in 0..100 {
            let mut buffer = vec![0.5_f32; BLOCK_FRAMES * 2];
            new.process(&mut buffer, 1);
            for sample in &buffer[..BLOCK_FRAMES] {
                largest = largest.max((sample - last).abs());
                last = *sample;
            }
            end = buffer[BLOCK_FRAMES - 1];
        }
        assert!(largest < 0.005, "largest step {largest}");
        assert!((end - 0.99763).abs() < 1e-4, "{end}");
    }

    #[test]
    fn a_new_shape_crossfades_and_a_new_frequency_does_not() {
        // A chain is carried from once: its effects move into the new chain's retiring list.
        let old = || build_chain(&[band("eq", EqFilter::Peaking, 1000.0, 6.0, 1.0)]);
        let mut shape = build_chain(&[band("eq", EqFilter::Lowshelf, 1000.0, 6.0, 1.0)]);
        shape.carry_from(&mut old());
        assert_eq!(shape.fade_left, FADE_FRAMES);
        let mut frequency = build_chain(&[band("eq", EqFilter::Peaking, 2000.0, 6.0, 1.0)]);
        frequency.carry_from(&mut old());
        assert_eq!(frequency.fade_left, 0);
        let mut other_id = build_chain(&[band("other", EqFilter::Peaking, 1000.0, 6.0, 1.0)]);
        other_id.carry_from(&mut old());
        assert_eq!(other_id.fade_left, FADE_FRAMES);
    }

    #[test]
    fn the_crossfade_lasts_20_ms() {
        let mut old = build_chain(&[]);
        let mut new = build_chain(&[limiter("lim", 0.0)]);
        new.carry_from(&mut old);
        for expected in [480, 0, 0] {
            new.process(&mut stereo_block(0, 300.0, 0.1), 2);
            assert_eq!(new.fade_left, expected);
        }
    }

    #[test]
    fn two_graphs_in_one_wake_up_fade_from_the_chain_that_was_sounding() {
        let dry = build_chain(&[]);
        let shelf = || build_chain(&[band("eq", EqFilter::Lowshelf, 200.0, 6.0, 1.0)]);
        let peak = || build_chain(&[band("eq", EqFilter::Peaking, 1000.0, 6.0, 1.0)]);
        // Dry, then a shelf and at once a peak: the shelf never sounded, so the peak fades in
        // from the dry signal.
        let mut old = dry;
        let mut middle = shelf();
        middle.carry_from(&mut old);
        let mut last = peak();
        last.carry_from(&mut middle);
        let mut direct_old = build_chain(&[]);
        let mut direct = peak();
        direct.carry_from(&mut direct_old);
        for block in 0..4 {
            let (mut a, mut b) = (stereo_block(block, 700.0, 0.4), stereo_block(block, 700.0, 0.4));
            last.process(&mut a, 2);
            direct.process(&mut b, 2);
            assert_eq!(bits(&a), bits(&b), "block {block}");
        }
        // A second graph late in the fade fades from the new chain, which is what sounds now.
        let mut old = build_chain(&[]);
        let mut middle = shelf();
        middle.carry_from(&mut old);
        middle.process(&mut stereo_block(0, 700.0, 0.4), 2);
        let mut last = peak();
        last.carry_from(&mut middle);
        assert_eq!(last.fade_left, FADE_FRAMES);
        assert!(
            last.retiring
                .iter()
                .all(|slot| slot.unit.kind() == Kind::Filter(Shape::LowShelf))
        );
    }

    #[test]
    fn a_width_change_in_mid_run_makes_no_step() {
        let mut chain = build_chain(&[band("eq", EqFilter::Peaking, 100.0, 6.0, 1.0), limiter("lim", -1.0)]);
        let mut last = 0.0_f32;
        let mut largest = 0.0_f32;
        for block in 0..30 {
            let mut buffer = mono_block(block, 100.0, 0.1);
            let width = if (10..20).contains(&block) {
                // The same signal on both sides.
                upmix(&mut buffer, BLOCK_FRAMES);
                2
            } else {
                1
            };
            assert_eq!(chain.process(&mut buffer, width), width);
            for frame in buffer.chunks_exact(width) {
                if block > 0 {
                    largest = largest.max((frame[0] - last).abs());
                }
                last = frame[0];
            }
        }
        assert!(largest < 0.01, "largest step {largest}");
    }

    fn extremes() -> Vec<Vec<EffectPlan>> {
        let eq = |filter, hz, gain, q| vec![band("eq", filter, hz, gain, q)];
        let mut all = Vec::new();
        for filter in [
            EqFilter::Peaking,
            EqFilter::Lowshelf,
            EqFilter::Highshelf,
            EqFilter::Notch,
        ] {
            for (hz, gain, q) in [
                (20.0, -18.0, 0.1),
                (20_000.0, 18.0, 18.0),
                (-5.0, -1e9, -5.0),
                (1e9, 1e9, 1e9),
                (20.0, 18.0, 18.0),
            ] {
                all.push(eq(filter, hz, gain, q));
            }
        }
        for (hz, q) in [(20.0, 0.1), (20_000.0, 10.0), (-5.0, -5.0), (1e9, 1e9), (20.0, 10.0)] {
            all.push(vec![plan(
                "hp",
                EffectParams::HighPass(HighPass { frequency_hz: hz, q }),
            )]);
        }
        for (threshold, attack, hold, release, range) in [
            (-80.0, 0.1, 0.0, 5.0, -80.0),
            (0.0, 200.0, 2000.0, 2000.0, 0.0),
            (-5.0, -5.0, -5.0, -5.0, -5.0),
            (1e9, 1e9, 1e9, 1e9, 1e9),
            (f64::NAN, f64::NAN, f64::NAN, f64::NAN, f64::NAN),
        ] {
            all.push(vec![plan(
                "gate",
                EffectParams::NoiseGate(NoiseGate {
                    threshold_db: threshold,
                    attack_ms: attack,
                    hold_ms: hold,
                    release_ms: release,
                    range_db: range,
                }),
            )]);
        }
        for (ceiling, release, lookahead) in [
            (-24.0, 5.0, 1.0),
            (0.0, 500.0, 20.0),
            (-5.0, -5.0, -5.0),
            (1e9, 1e9, 1e9),
            (f64::NAN, f64::NAN, f64::NAN),
        ] {
            all.push(vec![plan(
                "lim",
                EffectParams::Limiter(LimiterParams {
                    ceiling_db: ceiling,
                    release_ms: release,
                    lookahead_ms: lookahead,
                }),
            )]);
        }
        for (threshold, knee, ratio, attack, release, makeup) in [
            (-100.0, 0.0, 1.0, 0.0, 0.0, -12.0),
            (0.0, 40.0, 20.0, 1000.0, 1000.0, 24.0),
            (-5.0, -5.0, -5.0, -5.0, -5.0, -5.0e9),
            (1e9, 1e9, 1e9, 1e9, 1e9, 1e9),
            (f64::NAN, f64::NAN, f64::NAN, f64::NAN, f64::NAN, f64::NAN),
        ] {
            all.push(vec![plan(
                "comp",
                EffectParams::Compressor(CompressorParams {
                    threshold_db: threshold,
                    knee_db: knee,
                    ratio,
                    attack_ms: attack,
                    release_ms: release,
                    makeup_db: makeup,
                }),
            )]);
        }
        all
    }

    #[test]
    fn extreme_settings_stay_finite_and_keep_playing() {
        for (index, plans) in extremes().into_iter().enumerate() {
            let mut chain = build_chain(&plans);
            let mut block = 0;
            let mut check = |chain: &mut EffectChain, mut buffer: Vec<f32>, what: &str| {
                let width = chain.process(&mut buffer, 2);
                assert!(
                    buffer[..BLOCK_FRAMES * width].iter().all(|sample| sample.is_finite()),
                    "settings {index}, {what}, block {block}"
                );
                block += 1;
            };
            for _ in 0..20 {
                check(&mut chain, vec![0.0; BLOCK_FRAMES * 2], "silence");
            }
            for _ in 0..20 {
                let square = (0..BLOCK_FRAMES * 2)
                    .map(|n| if (n / 2) % 24 < 12 { 1.0 } else { -1.0 })
                    .collect();
                check(&mut chain, square, "square");
            }
            let mut impulse = vec![0.0_f32; BLOCK_FRAMES * 2];
            impulse[0] = 1.0;
            impulse[1] = 1.0;
            check(&mut chain, impulse, "impulse");
            for wild in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1e30, -1e30] {
                check(&mut chain, vec![wild; BLOCK_FRAMES * 2], "wild samples");
            }
            for _ in 0..200 {
                check(&mut chain, vec![0.0; BLOCK_FRAMES * 2], "silence after");
            }
            let mut loud = 0.0_f32;
            for n in 0..200 {
                let mut buffer = stereo_block(n, 1000.0, 1.0);
                let width = chain.process(&mut buffer, 2);
                assert!(buffer[..BLOCK_FRAMES * width].iter().all(|sample| sample.is_finite()));
                if n >= 150 {
                    loud = buffer[..BLOCK_FRAMES * width]
                        .iter()
                        .fold(loud, |loud, sample| loud.max(sample.abs()));
                }
            }
            assert!(loud > 1e-4, "settings {index}: a sine afterwards is silent ({loud})");
        }
    }

    #[test]
    fn carrying_and_crossfading_allocate_nothing() {
        let mut old = build_chain(&five());
        for block in 0..10 {
            old.process(&mut stereo_block(block, 300.0, 0.6), 2);
        }
        let mut changed = five();
        changed.remove(1);
        let mut new = build_chain(&changed);
        let mut blocks: Vec<Vec<f32>> = (0..4).map(|block| stereo_block(block, 300.0, 0.6)).collect();
        assert_no_alloc(|| {
            new.carry_from(&mut old);
            for block in &mut blocks {
                new.process(block, 2);
            }
        });
        assert_eq!(new.fade_left, 0);
        // And a mono block through a compressor, which makes it stereo.
        let mut mono = mono_block(0, 300.0, 0.5);
        assert_no_alloc(|| new.process(&mut mono, 1));
    }

    #[test]
    fn the_reductions_name_the_compressors() {
        let chain = build_chain(&five());
        let names: Vec<&str> = chain.reductions().map(|(id, _)| id.as_ref()).collect();
        assert_eq!(names, ["comp"]);
    }

    /// Frames from an impulse at frame 100 to the largest sample that comes out of `plans`.
    fn measured_latency(plans: &[EffectPlan]) -> usize {
        let mut chain = build_chain(plans);
        let mut peak = (0.0_f32, 0);
        for block in 0..8 {
            let mut buffer = vec![0.0_f32; BLOCK_FRAMES * 2];
            if block == 0 {
                buffer[100 * 2] = 0.5;
                buffer[100 * 2 + 1] = 0.5;
            }
            chain.process(&mut buffer, 2);
            for (frame, pair) in buffer.as_chunks::<2>().0.iter().enumerate() {
                if pair[0].abs() > peak.0 {
                    peak = (pair[0].abs(), block * BLOCK_FRAMES + frame);
                }
            }
        }
        assert!(peak.0 > 0.01, "nothing came out of {plans:?}");
        peak.1 - 100
    }

    fn limiter_with(lookahead_ms: f64) -> EffectPlan {
        plan(
            "lim",
            EffectParams::Limiter(LimiterParams {
                ceiling_db: -1.0,
                release_ms: 80.0,
                lookahead_ms,
            }),
        )
    }

    /// Every effect with its measured delay: only the compressor and the limiter delay the sound.
    #[test]
    fn the_latency_of_each_effect_is_what_an_impulse_measures() {
        let compressor = compressor("comp", 0.0, 1.0);
        assert_eq!(measured_latency(std::slice::from_ref(&compressor)), 288);
        assert_eq!(latency_frames(&[compressor]), 288);
        for (lookahead_ms, frames) in [
            (5.0, 240),
            (1.0, 48),
            (0.2, 48),
            (20.0, 960),
            (50.0, 960),
            (f64::NAN, 48),
        ] {
            let limiter = limiter_with(lookahead_ms);
            assert_eq!(
                measured_latency(std::slice::from_ref(&limiter)),
                frames,
                "{lookahead_ms} ms"
            );
            assert_eq!(latency_frames(&[limiter]), frames, "{lookahead_ms} ms");
        }
        let (hp, eq, gate) = (
            &five()[0],
            band("eq", EqFilter::Peaking, 1000.0, 6.0, 1.0),
            gate("gate"),
        );
        for effect in [hp.clone(), eq, gate] {
            assert_eq!(
                measured_latency(std::slice::from_ref(&effect)),
                0,
                "{:?}",
                effect.params
            );
            assert_eq!(latency_frames(&[effect]), 0);
        }
        for filter in [EqFilter::Lowshelf, EqFilter::Highshelf, EqFilter::Notch] {
            let effect = band("eq", filter, 1000.0, 6.0, 1.0);
            assert_eq!(measured_latency(std::slice::from_ref(&effect)), 0, "{filter:?}");
            assert_eq!(latency_frames(&[effect]), 0);
        }
    }

    #[test]
    fn a_chain_delays_by_the_sum_of_its_effects() {
        let chain = [
            compressor("comp", 0.0, 1.0),
            limiter_with(5.0),
            band("eq", EqFilter::Peaking, 1000.0, 3.0, 1.0),
        ];
        assert_eq!(latency_frames(&chain), 288 + 240);
        assert_eq!(measured_latency(&chain), 288 + 240);
        assert_eq!(latency_frames(&[]), 0);
    }
}
