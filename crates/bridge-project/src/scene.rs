//! `project.scenes[]`.

use bridge_contract::SceneId;
use serde::Deserialize;

use crate::element::{Appearance, SceneElement, Transform2D};
use crate::ids::{AssetId, ElementId, GroupId, TransitionId};
use crate::tagged::tagged_union;

/// One scene. Program Output draws one scene at a time.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Scene {
    /// Scene id.
    pub id: SceneId,
    /// Name in the scene list.
    pub name: String,
    /// Scene settings.
    pub settings: SceneSettings,
    /// What is under every element.
    pub background: SceneBackground,
    /// Layers. Index 0 is drawn first, at the bottom.
    pub elements: Vec<SceneElement>,
    /// Element groups.
    pub groups: Vec<SceneGroup>,
}

impl Scene {
    /// Element by id.
    pub fn element(&self, id: &ElementId) -> Option<&SceneElement> {
        self.elements.iter().find(|element| &element.id == id)
    }
}

/// `scene.settings`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SceneSettings {
    /// Transition used when this scene goes to Program.
    pub default_transition_id: Option<TransitionId>,
    /// Whether the director may put this scene on Program. Absent reads as not available.
    #[serde(default)]
    pub director: SceneDirector,
}

/// `scene.settings.director`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct SceneDirector {
    /// The director may choose this scene.
    pub enabled: bool,
}

/// `scene.background`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SceneBackground {
    /// `none`: transparent, drawn as black on Program.
    None,
    /// `color`.
    Color(ColorBackground),
    /// `image`.
    Image(ImageBackground),
    /// A kind this Bridge does not know. Drawn as `none`.
    Unknown {
        /// The `kind` string.
        kind: String,
    },
}

tagged_union!(SceneBackground, "kind", {
    "none" => None,
    "color" => Color(ColorBackground),
    "image" => Image(ImageBackground),
});

/// `background` with `kind: color`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ColorBackground {
    /// CSS color.
    pub color: String,
}

/// `background` with `kind: image`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageBackground {
    /// Asset with the picture.
    pub asset_id: AssetId,
}

/// `scene.groups[]`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SceneGroup {
    /// Group id.
    pub id: GroupId,
    /// Name in the layer list.
    pub name: String,
    /// Members. Their order in the scene is still the index in `elements`.
    pub element_ids: Vec<ElementId>,
    /// Group transform.
    pub transform: Transform2D,
    /// Group opacity and blend mode.
    pub appearance: Appearance,
}
