//! `element.effects[]`.

use bridge_contract::SourceId;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::ids::EffectId;
use crate::tagged::{nested, tagged_union};

/// One effect on an element.
#[derive(Debug, Clone, PartialEq)]
pub struct ElementEffect {
    /// Effect id.
    pub id: EffectId,
    /// Name in the effect list.
    pub name: String,
    /// `false` keeps the effect in the list without applying it.
    pub enabled: bool,
    /// Effect type and parameters.
    pub kind: EffectKind,
}

#[derive(Deserialize)]
struct EffectBase {
    id: EffectId,
    name: String,
    enabled: bool,
}

impl<'de> Deserialize<'de> for ElementEffect {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let base: EffectBase = nested(&value)?;
        Ok(Self {
            id: base.id,
            name: base.name,
            enabled: base.enabled,
            kind: nested(&value)?,
        })
    }
}

/// Effect type and parameters.
#[derive(Debug, Clone, PartialEq)]
pub enum EffectKind {
    /// `chroma-key`.
    ChromaKey(ChromaKey),
    /// `color-correction`.
    ColorCorrection(ColorCorrection),
    /// `blur`.
    Blur(Blur),
    /// `sharpen`.
    Sharpen(Sharpen),
    /// `mask`.
    Mask(Mask),
    /// `shadow`.
    Shadow(Shadow),
    /// `outline`.
    Outline(Outline),
    /// A type this Bridge does not know. It is not applied.
    Unknown {
        /// The `type` string.
        kind: String,
    },
}

tagged_union!(EffectKind, "type", {
    "chroma-key" => ChromaKey(ChromaKey) in parameters,
    "color-correction" => ColorCorrection(ColorCorrection) in parameters,
    "blur" => Blur(Blur) in parameters,
    "sharpen" => Sharpen(Sharpen) in parameters,
    "mask" => Mask(Mask) in parameters,
    "shadow" => Shadow(Shadow) in parameters,
    "outline" => Outline(Outline) in parameters,
});

/// `chroma-key` parameters.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChromaKey {
    /// CSS color that becomes transparent.
    pub key_color: String,
    /// 0 to 1.
    pub similarity: f64,
    /// 0 to 1.
    pub smoothness: f64,
    /// 0 to 1.
    pub spill: f64,
}

/// `color-correction` parameters.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ColorCorrection {
    /// −1 to 1.
    pub brightness: f64,
    /// −1 to 1.
    pub contrast: f64,
    /// −1 to 1.
    pub saturation: f64,
    /// Degrees, −180 to 180.
    pub hue: f64,
    /// 0.1 to 3.
    pub gamma: f64,
    /// −1 to 1.
    pub temperature: f64,
}

/// `blur` parameters.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Blur {
    /// Radius in pixels.
    pub radius: f64,
}

/// `sharpen` parameters.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Sharpen {
    /// 0 to 2.
    pub strength: f64,
}

/// `mask` parameters.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Mask {
    /// Source used as the mask.
    pub source_id: SourceId,
    /// Which channel of the mask counts.
    pub mode: MaskMode,
    /// Invert the mask.
    pub inverted: bool,
}

/// `mask.mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MaskMode {
    /// Alpha channel.
    Alpha,
    /// Brightness.
    Luminance,
    /// Unknown value.
    #[serde(other)]
    Unknown,
}

/// `shadow` parameters.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Shadow {
    /// CSS color.
    pub color: String,
    /// Horizontal offset in pixels.
    pub offset_x: f64,
    /// Vertical offset in pixels.
    pub offset_y: f64,
    /// Blur radius in pixels.
    pub blur: f64,
    /// 0 to 1.
    pub opacity: f64,
}

/// `outline` parameters.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Outline {
    /// CSS color.
    pub color: String,
    /// Width in pixels.
    pub width: f64,
    /// 0 to 1.
    pub opacity: f64,
}
