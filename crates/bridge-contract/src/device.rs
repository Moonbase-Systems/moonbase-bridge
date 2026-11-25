//! Devices Bridge reports to Studio.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::DeviceId;

/// Kind of a capture or playback device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    /// Camera.
    Camera,
    /// Microphone or other audio input.
    AudioInput,
    /// Speaker or other audio output.
    AudioOutput,
    /// A display that can be captured.
    Display,
}

/// One device in a `devices.changed` event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Device {
    /// Stable id for this process. Studio sends it back when it picks the device.
    pub id: DeviceId,
    /// What the device is.
    pub kind: DeviceKind,
    /// Name shown to the operator.
    pub name: String,
    /// Whether the operating system marks this device as the default of its kind.
    pub is_default: bool,
}
