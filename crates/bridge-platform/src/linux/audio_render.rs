//! Audio outputs through PipeWire. Not built yet: every open is unsupported.

use crate::tone_check::OutputVolume;
use crate::{AudioOutput, FeedBuilder, LiveError, OutputTarget};

/// Plays what `feed` fills on `target`.
pub(super) fn open(_target: &OutputTarget, _feed: FeedBuilder) -> Result<Box<dyn AudioOutput>, LiveError> {
    Err(super::unsupported("this system cannot play audio yet"))
}

/// Reads, and never sets, the volume of the output `endpoint` and of process `pid` on it.
pub(super) fn volume(_endpoint: &str, _pid: u32) -> Result<OutputVolume, LiveError> {
    Err(super::unsupported(
        "this system cannot read the volume of an output yet",
    ))
}

#[cfg(test)]
mod tests {
    use bridge_contract::source_error_code::UNSUPPORTED;

    use super::*;

    #[test]
    fn nothing_plays_yet() {
        let feed: FeedBuilder = Box::new(|_| unreachable!("no device, no feed"));
        assert_eq!(
            open(&OutputTarget::Default, feed).err().expect("opened").code,
            UNSUPPORTED
        );
        assert_eq!(volume("out", 1).unwrap_err().code, UNSUPPORTED);
    }
}
