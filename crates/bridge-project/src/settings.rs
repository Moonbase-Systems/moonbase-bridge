//! `project.settings`.

use serde::Deserialize;

/// `project.settings`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSettings {
    /// Color metadata.
    #[serde(default)]
    pub video: VideoSettings,
    /// The single output frame. Program Output and the stream use this size and rate.
    pub output_profile: OutputProfile,
    /// Program mix format.
    pub audio: AudioSettings,
    /// Transmission slot. Stage 6 adds the RTMP address and key here.
    #[serde(default)]
    pub output: OutputSettings,
}

/// `settings.video`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoSettings {
    /// Color space hint, for example `bt709`.
    pub color_space: Option<String>,
}

/// `settings.outputProfile`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputProfile {
    /// Profile id.
    pub id: String,
    /// Name shown in Studio.
    pub name: String,
    /// Frame width in pixels.
    pub width: f64,
    /// Frame height in pixels.
    pub height: f64,
    /// Frames per second. May be fractional, for example 29.97.
    pub frame_rate: f64,
    /// Preset the profile came from, if any.
    pub origin_preset_id: Option<String>,
}

/// `settings.audio`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioSettings {
    /// Samples per second.
    pub sample_rate: f64,
    /// Channel count.
    pub channels: u32,
}

/// `settings.output`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputSettings {
    /// Transmission profile name.
    pub profile: Option<String>,
}
