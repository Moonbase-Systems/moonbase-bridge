//! What an output plays, or what a process tree plays, captured through WASAPI loopback (stage 9,
//! H and I). The hardware checks read it back. The thread, the packet loop and the format are
//! those of a microphone (`audio_capture.rs`); only the target, the flag and the missing
//! starvation check differ.

use super::audio_capture::InputCapture;
use crate::LoopbackSource;
use crate::audio_live::AudioSink;
use crate::audio_manager::AudioSession;
use crate::live::LiveError;

/// Opens the loopback of `source` and delivers into `sink`. Returns once it runs or has failed.
pub(crate) fn open(source: LoopbackSource, sink: AudioSink) -> Result<Box<dyn AudioSession>, LiveError> {
    match source {
        LoopbackSource::Endpoint(endpoint) => Ok(Box::new(InputCapture::open_loopback(&endpoint, sink)?)),
        LoopbackSource::ProcessTree { pid, exclude } => Ok(Box::new(InputCapture::open_process(pid, exclude, sink)?)),
    }
}

#[cfg(test)]
mod tests {
    use bridge_contract::source_error_code;

    use super::*;

    #[test]
    fn an_unknown_endpoint_is_device_lost() {
        let source = LoopbackSource::Endpoint("{0.0.0.00000000}.{00000000-0000-0000-0000-000000000000}".to_owned());
        let Err(error) = open(source, AudioSink::new().0) else {
            panic!("opened");
        };
        assert_eq!(error.code, source_error_code::DEVICE_LOST, "{}", error.message);
        assert!(!error.message.contains("microphone"), "{}", error.message);
    }
}
