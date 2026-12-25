//! The audio device list: PipeWire nodes. Not built yet: the list is empty.

use bridge_contract::Device;

use crate::DeviceError;

/// Reads the audio devices. It lives as long as the device watcher, so it may keep a connection.
#[derive(Debug, Default)]
pub(super) struct AudioList;

impl AudioList {
    /// Every input and output now.
    #[expect(
        clippy::unnecessary_wraps,
        clippy::unused_self,
        reason = "the built list reads the system through its own connection"
    )]
    pub(super) fn list(&mut self) -> Result<Vec<Device>, DeviceError> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_audio_device_is_listed_yet() {
        assert_eq!(AudioList.list().unwrap(), Vec::new());
    }
}
