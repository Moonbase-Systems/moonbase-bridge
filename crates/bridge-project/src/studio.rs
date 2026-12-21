//! `project.studio`: the virtual studio Studio draws in 3D. Bridge reads it for the director.
//!
//! Bridge never computes geometry. Studio writes the people a camera shows into
//! `target.personIds`, also when the target is automatic.
//!
//! Axes: the point (0, 0) is a corner of the room, `x` grows to `room.width` and `z` to
//! `room.depth`. `rotationDeg` 0 looks toward `+x` and 90 toward `+z`.

use bridge_contract::{SceneId, SourceId};
use serde::Deserialize;

use crate::ids::{ChannelId, MicrophoneId, PersonId, StudioCameraId};
use crate::project::Project;

/// `project.studio`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VirtualStudio {
    /// The room, in metres.
    pub room: Room,
    /// Fixed cameras. Each is tied to one camera source.
    pub cameras: Vec<StudioCamera>,
    /// People in the room.
    pub people: Vec<Person>,
    /// Microphones, one per speaker.
    pub microphones: Vec<Microphone>,
}

/// `studio.room`, in metres. Studio only today: the director does not read geometry.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Room {
    /// Along `x`.
    pub width: f64,
    /// Along `z`.
    pub depth: f64,
}

/// A point on the floor, in metres. (0, 0) is a corner of the room.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct FloorPoint {
    /// Along the width.
    pub x: f64,
    /// Along the depth.
    pub z: f64,
}

/// `studio.cameras[]`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StudioCamera {
    /// Camera id.
    pub id: StudioCameraId,
    /// Name shown in Studio.
    pub name: String,
    /// Camera source of the project. May be missing: a `ProjectIssue`.
    pub source_id: SourceId,
    /// Studio only today; the director does not read geometry.
    pub position: FloorPoint,
    /// Lens height in metres. Studio only today; the director does not read geometry.
    pub height: f64,
    /// Studio only today; the director does not read geometry.
    pub rotation_deg: f64,
    /// Studio only today; the director does not read geometry.
    pub fov_deg: f64,
    /// Kind of shot.
    pub shot: CameraShot,
    /// 1 to 5 in Studio. Bridge reads any small integer and clamps where it uses it.
    pub priority: u8,
    /// People the camera shows.
    pub target: CameraTarget,
}

/// `camera.shot`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraShot {
    /// Close-up.
    Close,
    /// Medium shot.
    Medium,
    /// Wide shot.
    Wide,
    /// A value from a newer Studio.
    #[serde(other)]
    Unknown,
}

/// `camera.target`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraTarget {
    /// Who sets `person_ids`.
    pub mode: TargetMode,
    /// People the camera shows. May name a person that is gone: a `ProjectIssue`.
    pub person_ids: Vec<PersonId>,
}

/// `camera.target.mode`. Only Studio uses it; Bridge reads `person_ids` in both modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetMode {
    /// Studio fills `person_ids` from the camera cone.
    Auto,
    /// The operator chose the people.
    Manual,
    /// A value from a newer Studio.
    #[serde(other)]
    Unknown,
}

/// `studio.people[]`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Person {
    /// Person id.
    pub id: PersonId,
    /// Name shown in Studio.
    pub name: String,
    /// Studio only today; the director does not read geometry.
    pub position: FloorPoint,
    /// Studio only today; the director does not read geometry.
    pub rotation_deg: f64,
}

/// `studio.microphones[]`. One microphone per speaker.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Microphone {
    /// Microphone id.
    pub id: MicrophoneId,
    /// Name shown in Studio.
    pub name: String,
    /// Mixer channel the microphone feeds. May be missing: a `ProjectIssue`.
    pub channel_id: ChannelId,
    /// Who speaks into it. May name a person that is gone: a `ProjectIssue`.
    pub person_id: Option<PersonId>,
    /// Studio only today; the director does not read geometry.
    pub position: FloorPoint,
}

impl Project {
    /// People scene `scene_id` shows, in `studio.people` order. Empty without a studio
    /// or for an unknown scene. Same rule as Studio's `scenePeople`.
    pub fn scene_people(&self, scene_id: &SceneId) -> Vec<&Person> {
        let (Some(studio), Some(scene)) = (&self.studio, self.scene(scene_id)) else {
            return Vec::new();
        };
        let drawn: Vec<&SourceId> = scene
            .elements
            .iter()
            .filter(|element| element.visibility)
            .filter_map(|element| element.source_id())
            .collect();
        let shown: Vec<&PersonId> = studio
            .cameras
            .iter()
            .filter(|camera| drawn.contains(&&camera.source_id))
            .flat_map(|camera| camera.target.person_ids.iter())
            .collect();
        studio
            .people
            .iter()
            .filter(|person| shown.contains(&&person.id))
            .collect()
    }
}
