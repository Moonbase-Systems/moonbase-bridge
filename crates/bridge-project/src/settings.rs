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
    /// Where and how the program is published.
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

/// `settings.output`: where and how the program is published.
///
/// The frame size and rate are not here: the stream uses `settings.outputProfile`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputSettings {
    /// Transmission profile name.
    pub profile: Option<String>,
    /// RTMP target. `None` until the operator configures one.
    pub destination: Option<StreamDestination>,
    /// Video encoding.
    #[serde(default)]
    pub video: StreamVideoSettings,
    /// Audio encoding.
    #[serde(default)]
    pub audio: StreamAudioSettings,
}

/// `settings.output.destination`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamDestination {
    /// Service the address was picked for. Only Studio uses it.
    #[serde(default)]
    pub service: StreamService,
    /// Server address, `rtmp://` or `rtmps://`, without the key.
    #[serde(default)]
    pub url: String,
    /// Stream key appended to the address. May be empty. Never logged.
    #[serde(default)]
    pub stream_key: String,
}

/// `settings.output.destination.service`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamService {
    /// Address typed by the operator.
    #[default]
    Custom,
    /// `YouTube` Live.
    Youtube,
    /// Twitch.
    Twitch,
    /// A service this Bridge does not know. The address still works.
    #[serde(other)]
    Unknown,
}

/// Default video bitrate in kbit/s. Same as Studio.
pub const DEFAULT_VIDEO_BITRATE_KBPS: f64 = 4_500.0;
/// Default audio bitrate in kbit/s. Same as Studio.
pub const DEFAULT_AUDIO_BITRATE_KBPS: f64 = 160.0;
/// Default keyframe interval in seconds. Same as Studio.
pub const DEFAULT_KEYFRAME_INTERVAL_SEC: f64 = 2.0;
/// Encoder id that lets Bridge pick.
pub const AUTO_ENCODER: &str = "auto";

/// `settings.output.video`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StreamVideoSettings {
    /// Target bitrate in kbit/s.
    pub bitrate_kbps: f64,
    /// `auto`, or an encoder id from `capabilities.encoders`.
    pub encoder: String,
    /// Seconds between keyframes.
    pub keyframe_interval_sec: f64,
}

impl Default for StreamVideoSettings {
    fn default() -> Self {
        Self {
            bitrate_kbps: DEFAULT_VIDEO_BITRATE_KBPS,
            encoder: AUTO_ENCODER.to_owned(),
            keyframe_interval_sec: DEFAULT_KEYFRAME_INTERVAL_SEC,
        }
    }
}

/// `settings.output.audio`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StreamAudioSettings {
    /// AAC bitrate in kbit/s.
    pub bitrate_kbps: f64,
}

impl Default for StreamAudioSettings {
    fn default() -> Self {
        Self {
            bitrate_kbps: DEFAULT_AUDIO_BITRATE_KBPS,
        }
    }
}
