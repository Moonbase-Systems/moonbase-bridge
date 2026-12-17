//! `settings` of each element type.
//!
//! Every enum of plain strings has an `Unknown` value. A new value in Studio then reads as
//! unknown instead of rejecting the document.

use bridge_contract::SourceId;
use serde::{Deserialize, Deserializer};

/// Fit and mask settings shared by camera, screen, image, and video elements.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisualFit {
    /// How the source fills the element box.
    pub fit_mode: FitMode,
    /// Corner radius in output pixels.
    pub corner_radius: f64,
    /// Source used as a mask.
    pub mask_source_id: Option<SourceId>,
}

/// How a source fills the element box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FitMode {
    /// Whole source visible, letterboxed.
    Contain,
    /// Box filled, source cropped.
    Cover,
    /// Box filled, source stretched.
    Fill,
    /// Source at its own size.
    None,
    /// A mode this Bridge does not know.
    #[serde(other)]
    Unknown,
}

/// `camera` element settings.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraSettings {
    /// Fit and mask.
    #[serde(flatten)]
    pub fit: VisualFit,
    /// Mirror the picture.
    pub mirror: bool,
    /// Preferred aspect ratio, for example `16:9`.
    pub preferred_aspect_ratio: Option<String>,
}

/// `screen` element settings.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenSettings {
    /// Fit and mask.
    #[serde(flatten)]
    pub fit: VisualFit,
    /// Draw the cursor.
    pub show_cursor: bool,
}

/// `image` element settings.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageSettings {
    /// Fit and mask.
    #[serde(flatten)]
    pub fit: VisualFit,
    /// Smooth scaling instead of nearest neighbor.
    pub smoothing: bool,
}

/// `video` element settings.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(clippy::struct_excessive_bools)]
pub struct VideoSettings {
    /// Fit and mask.
    #[serde(flatten)]
    pub fit: VisualFit,
    /// Start again at the end.
    #[serde(rename = "loop")]
    pub looping: bool,
    /// Play when the scene shows.
    pub autoplay: bool,
    /// Restart when the scene becomes active.
    pub restart_on_scene_activate: bool,
    /// 1 is normal speed.
    pub playback_rate: f64,
    /// Mute the file's audio. Bridge does not read it: the sound of a video layer has its own mixer
    /// channel, and its volume and mute are the channel's.
    pub muted: bool,
    /// 0 to 1. Not read either, for the same reason.
    pub volume: f64,
    /// Start position in seconds.
    pub start_time: f64,
    /// End position in seconds. Absent means the end of the file.
    pub end_time: Option<f64>,
}

/// `text` element settings.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(clippy::struct_excessive_bools)]
pub struct TextSettings {
    /// The text.
    pub text: String,
    /// CSS font family.
    pub font_family: String,
    /// Size in output pixels.
    pub font_size: f64,
    /// `400`, `bold`, …
    pub font_weight: FontWeight,
    /// Normal or italic.
    pub font_style: FontStyle,
    /// CSS color.
    pub color: String,
    /// Horizontal alignment.
    pub text_align: TextAlign,
    /// Vertical alignment.
    pub vertical_align: VerticalAlign,
    /// Multiple of the font size.
    pub line_height: f64,
    /// Extra space between letters in pixels.
    pub letter_spacing: f64,
    /// Wrap at the box width.
    pub wrap: bool,
    /// What happens to text past the box.
    pub overflow: TextOverflow,
    /// Line limit.
    pub max_lines: Option<u32>,
    /// CSS color behind the text.
    pub background_color: Option<String>,
    /// 0 to 1.
    pub background_opacity: f64,
    /// Padding in pixels.
    pub padding: f64,
    /// CSS color of the outline.
    pub stroke_color: Option<String>,
    /// Outline width in pixels.
    pub stroke_width: f64,
    /// Drop shadow.
    pub shadow: Option<TextShadow>,
    /// Underline.
    #[serde(default)]
    pub underline: bool,
    /// Strike through.
    #[serde(default)]
    pub strikethrough: bool,
    /// Box follows the text, or stays fixed.
    #[serde(default)]
    pub sizing: TextSizing,
}

/// CSS font weight, as a number or a keyword.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum FontWeight {
    /// `400`, `700`, …
    Number(f64),
    /// `normal`, `bold`, …
    Named(String),
}

/// `fontStyle`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FontStyle {
    /// `normal`.
    Normal,
    /// `italic`.
    Italic,
    /// Unknown value.
    #[serde(other)]
    Unknown,
}

/// `textAlign`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TextAlign {
    /// `left`.
    Left,
    /// `center`.
    Center,
    /// `right`.
    Right,
    /// Unknown value.
    #[serde(other)]
    Unknown,
}

/// `verticalAlign`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VerticalAlign {
    /// `top`.
    Top,
    /// `middle`.
    Middle,
    /// `bottom`.
    Bottom,
    /// Unknown value.
    #[serde(other)]
    Unknown,
}

/// `overflow`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TextOverflow {
    /// `clip`.
    Clip,
    /// `ellipsis`.
    Ellipsis,
    /// `visible`.
    Visible,
    /// Unknown value.
    #[serde(other)]
    Unknown,
}

/// `sizing`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TextSizing {
    /// The box follows the text. Studio's default.
    #[default]
    Dynamic,
    /// The box keeps its size.
    Fixed,
    /// Unknown value.
    #[serde(other)]
    Unknown,
}

/// Text drop shadow.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextShadow {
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

/// `shape` element settings.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShapeSettings {
    /// Shape.
    pub shape_type: ShapeType,
    /// CSS fill color. Absent means no fill.
    pub fill_color: Option<String>,
    /// 0 to 1.
    pub fill_opacity: f64,
    /// CSS outline color.
    pub stroke_color: Option<String>,
    /// Outline width in pixels.
    pub stroke_width: f64,
    /// Corner radius in pixels.
    pub corner_radius: f64,
    /// Gradient fill. Replaces `fill_color` when present.
    pub gradient: Option<Gradient>,
}

/// `shapeType`. Studio reads the old `line` as `triangle`, and so does Bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShapeType {
    /// `rectangle`.
    Rectangle,
    /// `ellipse`.
    Ellipse,
    /// `triangle`, also the old `line`.
    Triangle,
    /// Unknown value.
    Unknown,
}

impl<'de> Deserialize<'de> for ShapeType {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        Ok(match name.as_str() {
            "rectangle" => Self::Rectangle,
            "ellipse" => Self::Ellipse,
            "triangle" | "line" => Self::Triangle,
            _ => Self::Unknown,
        })
    }
}

/// Gradient fill of a shape.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Gradient {
    /// Linear or radial.
    #[serde(rename = "type")]
    pub kind: GradientKind,
    /// Angle in degrees, for a linear gradient.
    pub angle: f64,
    /// At least one stop.
    pub stops: Vec<GradientStop>,
}

/// Gradient type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GradientKind {
    /// `linear`.
    Linear,
    /// `radial`.
    Radial,
    /// Unknown value.
    #[serde(other)]
    Unknown,
}

/// One gradient stop.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct GradientStop {
    /// 0 to 1.
    pub offset: f64,
    /// CSS color.
    pub color: String,
}
