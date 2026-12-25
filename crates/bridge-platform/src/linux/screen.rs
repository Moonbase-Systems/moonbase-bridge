//! A screen or window session: the desktop portal and PipeWire. Not built yet: every open is
//! unsupported.

use crate::{LiveError, LiveSink, Session};

/// Whether displays are captured. It turns on `screen_capture` and the source previews.
pub(super) const fn screen_supported() -> bool {
    false
}

/// Whether windows are captured. It turns on `window_capture`, the source previews and the
/// answer to `windows.list`.
pub(super) const fn window_supported() -> bool {
    false
}

/// Whether the system's own dialog picks screens and windows.
pub(super) const fn pick_supported() -> bool {
    false
}

/// Opens the screen or window `id` and publishes into `sink`. It must not wait for a dialog:
/// every source opens on one thread.
pub(super) fn open(_id: &str, _cursor: bool, _sink: &LiveSink) -> Result<Box<dyn Session>, LiveError> {
    Err(super::unsupported("this system cannot capture screens yet"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_screen_opens_yet() {
        let (sink, _source) = LiveSink::new();
        let Err(error) = open("portal:0", true, &sink) else {
            panic!("opened");
        };
        assert_eq!(error.code, bridge_contract::source_error_code::UNSUPPORTED);
        assert!(!screen_supported() && !window_supported() && !pick_supported());
    }
}
