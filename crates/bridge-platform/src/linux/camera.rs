//! A camera session: V4L2 streaming. Not built yet: every open is unsupported.

use crate::{CameraRequest, LiveError, LiveSink, Session};

/// Whether cameras are captured. It turns on `camera_capture`, the source previews and the
/// `v4l2` device platform.
pub(super) const fn supported() -> bool {
    false
}

/// Opens the camera `id` and publishes into `sink`.
pub(super) fn open(_id: &str, _request: CameraRequest, _sink: &LiveSink) -> Result<Box<dyn Session>, LiveError> {
    Err(super::unsupported("this system cannot capture screens yet"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_camera_opens_yet() {
        let (sink, _source) = LiveSink::new();
        let request = CameraRequest {
            width: 1280,
            height: 720,
            frame_rate: 30,
        };
        let Err(error) = open("/dev/video0", request, &sink) else {
            panic!("opened");
        };
        assert_eq!(error.code, bridge_contract::source_error_code::UNSUPPORTED);
        assert!(!supported());
    }
}
