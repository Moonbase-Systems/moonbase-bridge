//! `element.effects[]`.

use bridge_contract::SourceId;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::ids::{AssetId, EffectId};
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
    /// `luma-key`.
    LumaKey(LumaKey),
    /// `pixelate`.
    Pixelate(Pixelate),
    /// `vignette`.
    Vignette(Vignette),
    /// `feather`.
    Feather(Feather),
    /// `glow`.
    Glow(Glow),
    /// `lut`.
    Lut(Lut),
    /// `duotone`.
    Duotone(Duotone),
    /// `backdrop-blur`.
    BackdropBlur(BackdropBlur),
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
    "luma-key" => LumaKey(LumaKey) in parameters,
    "pixelate" => Pixelate(Pixelate) in parameters,
    "vignette" => Vignette(Vignette) in parameters,
    "feather" => Feather(Feather) in parameters,
    "glow" => Glow(Glow) in parameters,
    "lut" => Lut(Lut) in parameters,
    "duotone" => Duotone(Duotone) in parameters,
    "backdrop-blur" => BackdropBlur(BackdropBlur) in parameters,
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
    /// How the distance from the key is measured.
    #[serde(default)]
    pub mode: ChromaKeyMode,
}

/// `chroma-key.mode`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChromaKeyMode {
    /// By the color difference, without the brightness.
    #[default]
    Chroma,
    /// By all three channels.
    Color,
    /// Unknown value.
    #[serde(other)]
    Unknown,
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

/// `luma-key` parameters.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct LumaKey {
    /// 0 to 1. Pixels darker than this become transparent.
    pub threshold: f64,
    /// 0 to 1.
    pub smoothness: f64,
    /// Remove the bright pixels instead.
    pub inverted: bool,
}

impl Default for LumaKey {
    fn default() -> Self {
        Self {
            threshold: 0.1,
            smoothness: 0.1,
            inverted: false,
        }
    }
}

/// `pixelate` parameters.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct Pixelate {
    /// Side of a block in output pixels, 1 to 256.
    pub size: f64,
}

impl Default for Pixelate {
    fn default() -> Self {
        Self { size: 12.0 }
    }
}

/// `vignette` parameters.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct Vignette {
    /// 0 to 1.
    pub strength: f64,
    /// 0 to 1.
    pub size: f64,
    /// 0 to 1.
    pub softness: f64,
}

impl Default for Vignette {
    fn default() -> Self {
        Self {
            strength: 0.5,
            size: 0.5,
            softness: 0.5,
        }
    }
}

/// `feather` parameters.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct Feather {
    /// Width of the soft edge in box pixels, 0 to 500.
    pub amount: f64,
}

impl Default for Feather {
    fn default() -> Self {
        Self { amount: 24.0 }
    }
}

/// `glow` parameters.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct Glow {
    /// CSS color.
    pub color: String,
    /// Blur radius in pixels, 0 to 200.
    pub blur: f64,
    /// 0 to 4.
    pub strength: f64,
    /// 0 to 1.
    pub opacity: f64,
}

impl Default for Glow {
    fn default() -> Self {
        Self {
            color: "#ffffff".to_owned(),
            blur: 12.0,
            strength: 1.5,
            opacity: 1.0,
        }
    }
}

/// `lut` parameters.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Lut {
    /// The `.cube` file, an asset of type `other`. `None` until the operator picked one.
    pub asset_id: Option<AssetId>,
    /// 0 to 1.
    pub intensity: f64,
}

impl Default for Lut {
    fn default() -> Self {
        Self {
            asset_id: None,
            intensity: 1.0,
        }
    }
}

/// `duotone` parameters.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Duotone {
    /// CSS color of black.
    pub shadow_color: String,
    /// CSS color of white.
    pub highlight_color: String,
    /// 0 to 1.
    pub amount: f64,
}

impl Default for Duotone {
    fn default() -> Self {
        Self {
            shadow_color: "#1b1464".to_owned(),
            highlight_color: "#ffd166".to_owned(),
            amount: 1.0,
        }
    }
}

/// `backdrop-blur` parameters.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct BackdropBlur {
    /// Standard deviation of the blur of the frame under the element, in pixels, 0 to 200.
    pub radius: f64,
}

impl Default for BackdropBlur {
    fn default() -> Self {
        Self { radius: 24.0 }
    }
}
