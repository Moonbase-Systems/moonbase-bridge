//! Live control of the mix: values a hand on a fader changes many times a second. Added in 1.21.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The strip `mixer.set` changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MixerTarget {
    /// The channel `channelId`.
    Channel,
    /// The master bus.
    Master,
    /// The overlay sound bus.
    Overlay,
}

/// Body of `mixer.set`. Added in 1.21.
///
/// Changes what the mixer plays, not the document. A value holds until the document gives this
/// field of this strip another value, or a `session.load`. An omitted field stays as it is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MixerSet {
    /// The strip to change.
    pub target: MixerTarget,
    /// The mixer channel, with `target` `channel` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    /// Input gain in dB, −24…24. Channels only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trim_db: Option<f64>,
    /// Fader in dB, −60…12. Channels and the overlay bus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fader_db: Option<f64>,
    /// Linear volume, 0…1. The master only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<f64>,
    /// −1 left to 1 right. Channels only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pan: Option<f64>,
    /// Silences the strip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub muted: Option<bool>,
}
