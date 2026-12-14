//! The mixer's block: 10 ms at 48 kHz (D2).

/// The mixer always computes in 48 kHz.
pub const SAMPLE_RATE: u32 = 48_000;
/// Frames per block: 10 ms.
pub const BLOCK_FRAMES: usize = 480;
/// Nanoseconds per block.
pub const BLOCK_NS: u64 = 10_000_000;
/// Program and monitor are stereo.
pub const CHANNELS: usize = 2;
