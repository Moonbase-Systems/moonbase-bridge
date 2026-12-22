//! The scene preview: a second picture of another scene than Program's. Added in 1.20.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::SceneId;

/// Payload of `preview.setScene`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PreviewSetScene {
    /// The scene `GET /preview.mjpeg` shows, `null` for none.
    pub scene_id: Option<SceneId>,
}
