//! The mixer's block: 10 ms at 48 kHz (D2).

/// The mixer always computes in 48 kHz.
pub const SAMPLE_RATE: u32 = 48_000;
/// Frames per block: 10 ms.
pub const BLOCK_FRAMES: usize = 480;
/// Nanoseconds per block.
pub const BLOCK_NS: u64 = 10_000_000;
/// Program and monitor are stereo.
pub const CHANNELS: usize = 2;

/// Session slots. More sources than this are logged once and play silence.
pub(crate) const MAX_INPUTS: usize = 32;
/// Blocks the mixer makes in one wake-up. Beyond that it skips and counts them.
pub(crate) const MAX_CATCH_UP: u64 = 20;

/// What one source delivered for the current block, at 48 kHz.
#[derive(Debug, Clone)]
pub(crate) struct InputBlock {
    /// 1 or 2, and 0 when the slot has no input.
    pub(crate) channels: usize,
    /// `BLOCK_FRAMES` interleaved frames, of which `channels` per frame are valid.
    pub(crate) samples: [f32; BLOCK_FRAMES * CHANNELS],
}

impl InputBlock {
    pub(crate) const EMPTY: Self = Self {
        channels: 0,
        samples: [0.0; BLOCK_FRAMES * CHANNELS],
    };
}
