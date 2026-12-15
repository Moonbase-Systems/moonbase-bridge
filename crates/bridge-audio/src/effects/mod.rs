//! The seam for effects. Step C implements biquads, gate, compressor and limiter behind it.

use crate::plan::EffectPlan;

#[cfg_attr(not(test), expect(dead_code, reason = "the chain uses it once every effect exists"))]
mod biquad;
#[cfg_attr(not(test), expect(dead_code, reason = "the chain uses it once every effect exists"))]
mod compressor;
#[cfg_attr(not(test), expect(dead_code, reason = "the chain uses it once every effect exists"))]
mod gate;
#[cfg(test)]
mod goldens;
#[cfg_attr(not(test), expect(dead_code, reason = "the chain uses it once every effect exists"))]
mod limiter;
#[cfg_attr(not(test), expect(dead_code, reason = "the chain uses it once every effect exists"))]
mod smooth;

/// One insert of a channel or the master bus.
pub trait Effect: Send {
    /// Processes `buffer` in place. It holds `BLOCK_FRAMES * channels` samples, `channels` being 1
    /// or 2. No allocation, locks or logs.
    fn process(&mut self, buffer: &mut [f32], channels: usize);
}

/// The inserts of one strip, in order.
#[derive(Default)]
pub(crate) struct EffectChain {
    effects: Vec<Box<dyn Effect>>,
}

impl std::fmt::Debug for EffectChain {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EffectChain")
            .field("effects", &self.effects.len())
            .finish()
    }
}

impl EffectChain {
    /// No effect: the signal passes. Step D always builds this.
    pub(crate) fn bypass() -> Self {
        Self::default()
    }

    pub(crate) fn process(&mut self, buffer: &mut [f32], channels: usize) {
        for effect in &mut self.effects {
            effect.process(buffer, channels);
        }
    }

    /// Called on the mixer thread at a graph swap. Step C swaps matching effect state in with
    /// `mem::swap`, without allocating, or starts its 20 ms crossfade. Step D: nothing to carry.
    #[expect(clippy::unused_self, reason = "step C moves effect state here")]
    pub(crate) fn carry_from(&mut self, _old: &mut Self) {}
}

/// The chain for `effects`. Runs off the mixer thread. Step D bypasses every chain; the control
/// thread logs that once.
pub(crate) fn build_chain(_effects: &[EffectPlan]) -> EffectChain {
    EffectChain::bypass()
}
