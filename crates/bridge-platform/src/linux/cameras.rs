//! The camera list: V4L2 devices under `/dev`. Not built yet: the list is empty.

use bridge_contract::Device;

use crate::DeviceError;

/// Reads the cameras. It lives as long as the device watcher, so it may keep what it read.
#[derive(Debug, Default)]
pub(super) struct Cameras;

impl Cameras {
    /// Every camera now.
    #[expect(
        clippy::unnecessary_wraps,
        clippy::unused_self,
        reason = "the built list reads the system and keeps a cache"
    )]
    pub(super) fn list(&mut self) -> Result<Vec<Device>, DeviceError> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_camera_is_listed_yet() {
        assert_eq!(Cameras.list().unwrap(), Vec::new());
    }
}
