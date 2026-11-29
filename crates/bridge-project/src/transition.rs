//! `project.transitions[]`.

use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::ids::TransitionId;
use crate::tagged::{nested, tagged_union};

/// A transition between scenes on Program.
#[derive(Debug, Clone, PartialEq)]
pub struct Transition {
    /// Transition id.
    pub id: TransitionId,
    /// Length in ms.
    pub duration_ms: f64,
    /// CSS easing name.
    pub easing: String,
    /// Transition type and settings.
    pub kind: TransitionKind,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TransitionBase {
    id: TransitionId,
    duration_ms: f64,
    easing: String,
}

impl<'de> Deserialize<'de> for Transition {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let base: TransitionBase = nested(&value)?;
        Ok(Self {
            id: base.id,
            duration_ms: base.duration_ms,
            easing: base.easing,
            kind: nested(&value)?,
        })
    }
}

/// Transition type and settings.
#[derive(Debug, Clone, PartialEq)]
pub enum TransitionKind {
    /// `cut`.
    Cut,
    /// `fade`.
    Fade(Fade),
    /// `dissolve`.
    Dissolve(Dissolve),
    /// `slide`.
    Slide(Slide),
    /// `zoom`.
    Zoom(Zoom),
    /// A type this Bridge does not know. Played as a cut.
    Unknown {
        /// The `type` string.
        kind: String,
    },
}

tagged_union!(TransitionKind, "type", {
    "cut" => Cut,
    "fade" => Fade(Fade) in settings,
    "dissolve" => Dissolve(Dissolve) in settings,
    "slide" => Slide(Slide) in settings,
    "zoom" => Zoom(Zoom) in settings,
});

/// `fade` settings.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Fade {
    /// Curve hint.
    pub curve: Option<FadeCurve>,
}

/// `fade.curve`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FadeCurve {
    /// `linear`.
    Linear,
    /// `ease-in`.
    EaseIn,
    /// `ease-out`.
    EaseOut,
    /// `ease-in-out`.
    EaseInOut,
    /// Unknown value.
    #[serde(other)]
    Unknown,
}

/// `dissolve` settings.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Dissolve {
    /// 0 to 1.
    pub soft_edge: Option<f64>,
}

/// `slide` settings.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Slide {
    /// Direction the new scene comes from.
    pub direction: SlideDirection,
}

/// `slide.direction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SlideDirection {
    /// `left`.
    Left,
    /// `right`.
    Right,
    /// `up`.
    Up,
    /// `down`.
    Down,
    /// Unknown value.
    #[serde(other)]
    Unknown,
}

/// `zoom` settings.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Zoom {
    /// Scale at the start.
    pub scale: f64,
}
