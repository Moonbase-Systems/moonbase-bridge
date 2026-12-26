//! `project.settings`.

use std::collections::BTreeMap;

use bridge_contract::DeviceId;
use serde::Deserialize;
use serde::Deserializer;
use serde_json::{Map, Value};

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
    /// How fast sources are captured. Independent of [`OutputProfile::frame_rate`].
    #[serde(default)]
    pub capture: CaptureSettings,
    /// Editor preview preference. The MJPEG request carries the rate; Program Output ignores this.
    #[serde(default)]
    pub preview: PreviewPreference,
    /// The director of the project (format 6). The thresholds of format 5 are read until the
    /// built-in director is gone.
    #[serde(default)]
    pub director: DirectorSettings,
}

/// Default of [`DirectorSettings::min_shot_ms`].
pub const DEFAULT_MIN_SHOT_MS: f64 = 3_000.0;
/// Default of [`DirectorSettings::switch_margin`].
pub const DEFAULT_SWITCH_MARGIN: f64 = 0.15;
/// Default of [`DirectorSettings::speaker_hold_ms`].
pub const DEFAULT_SPEAKER_HOLD_MS: f64 = 1_000.0;
/// Default of [`DirectorSettings::speech_threshold_db`].
pub const DEFAULT_SPEECH_THRESHOLD_DB: f64 = -40.0;

/// `settings.director`. Absent reads as Studio's defaults.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DirectorSettings {
    /// Id of the director plugin of this project, `None` for none. Format 6 only.
    pub plugin: Option<String>,
    /// Stored settings by plugin id, also of plugins that are not chosen now. Format 6 only.
    /// Bridge cleans them against the plugin's manifest before the plugin sees them.
    pub values: BTreeMap<String, Map<String, Value>>,
    /// Shortest time a scene stays on Program, in milliseconds.
    pub min_shot_ms: f64,
    /// Lead a scene needs over the current one to take Program, 0 to 1.
    pub switch_margin: f64,
    /// How long a speaker counts after the voice stops, in milliseconds.
    pub speaker_hold_ms: f64,
    /// Channel level that counts as speech, in dB.
    pub speech_threshold_db: f64,
    /// Keyed by analysis id. A missing key means that analysis's own default.
    pub analyses: BTreeMap<String, AnalysisSetting>,
}

impl Default for DirectorSettings {
    /// Studio's `DEFAULT_DIRECTOR_SETTINGS`.
    fn default() -> Self {
        Self {
            plugin: None,
            values: BTreeMap::new(),
            min_shot_ms: DEFAULT_MIN_SHOT_MS,
            switch_margin: DEFAULT_SWITCH_MARGIN,
            speaker_hold_ms: DEFAULT_SPEAKER_HOLD_MS,
            speech_threshold_db: DEFAULT_SPEECH_THRESHOLD_DB,
            analyses: BTreeMap::new(),
        }
    }
}

/// `settings.director.analyses[id]`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AnalysisSetting {
    /// The analysis runs.
    pub enabled: bool,
    /// Weight in the scene score, 0 to 5.
    pub weight: f64,
}

/// `settings.preview`. Absent means automatic (Studio asks for at most 30).
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PreviewPreference {
    /// 15, 30, or 60 when the operator chose. `None` follows the program inside that cap.
    pub frame_rate: Option<f64>,
}

/// `settings.capture`. 15, 30 or 60. Missing means 30.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CaptureSettings {
    /// Frames per second the devices are asked for.
    #[serde(
        deserialize_with = "deserialize_capture_frame_rate",
        default = "default_capture_frame_rate"
    )]
    pub frame_rate: f64,
}

fn default_capture_frame_rate() -> f64 {
    30.0
}

impl Default for CaptureSettings {
    fn default() -> Self {
        Self {
            frame_rate: default_capture_frame_rate(),
        }
    }
}

fn deserialize_capture_frame_rate<'de, D>(deserializer: D) -> Result<f64, D::Error>
where
    D: Deserializer<'de>,
{
    let value = f64::deserialize(deserializer)?;
    let allowed = [15.0, 30.0, 60.0].into_iter().any(|rate| (value - rate).abs() < 1e-6);
    if allowed {
        Ok(value)
    } else {
        Err(serde::de::Error::custom("capture frame rate must be 15, 30 or 60"))
    }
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
    /// Monitor output id (`audio_output` from `devices.changed`). `None` follows the system default.
    pub monitor_device_id: Option<DeviceId>,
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
