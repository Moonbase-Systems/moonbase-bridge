//! Audio capture: microphones and system audio through PipeWire. Not built yet: every open is
//! unsupported.

use crate::{AudioSession, AudioSink, LiveError, LoopbackSource, LoopbackState};

/// Whether audio devices open. It turns on the program mix and everything that needs it:
/// `audio_mix`, `mixer_control`, `audio_monitor`, `director`, `system_audio`, `visual_audio` and
/// `overlay_sounds`.
pub(super) const fn supported() -> bool {
    false
}

/// Captures the input `endpoint` into `sink`.
pub(super) fn open_input(_endpoint: &str, _sink: AudioSink) -> Result<Box<dyn AudioSession>, LiveError> {
    Err(super::unsupported("this Bridge cannot capture audio yet"))
}

/// Captures what the system plays into `sink`, and says in `state` when it had to fall back.
pub(super) fn open_system(_sink: AudioSink, _state: &LoopbackState) -> Result<Box<dyn AudioSession>, LiveError> {
    Err(super::unsupported("this Bridge cannot capture audio yet"))
}

/// Captures what an output or a process plays.
pub(super) fn open_loopback(_source: LoopbackSource, _sink: AudioSink) -> Result<Box<dyn AudioSession>, LiveError> {
    Err(super::unsupported(
        "this system cannot capture what an output plays yet",
    ))
}

#[cfg(test)]
mod tests {
    use bridge_contract::source_error_code::UNSUPPORTED;

    use super::*;

    #[test]
    fn nothing_is_captured_yet() {
        let sink = || AudioSink::new().0;
        let results = [
            open_input("mic", sink()),
            open_system(sink(), &LoopbackState::default()),
            open_loopback(LoopbackSource::Endpoint("out".to_owned()), sink()),
        ];
        for result in results {
            assert_eq!(result.err().expect("opened").code, UNSUPPORTED);
        }
        assert!(!supported());
    }
}
