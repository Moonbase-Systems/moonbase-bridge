//! `project.audioMixer`: the program mix.

use bridge_contract::SourceId;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::ids::{AssetId, ChannelId, EffectId, OverlaySoundId};
use crate::tagged::{nested, tagged_union};

/// `project.audioMixer`.
///
/// User presets are not read: Studio applies them to channels.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AudioMixer {
    /// Master bus.
    pub master: MasterBus,
    /// Channels in mixer order.
    pub channels: Vec<AudioChannel>,
    /// Overlay sound bus. Absent reads as Studio's default.
    #[serde(default)]
    pub overlay: OverlayBus,
}

/// `audioMixer.overlay`.
///
/// Triggers, instance limits, cooldown, and the scene policy stay in Studio.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OverlayBus {
    /// Fader in dB, −60 to 12.
    pub fader_db: f64,
    /// Muted.
    pub muted: bool,
    /// Solo.
    pub solo: bool,
    /// Where the bus goes.
    pub monitoring: Monitoring,
    /// Effects in order.
    pub effects: Vec<AudioEffect>,
    /// Sounds Studio can start.
    pub sounds: Vec<OverlaySound>,
}

impl Default for OverlayBus {
    /// Studio's `createDefaultOverlayBus`.
    fn default() -> Self {
        Self {
            fader_db: 0.0,
            muted: false,
            solo: false,
            monitoring: Monitoring::Off,
            effects: Vec::new(),
            sounds: Vec::new(),
        }
    }
}

/// `audioMixer.overlay.sounds[]`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OverlaySound {
    /// Sound id.
    pub id: OverlaySoundId,
    /// Name in the list.
    pub name: String,
    /// Audio asset the sound plays.
    pub asset_id: AssetId,
    /// Gain in dB, −24 to 12.
    #[serde(default)]
    pub volume_db: f64,
    /// Muted.
    #[serde(default)]
    pub muted: bool,
    /// A disabled sound is not triggered. Studio decides, Bridge only keeps it.
    #[serde(default = "enabled_default")]
    pub enabled: bool,
    /// Play again from `start_time_sec` at the end.
    #[serde(default, rename = "loop")]
    pub looping: bool,
    /// Where in the file the sound starts, in seconds.
    #[serde(default)]
    pub start_time_sec: f64,
    /// Where in the file the sound ends, in seconds. `None` plays to the end.
    pub end_time_sec: Option<f64>,
    /// Playback speed, 0.25 to 4.
    #[serde(default = "playback_rate_default")]
    pub playback_rate: f64,
}

const fn enabled_default() -> bool {
    true
}

const fn playback_rate_default() -> f64 {
    1.0
}

/// `audioMixer.master`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct MasterBus {
    /// 0 to 1.
    pub volume: f64,
    /// Mute the whole mix.
    pub muted: bool,
    /// Effects after the channel sum, in order.
    #[serde(default)]
    pub effects: Vec<AudioEffect>,
}

/// `audioMixer.channels[]`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioChannel {
    /// Channel id.
    pub id: ChannelId,
    /// Name in the mixer.
    pub name: String,
    /// Sources mixed into this channel.
    pub source_ids: Vec<SourceId>,
    /// Input gain in dB, −24 to 24.
    pub trim_db: f64,
    /// Fader in dB, −60 to 12.
    pub fader_db: f64,
    /// −1 left to 1 right.
    pub pan: f64,
    /// Muted.
    pub muted: bool,
    /// Solo.
    pub solo: bool,
    /// Where the channel goes.
    pub monitoring: Monitoring,
    /// Delay in ms, −1000 to 1000.
    pub sync_offset_ms: f64,
    /// Present in every scene.
    #[serde(default)]
    pub global: bool,
    /// Effects in order.
    pub effects: Vec<AudioEffect>,
}

/// `channel.monitoring`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Monitoring {
    /// Program mix only.
    #[default]
    Off,
    /// Monitor only, not in the program mix.
    Monitor,
    /// Monitor and program mix.
    MonitorAndOutput,
    /// Unknown value.
    #[serde(other)]
    Unknown,
}

/// One audio effect.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioEffect {
    /// Effect id.
    pub id: EffectId,
    /// Name in the chain.
    pub name: String,
    /// `false` bypasses the effect.
    pub enabled: bool,
    /// Effect type and parameters.
    pub kind: AudioEffectKind,
}

#[derive(Deserialize)]
struct AudioEffectBase {
    id: EffectId,
    name: String,
    enabled: bool,
}

impl<'de> Deserialize<'de> for AudioEffect {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let base: AudioEffectBase = nested(&value)?;
        Ok(Self {
            id: base.id,
            name: base.name,
            enabled: base.enabled,
            kind: nested(&value)?,
        })
    }
}

/// Audio effect type and parameters.
#[derive(Debug, Clone, PartialEq)]
pub enum AudioEffectKind {
    /// `eq-band`.
    EqBand(EqBand),
    /// `compressor`.
    Compressor(Compressor),
    /// `noise-gate`.
    NoiseGate(NoiseGate),
    /// `limiter`.
    Limiter(Limiter),
    /// `high-pass`.
    HighPass(HighPass),
    /// A type this Bridge does not know. Bypassed.
    Unknown {
        /// The `type` string.
        kind: String,
    },
}

tagged_union!(AudioEffectKind, "type", {
    "eq-band" => EqBand(EqBand) in parameters,
    "compressor" => Compressor(Compressor) in parameters,
    "noise-gate" => NoiseGate(NoiseGate) in parameters,
    "limiter" => Limiter(Limiter) in parameters,
    "high-pass" => HighPass(HighPass) in parameters,
});

/// `eq-band` parameters.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EqBand {
    /// Filter shape.
    pub filter: EqFilter,
    /// Center or corner frequency.
    pub frequency_hz: f64,
    /// Gain in dB.
    pub gain_db: f64,
    /// Q factor.
    pub q: f64,
}

/// `eq-band.filter`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EqFilter {
    /// Bell.
    Peaking,
    /// Low shelf.
    Lowshelf,
    /// High shelf.
    Highshelf,
    /// Notch.
    Notch,
    /// Unknown value.
    #[serde(other)]
    Unknown,
}

/// `compressor` parameters.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Compressor {
    /// Threshold in dB.
    pub threshold_db: f64,
    /// Knee in dB.
    pub knee_db: f64,
    /// Ratio, for example 4 for 4:1.
    pub ratio: f64,
    /// Attack in ms.
    pub attack_ms: f64,
    /// Release in ms.
    pub release_ms: f64,
    /// Makeup gain in dB.
    pub makeup_db: f64,
}

/// `noise-gate` parameters.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoiseGate {
    /// Threshold in dB.
    pub threshold_db: f64,
    /// Attack in ms.
    pub attack_ms: f64,
    /// Hold in ms.
    pub hold_ms: f64,
    /// Release in ms.
    pub release_ms: f64,
    /// Attenuation when closed, in dB.
    pub range_db: f64,
}

/// `limiter` parameters.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Limiter {
    /// Ceiling in dB.
    pub ceiling_db: f64,
    /// Release in ms.
    pub release_ms: f64,
    /// Lookahead in ms.
    pub lookahead_ms: f64,
}

/// `high-pass` parameters.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HighPass {
    /// Corner frequency.
    pub frequency_hz: f64,
    /// Q factor.
    pub q: f64,
}
