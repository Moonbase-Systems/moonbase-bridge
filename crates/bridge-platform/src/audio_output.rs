//! Audio outputs: the headphone monitor Bridge plays (stage 9, step H).
//!
//! An output asks a [`OutputFeed`] for audio whenever the device needs it. The feed belongs to the
//! device thread, so [`OutputFeed::fill`] must not allocate, lock or log. The Windows output is in
//! `windows/audio_render.rs`; [`FakeOutputs`](crate::FakeOutputs) plays the same part in tests.

use bridge_contract::source_error_code;

use crate::live::{LiveError, LiveStatus};

/// Where an output plays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputTarget {
    /// The default render endpoint of the system.
    Default,
    /// One render endpoint, by its `MMDevice` id.
    Endpoint(String),
}

/// Fills what the device plays. It runs on the device thread.
pub trait OutputFeed: Send {
    /// Fills `out` with interleaved stereo frames. `now_ns` is the `MediaClock` time of the call.
    /// Must not allocate, lock or log.
    fn fill(&mut self, out: &mut [f32], now_ns: u64);
}

/// Makes the feed once the device rate is known. It runs once, on the thread that opens the
/// device, with the rate of the endpoint's mix format.
pub type FeedBuilder = Box<dyn FnOnce(u32) -> Result<Box<dyn OutputFeed>, LiveError> + Send>;

/// An open output. Dropping it stops playing.
pub trait AudioOutput: Send {
    /// `Live` while the device asks for audio, `Failed` once it stopped doing so.
    fn status(&self) -> LiveStatus;
    /// The endpoint id that plays.
    fn endpoint(&self) -> &str;
    /// Milliseconds of audio queued in the device after the last write.
    fn padding_ms(&self) -> f64;
}

/// Opens outputs. Runs on the monitor thread, never on the mixer thread.
pub trait AudioOutputFactory: Send + Sync {
    /// Returns once the device plays, or says why it does not.
    fn open(&self, target: &OutputTarget, feed: FeedBuilder) -> Result<Box<dyn AudioOutput>, LiveError>;
}

/// A system without audio outputs: every open is unsupported.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoAudioOutputs;

impl AudioOutputFactory for NoAudioOutputs {
    fn open(&self, _: &OutputTarget, _: FeedBuilder) -> Result<Box<dyn AudioOutput>, LiveError> {
        Err(LiveError {
            code: source_error_code::UNSUPPORTED,
            message: "this system cannot play audio yet".to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_outputs_are_unsupported() {
        let builder: FeedBuilder = Box::new(|_| unreachable!("no device, no feed"));
        let Err(error) = NoAudioOutputs.open(&OutputTarget::Default, builder) else {
            panic!("opened");
        };
        assert_eq!(error.code, source_error_code::UNSUPPORTED);
    }
}
