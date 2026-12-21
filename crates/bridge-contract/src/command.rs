//! Command payloads Studio sends to Bridge.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::device::DeviceKind;
use crate::error::{ErrorCode, ErrorPayload};
use crate::ids::{SceneId, SourceId};

/// Project document as JSON.
///
/// The schema does not describe the document. Studio owns that type, and Bridge parses it
/// with `bridge-project`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct ProjectBlob(pub Map<String, Value>);

impl ProjectBlob {
    /// Accepts an object that contains a numeric `formatVersion`.
    ///
    /// A cheap envelope check. `bridge-project` decides which numbers it reads.
    pub fn require_format_version(&self) -> Result<(), ErrorPayload> {
        if matches!(self.0.get("formatVersion"), Some(Value::Number(_))) {
            Ok(())
        } else {
            Err(ErrorPayload {
                code: ErrorCode::InvalidProject,
                message: "project must be an object with a numeric formatVersion".to_owned(),
                details: None,
            })
        }
    }
}

/// Body of `session.load`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SessionLoad {
    /// Revision Studio assigns to this document.
    pub revision: u64,
    /// Whole project file.
    pub project: ProjectBlob,
}

/// Body of `project.update`.
///
/// Carries the whole document after a committed edit. Undo does not travel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectUpdate {
    /// Revision of `project`.
    pub revision: u64,
    /// Revision Bridge must already have loaded. A mismatch is `revision_conflict`.
    pub base_revision: u64,
    /// Whole project file after the edit.
    pub project: ProjectBlob,
}

/// Body of `program.setScene`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProgramSetScene {
    /// Scene that becomes Program.
    pub scene_id: SceneId,
    /// Keep the director in `auto`. A scene the director evaluates becomes Program as a new shot of
    /// the director; any other scene pauses it (`director.state.paused`). Absent or `false`: an
    /// accepted command turns the director to `manual`. Added in 1.17.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_auto: bool,
}

/// Body of `devices.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DevicesList {
    /// Kinds to include. Omitted means every kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kinds: Option<Vec<DeviceKind>>,
}

/// What `media.control` does to a film.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MediaAction {
    /// Let the film run. After a stop or a pause it goes on, and an ended film starts again.
    Play,
    /// Freeze the picture and the sound where they are.
    Pause,
    /// Go back to the first frame and hold there.
    Stop,
    /// Start from the beginning and play.
    Restart,
}

/// Body of `media.control`. Added in 1.12.
///
/// Acts on an `animation` source whose `mediaKind` is `video` and that has a file digest. Any other
/// source is `invalid_payload`. Play, pause and stop are idempotent. Each `restart` starts again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MediaControl {
    /// Source to act on. It need not be in Program: the hold is stored and applied when the film opens.
    pub source_id: SourceId,
    /// What to do.
    pub action: MediaAction,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn project_requires_numeric_format_version() {
        let ok = ProjectBlob(json!({ "formatVersion": 4 }).as_object().expect("object").clone());
        assert!(ok.require_format_version().is_ok());

        let missing = ProjectBlob(json!({ "project": {} }).as_object().expect("object").clone());
        assert_eq!(
            missing.require_format_version().expect_err("missing").code,
            ErrorCode::InvalidProject
        );

        let stringy = ProjectBlob(json!({ "formatVersion": "4" }).as_object().expect("object").clone());
        assert_eq!(
            stringy.require_format_version().expect_err("string").code,
            ErrorCode::InvalidProject
        );
    }

    #[test]
    fn command_fields_are_camel_case() {
        let update = ProjectUpdate {
            revision: 4,
            base_revision: 3,
            project: ProjectBlob(json!({ "formatVersion": 4 }).as_object().expect("object").clone()),
        };
        let value = serde_json::to_value(update).expect("serialize");
        assert_eq!(value["baseRevision"], 3);
        assert!(value.get("base_revision").is_none());
    }
}

/// Body of `overlay.voice.start`. Added in 1.6.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OverlayVoiceStart {
    /// Studio's id for this voice, unique while it plays.
    pub instance_id: String,
    /// Asset id from the loaded document (an audio asset with `sha256`).
    pub asset_id: String,
    /// Gain in dB, −24…12.
    pub volume_db: f64,
    /// Silences the voice without stopping it.
    pub muted: bool,
    /// Play again from `startTimeSec` when the end is reached.
    #[serde(rename = "loop")]
    pub looping: bool,
    /// Playback speed, 0.25…4.
    pub playback_rate: f64,
    /// Where in the file the voice starts, in seconds.
    pub start_time_sec: f64,
    /// Where in the file the voice ends, in seconds. Absent plays to the end of the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_time_sec: Option<f64>,
}

/// Body of `overlay.voice.stop`. Added in 1.6.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OverlayVoiceStop {
    /// Voice to stop.
    pub instance_id: String,
}

/// Body of `overlay.voice.gain`. Added in 1.6.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OverlayVoiceGain {
    /// Voice to change.
    pub instance_id: String,
    /// Gain in dB, −24…12.
    pub volume_db: f64,
    /// Silences the voice without stopping it.
    pub muted: bool,
}
