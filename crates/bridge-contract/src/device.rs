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

/// A picture size, with the frame rate when the device reports one. Added in 1.5.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct VideoMode {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Frames per second. A display reports its refresh rate. Absent when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_rate: Option<f64>,
}

/// One device in a `devices.changed` event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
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
    /// Native size of a display, or the largest format of a camera. Added in 1.5.
    ///
    /// Studio writes it to `ScreenSource.width` and `height` when the operator picks a display.
    /// Absent for audio devices and from a 1.4 Bridge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<VideoMode>,
    /// Formats a camera can capture, largest first. Each has a frame rate. Added in 1.5.
    ///
    /// Absent for anything but a camera and from a 1.4 Bridge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formats: Option<Vec<VideoMode>>,
}

/// One window in a `windows.listed` event. Added in 1.5.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WindowInfo {
    /// `window:{exe}:{class}:{hwnd}`. Studio stores it in `ScreenSource.displayId` with
    /// `captureTarget: window`.
    pub id: String,
    /// Window title now. Studio stores it in `ScreenSource.settings.windowTitle`.
    pub title: String,
    /// Executable that owns the window, for example `chrome.exe`.
    pub app: String,
    /// Width of the whole window in physical pixels, as captured (the frame without its shadow).
    pub width: u32,
    /// Height of the whole window in physical pixels, as captured.
    pub height: u32,
}
