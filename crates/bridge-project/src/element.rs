//! `scene.elements[]`: what Program Output draws, bottom to top.

use bridge_contract::SourceId;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

use crate::effect::ElementEffect;
use crate::element_settings::{
    CameraSettings, ImageSettings, ScreenSettings, ShapeSettings, TextSettings, VideoSettings,
};
use crate::ids::{ChannelId, ElementId, GroupId};
use crate::tagged::{nested, tagged_union};

/// One layer of a scene.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneElement {
    /// Element id, unique inside the scene.
    pub id: ElementId,
    /// Name in the layer list.
    pub name: String,
    /// Group the element belongs to.
    pub parent_group_id: Option<GroupId>,
    /// Position and size on the output frame.
    pub transform: Transform2D,
    /// Fraction cut from each edge.
    pub crop: Crop,
    /// Opacity and blend mode.
    pub appearance: Appearance,
    /// Effects in the order they apply.
    pub effects: Vec<ElementEffect>,
    /// `false` hides the element. It stays in the list.
    pub visibility: bool,
    /// Editor lock. Bridge ignores it.
    pub locked: bool,
    /// What the element shows.
    pub kind: ElementKind,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ElementBase {
    id: ElementId,
    name: String,
    parent_group_id: Option<GroupId>,
    transform: Transform2D,
    crop: Crop,
    appearance: Appearance,
    effects: Vec<ElementEffect>,
    visibility: bool,
    locked: bool,
}

impl<'de> Deserialize<'de> for SceneElement {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let base: ElementBase = nested(&value)?;
        let kind: ElementKind = nested(&value)?;
        Ok(Self {
            id: base.id,
            name: base.name,
            parent_group_id: base.parent_group_id,
            transform: base.transform,
            crop: base.crop,
            appearance: base.appearance,
            effects: base.effects,
            visibility: base.visibility,
            locked: base.locked,
            kind,
        })
    }
}

impl SceneElement {
    /// Source the element draws, when it has one.
    pub fn source_id(&self) -> Option<&SourceId> {
        match &self.kind {
            ElementKind::Camera(element) => Some(&element.source_id),
            ElementKind::Screen(element) => Some(&element.source_id),
            ElementKind::Image(element) => Some(&element.source_id),
            ElementKind::Video(element) => Some(&element.source_id),
            ElementKind::Text(element) => Some(&element.source_id),
            ElementKind::Shape(element) => Some(&element.source_id),
            ElementKind::Browser(element) | ElementKind::Animation(element) => Some(&element.source_id),
            ElementKind::AudioVisual(_) | ElementKind::Overlay(_) | ElementKind::Unknown { .. } => None,
        }
    }
}

/// Element type and its settings.
#[derive(Debug, Clone, PartialEq)]
pub enum ElementKind {
    /// `camera`.
    Camera(SourceBacked<CameraSettings>),
    /// `screen`.
    Screen(SourceBacked<ScreenSettings>),
    /// `image`.
    Image(SourceBacked<ImageSettings>),
    /// `video`.
    Video(SourceBacked<VideoSettings>),
    /// `text`.
    Text(SourceBacked<TextSettings>),
    /// `shape`.
    Shape(SourceBacked<ShapeSettings>),
    /// `browser`. Settings are empty.
    Browser(SourceRef),
    /// `animation`. Settings are empty.
    Animation(SourceRef),
    /// `audioVisual`: an audio meter bound to a mixer channel.
    AudioVisual(ChannelRef),
    /// `overlay`: lower third, alert, counter.
    Overlay(OverlayElement),
    /// A type this Bridge does not know. Program Output skips it.
    Unknown {
        /// The `type` string.
        kind: String,
    },
}

tagged_union!(ElementKind, "type", {
    "camera" => Camera(SourceBacked<CameraSettings>),
    "screen" => Screen(SourceBacked<ScreenSettings>),
    "image" => Image(SourceBacked<ImageSettings>),
    "video" => Video(SourceBacked<VideoSettings>),
    "text" => Text(SourceBacked<TextSettings>),
    "shape" => Shape(SourceBacked<ShapeSettings>),
    "browser" => Browser(SourceRef),
    "animation" => Animation(SourceRef),
    "audioVisual" => AudioVisual(ChannelRef),
    "overlay" => Overlay(OverlayElement),
});

/// An element drawn from a source, with type-specific settings.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceBacked<S> {
    /// Source the element draws.
    pub source_id: SourceId,
    /// Type-specific settings.
    pub settings: S,
}

/// An element drawn from a source, without settings.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceRef {
    /// Source the element draws.
    pub source_id: SourceId,
}

/// An element bound to a mixer channel.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelRef {
    /// Mixer channel.
    pub channel_id: ChannelId,
}

/// `overlay` element. Its content is free-form until Bridge draws overlays.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OverlayElement {
    /// `lower-third`, `alert`, `counter`, `custom`, or a newer kind.
    pub overlay_kind: String,
    /// Kind-specific content.
    pub content: Map<String, Value>,
    /// Scene animations attached to the overlay.
    #[serde(default)]
    pub animations: Vec<Value>,
}

/// Position and size of an element on the output frame, in output pixels.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(clippy::struct_excessive_bools)]
pub struct Transform2D {
    /// Anchor point x.
    pub x: f64,
    /// Anchor point y.
    pub y: f64,
    /// Width before scale.
    pub width: f64,
    /// Height before scale.
    pub height: f64,
    /// Horizontal scale.
    pub scale_x: f64,
    /// Vertical scale.
    pub scale_y: f64,
    /// Rotation in degrees.
    pub rotation: f64,
    /// Anchor as a fraction of the width, 0 to 1.
    pub anchor_x: f64,
    /// Anchor as a fraction of the height, 0 to 1.
    pub anchor_y: f64,
    /// Mirror horizontally.
    pub flip_x: bool,
    /// Mirror vertically.
    pub flip_y: bool,
    /// Editor constraint. Bridge ignores it.
    pub keep_aspect_ratio: bool,
}

/// Fraction of the source cut from each edge, 0 to 1.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct Crop {
    /// Left edge.
    pub left: f64,
    /// Right edge.
    pub right: f64,
    /// Top edge.
    pub top: f64,
    /// Bottom edge.
    pub bottom: f64,
}

/// Opacity and blend mode of an element or a group.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Appearance {
    /// 0 to 1.
    pub opacity: f64,
    /// Absent means normal.
    pub blend_mode: Option<BlendMode>,
}

/// How an element mixes with what is below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BlendMode {
    /// `normal`.
    Normal,
    /// `multiply`.
    Multiply,
    /// `screen`.
    Screen,
    /// `add`.
    Add,
    /// A mode this Bridge does not know. Drawn as normal.
    #[serde(other)]
    Unknown,
}
