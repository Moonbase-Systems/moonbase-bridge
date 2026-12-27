//! What the host needs of the document: the available scenes, the watched cameras, the studio a
//! plugin is told about and the order of the scene keys. The only file that reads the studio types
//! of `bridge-project`.

use std::fmt::Write as _;

use bridge_contract::{
    PluginStage, SceneId, StageCameraInfo, StageMicrophone, StagePerson, StageProject, StageSceneInfo, StageShot,
};
use bridge_project::{CameraShot, ChannelId, Project, Scene, VirtualStudio};

/// Most cameras Bridge keeps open for a plugin.
pub const MAX_WATCHED_CAMERAS: usize = 6;

/// Most microphones whose sound a plugin gets.
pub const MAX_HEARD_MICROPHONES: usize = 8;

/// A scene a plugin may cut to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateScene {
    /// Scene id.
    pub scene_id: SceneId,
    /// Studio cameras the scene shows, in `studio.cameras` order.
    pub camera_ids: Vec<String>,
}

/// A camera Bridge keeps open for a plugin that asked for frames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchedCamera {
    /// Studio camera id.
    pub camera_id: String,
    /// Source the camera draws from.
    pub source_id: String,
}

/// A microphone whose sound a plugin that asked for audio gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeardMicrophone {
    /// Studio microphone id.
    pub microphone_id: String,
    /// Mixer channel it speaks into.
    pub channel_id: ChannelId,
}

/// The microphones of a document whose sound a plugin gets: the first
/// [`MAX_HEARD_MICROPHONES`] that have a channel in the mixer, in the order of the studio.
#[must_use]
pub fn heard_microphones(project: &Project) -> Vec<HeardMicrophone> {
    let Some(studio) = &project.studio else {
        return Vec::new();
    };
    studio
        .microphones
        .iter()
        .filter(|microphone| {
            project
                .audio_mixer
                .channels
                .iter()
                .any(|channel| channel.id == microphone.channel_id)
        })
        .take(MAX_HEARD_MICROPHONES)
        .map(|microphone| HeardMicrophone {
            microphone_id: microphone.id.0.clone(),
            channel_id: microphone.channel_id.clone(),
        })
        .collect()
}

/// The available scenes and their cameras.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stage {
    /// Available scenes, in document order: the operator turned them on for the director and they
    /// show at least one studio camera.
    pub scenes: Vec<CandidateScene>,
    /// The cameras of those scenes, once each, in `studio.cameras` order, at most
    /// `MAX_WATCHED_CAMERAS`.
    pub watched: Vec<WatchedCamera>,
}

/// Ids of the studio cameras a scene shows with a visible element, in `studio.cameras` order.
fn shown_cameras(studio: &VirtualStudio, scene: &Scene) -> Vec<String> {
    let drawn: Vec<_> = scene
        .elements
        .iter()
        .filter(|element| element.visibility)
        .filter_map(|element| element.source_id())
        .collect();
    let mut shown: Vec<String> = Vec::new();
    for camera in &studio.cameras {
        if drawn.contains(&&camera.source_id) && !shown.contains(&camera.id.0) {
            shown.push(camera.id.0.clone());
        }
    }
    shown
}

impl Stage {
    /// Read the studio and the scene settings of a document.
    #[must_use]
    pub fn from_project(project: &Project) -> Self {
        let Some(studio) = &project.studio else {
            return Self::default();
        };
        let scenes: Vec<CandidateScene> = project
            .scenes
            .iter()
            .filter(|scene| scene.settings.director.enabled)
            .filter_map(|scene| {
                let camera_ids = shown_cameras(studio, scene);
                (!camera_ids.is_empty()).then(|| CandidateScene {
                    scene_id: scene.id.clone(),
                    camera_ids,
                })
            })
            .collect();
        let watched = studio
            .cameras
            .iter()
            .filter(|camera| scenes.iter().any(|scene| scene.camera_ids.contains(&camera.id.0)))
            .take(MAX_WATCHED_CAMERAS)
            .map(|camera| WatchedCamera {
                camera_id: camera.id.0.clone(),
                source_id: camera.source_id.to_string(),
            })
            .collect();
        Self { scenes, watched }
    }

    /// Whether a plugin may cut to `scene`.
    #[must_use]
    pub fn is_available(&self, scene: &SceneId) -> bool {
        self.scenes.iter().any(|candidate| &candidate.scene_id == scene)
    }
}

/// The base address of Bridge for what the plugin asked for.
#[derive(Debug, Clone, Copy, Default)]
pub struct Media<'a> {
    /// The plugin asked for frames; without it no camera gets a `frameUrl`.
    pub frames: Option<&'a str>,
    /// The plugin asked for audio; without it no microphone gets an `audioUrl`.
    pub audio: Option<&'a str>,
}

/// The `stage` message of `project`.
#[must_use]
pub fn plugin_stage(project: &Project, media: Media<'_>) -> PluginStage {
    let stage = Stage::from_project(project);
    let heard = heard_microphones(project);
    let mut message = PluginStage {
        project: StageProject {
            id: project.id.to_string(),
            name: project.name.clone(),
        },
        people: Vec::new(),
        cameras: Vec::new(),
        microphones: Vec::new(),
        scenes: Vec::new(),
    };
    let Some(studio) = &project.studio else {
        return message;
    };
    let person_exists = |id: &str| studio.people.iter().any(|person| person.id.0 == id);
    message.people = studio
        .people
        .iter()
        .map(|person| StagePerson {
            id: person.id.0.clone(),
            name: person.name.clone(),
        })
        .collect();
    message.cameras = studio
        .cameras
        .iter()
        .map(|camera| StageCameraInfo {
            id: camera.id.0.clone(),
            name: camera.name.clone(),
            source_id: camera.source_id.to_string(),
            shot: match camera.shot {
                CameraShot::Close => StageShot::Close,
                CameraShot::Medium => StageShot::Medium,
                CameraShot::Wide => StageShot::Wide,
                CameraShot::Unknown => StageShot::Unknown,
            },
            priority: camera.priority.clamp(1, 5),
            person_ids: camera
                .target
                .person_ids
                .iter()
                .filter(|person| person_exists(&person.0))
                .map(|person| person.0.clone())
                .collect(),
            frame_url: media
                .frames
                .filter(|_| stage.watched.iter().any(|watched| watched.camera_id == camera.id.0))
                .map(|base| format!("{base}/director/cameras/{}.rgba", url_segment(&camera.id.0))),
        })
        .collect();
    message.microphones = studio
        .microphones
        .iter()
        .map(|microphone| StageMicrophone {
            id: microphone.id.0.clone(),
            name: microphone.name.clone(),
            channel_id: microphone.channel_id.to_string(),
            person_id: microphone
                .person_id
                .as_ref()
                .filter(|person| person_exists(&person.0))
                .map(|person| person.0.clone()),
            audio_url: media
                .audio
                .filter(|_| heard.iter().any(|heard| heard.microphone_id == microphone.id.0))
                .map(|base| format!("{base}/director/microphones/{}.pcm", url_segment(&microphone.id.0))),
        })
        .collect();
    message.scenes = stage
        .scenes
        .iter()
        .filter_map(|candidate| {
            let scene = project.scene(&candidate.scene_id)?;
            Some(StageSceneInfo {
                id: scene.id.clone(),
                name: scene.name.clone(),
                camera_ids: candidate.camera_ids.clone(),
                person_ids: project
                    .scene_people(&scene.id)
                    .iter()
                    .map(|person| person.id.0.clone())
                    .collect(),
            })
        })
        .collect();
    message
}

/// A camera id as one path segment: ids come from the document and may hold anything.
fn url_segment(id: &str) -> String {
    let mut segment = String::with_capacity(id.len());
    for byte in id.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            segment.push(char::from(byte));
        } else {
            // A `String` takes every write.
            let _ = write!(segment, "%{byte:02X}");
        }
    }
    segment
}

/// The scenes behind the scene keys: the available scenes, then every other scene, both in
/// document order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneKeys {
    /// Available scenes.
    pub lanes: Vec<SceneId>,
    /// Every other scene.
    pub orbit: Vec<SceneId>,
}

impl SceneKeys {
    /// Number the scenes of a document.
    #[must_use]
    pub fn from_project(project: &Project) -> Self {
        let lanes: Vec<SceneId> = Stage::from_project(project)
            .scenes
            .into_iter()
            .map(|scene| scene.scene_id)
            .collect();
        let orbit = project
            .scenes
            .iter()
            .filter(|scene| !lanes.contains(&scene.id))
            .map(|scene| scene.id.clone())
            .collect();
        Self { lanes, orbit }
    }

    /// The `n`th scene of one group, counted from 1. `None` for 0 and past the end.
    #[must_use]
    pub fn scene(&self, orbit: bool, n: usize) -> Option<&SceneId> {
        let group = if orbit { &self.orbit } else { &self.lanes };
        group.get(n.checked_sub(1)?)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use bridge_contract::ProjectBlob;
    use serde_json::{Value, json};

    use super::*;

    fn fixture() -> Value {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bridge-project/tests/fixtures/studio/studio-room.json");
        serde_json::from_str(&fs::read_to_string(path).expect("fixture")).expect("json")
    }

    fn project(value: Value) -> Project {
        let Value::Object(map) = value else {
            panic!("not an object")
        };
        bridge_project::parse(&ProjectBlob(map)).expect("parses").project
    }

    fn stage(value: Value) -> Stage {
        Stage::from_project(&project(value))
    }

    fn scene_index(value: &Value, name: &str) -> usize {
        value["project"]["scenes"]
            .as_array()
            .expect("scenes")
            .iter()
            .position(|scene| scene["name"] == name)
            .expect("scene")
    }

    const HOST: &str = "00000000-0000-4000-8000-000000000022";
    const GUEST: &str = "00000000-0000-4000-8000-000000000023";

    fn message(value: Value, media: Option<&str>) -> PluginStage {
        plugin_stage(
            &project(value),
            Media {
                frames: media,
                audio: None,
            },
        )
    }

    fn heard(value: Value) -> PluginStage {
        plugin_stage(
            &project(value),
            Media {
                frames: None,
                audio: Some("http://127.0.0.1:9473"),
            },
        )
    }

    #[test]
    fn microphones_get_an_address_only_when_the_plugin_asked_for_audio() {
        let stage = message(fixture(), Some("http://127.0.0.1:9473"));
        assert!(!stage.microphones.is_empty());
        assert!(
            stage
                .microphones
                .iter()
                .all(|microphone| microphone.audio_url.is_none())
        );
        let stage = heard(fixture());
        for microphone in &stage.microphones {
            assert_eq!(
                microphone.audio_url,
                Some(format!(
                    "http://127.0.0.1:9473/director/microphones/{}.pcm",
                    microphone.id
                ))
            );
        }
        assert!(stage.cameras.iter().all(|camera| camera.frame_url.is_none()));
    }

    #[test]
    fn a_microphone_without_a_mixer_channel_has_no_address() {
        let mut value = fixture();
        value["project"]["studio"]["microphones"][0]["channelId"] = json!("no-such-channel");
        let stage = heard(value);
        assert_eq!(stage.microphones[0].audio_url, None);
        assert!(stage.microphones[1].audio_url.is_some());
    }

    #[test]
    fn at_most_eight_microphones_in_studio_order_get_an_address() {
        let mut value = fixture();
        let first = value["project"]["studio"]["microphones"][0].clone();
        let many: Vec<Value> = (0..11)
            .map(|n| {
                let mut microphone = first.clone();
                microphone["id"] = json!(format!("mic-{n}"));
                microphone
            })
            .collect();
        value["project"]["studio"]["microphones"] = Value::Array(many);
        // The first one has no channel and takes no place.
        value["project"]["studio"]["microphones"][0]["channelId"] = json!("no-such-channel");
        let given: Vec<bool> = heard(value)
            .microphones
            .iter()
            .map(|microphone| microphone.audio_url.is_some())
            .collect();
        assert_eq!(
            given,
            [false, true, true, true, true, true, true, true, true, false, false]
        );
    }

    #[test]
    fn a_visible_camera_element_brings_its_people() {
        let stage = message(fixture(), None);
        assert_eq!(stage.scenes[0].person_ids, [HOST, GUEST]);
        assert_eq!(stage.scenes[0].camera_ids.len(), 1);
        assert_eq!(stage.cameras[0].shot, StageShot::Wide);
        assert_eq!(stage.cameras[0].priority, 3);
        assert_eq!(stage.cameras[1].shot, StageShot::Close);
        assert_eq!(stage.cameras[1].priority, 4);
        assert!(stage.cameras.iter().all(|camera| camera.frame_url.is_none()));
    }

    #[test]
    fn a_hidden_element_does_not_count() {
        let mut value = fixture();
        let at = scene_index(&value, "Host");
        value["project"]["scenes"][at]["elements"][0]["visibility"] = json!(false);
        assert_eq!(stage(value).scenes.len(), 2);
    }

    #[test]
    fn a_scene_without_a_studio_camera_is_not_available() {
        // "Board" shows another source and has no `director` setting; enable it.
        let mut value = fixture();
        let at = scene_index(&value, "Board");
        value["project"]["scenes"][at]["settings"]["director"] = json!({ "enabled": true });
        assert_eq!(stage(value).scenes.len(), 3);
    }

    #[test]
    fn director_disabled_scene_is_not_available_and_absent_settings_are_disabled() {
        // The fixture has Board without `director` and Hidden camera with a hidden element.
        assert_eq!(stage(fixture()).scenes.len(), 3);
        let mut value = fixture();
        let at = scene_index(&value, "Guest");
        value["project"]["scenes"][at]["settings"]["director"] = json!({ "enabled": false });
        assert_eq!(stage(value).scenes.len(), 2);
    }

    #[test]
    fn watched_cameras_follow_the_available_scenes_and_get_an_address() {
        let watched = stage(fixture()).watched;
        let seen: Vec<_> = watched.iter().map(|camera| camera.camera_id.as_str()).collect();
        // The "Hidden camera" scene is not available and adds nothing.
        assert_eq!(
            seen,
            [
                "00000000-0000-4000-8000-000000000024",
                "00000000-0000-4000-8000-000000000025",
                "00000000-0000-4000-8000-000000000026",
            ]
        );
        let stage = message(fixture(), Some("http://127.0.0.1:9473"));
        let addresses: Vec<_> = stage
            .cameras
            .iter()
            .filter_map(|camera| camera.frame_url.as_deref())
            .collect();
        assert_eq!(addresses.len(), 3);
        assert_eq!(
            addresses[0],
            "http://127.0.0.1:9473/director/cameras/00000000-0000-4000-8000-000000000024.rgba"
        );
    }

    #[test]
    fn a_camera_id_is_one_path_segment() {
        assert_eq!(url_segment("a b/c?"), "a%20b%2Fc%3F");
    }

    #[test]
    fn a_dangling_person_is_skipped() {
        let mut value = fixture();
        value["project"]["studio"]["microphones"][1]["personId"] = json!("nobody");
        value["project"]["studio"]["cameras"][1]["target"]["personIds"] = json!([HOST, "nobody"]);
        let stage = message(value, None);
        assert_eq!(stage.microphones[1].person_id, None);
        assert_eq!(stage.cameras[1].person_ids, [HOST]);
        assert_eq!(stage.scenes[1].person_ids, [HOST]);
    }

    #[test]
    fn a_project_without_a_studio_has_empty_lists() {
        let mut value = fixture();
        value["project"].as_object_mut().expect("project").remove("studio");
        value["formatVersion"] = json!(4);
        let stage = message(value, None);
        assert!(stage.scenes.is_empty() && stage.microphones.is_empty() && stage.cameras.is_empty());
    }

    fn keys(value: Value) -> SceneKeys {
        SceneKeys::from_project(&project(value))
    }

    fn ids(numbers: &[u32]) -> Vec<SceneId> {
        numbers
            .iter()
            .map(|n| SceneId::from(format!("00000000-0000-4000-8000-{n:012}").as_str()))
            .collect()
    }

    /// Studio checks the same lists for the same document: the spec of `deckSceneOrder` that
    /// reads `studio-room` (`director-deck-view.spec.ts` or `bridge-fixtures.spec.ts`).
    #[test]
    fn scene_keys_of_studio_room_match_studio() {
        let keys = keys(fixture());
        assert_eq!(keys.lanes, ids(&[2, 3, 4]), "Wide, Host, Guest");
        assert_eq!(keys.orbit, ids(&[5, 6]), "Board, Hidden camera");
        assert_eq!(keys.scene(false, 1), Some(&keys.lanes[0]));
        assert_eq!(keys.scene(true, 2), Some(&keys.orbit[1]));
    }

    #[test]
    fn scene_keys_count_from_one_and_stop_at_the_end() {
        let keys = keys(fixture());
        for orbit in [false, true] {
            assert_eq!(keys.scene(orbit, 0), None);
            assert_eq!(keys.scene(orbit, 10), None);
        }
        assert_eq!(keys.scene(false, 4), None);
    }

    #[test]
    fn a_scene_without_the_director_or_a_camera_is_in_orbit() {
        let mut value = fixture();
        let guest = scene_index(&value, "Guest");
        value["project"]["scenes"][guest]["settings"]["director"] = json!({ "enabled": false });
        let board = scene_index(&value, "Board");
        value["project"]["scenes"][board]["settings"]["director"] = json!({ "enabled": true });
        let keys = keys(value);
        assert_eq!(keys.lanes, ids(&[2, 3]), "Board is enabled and shows no studio camera");
        assert_eq!(keys.orbit, ids(&[4, 5, 6]));
    }

    #[test]
    fn without_a_studio_every_scene_is_in_orbit() {
        let mut value = fixture();
        value["project"].as_object_mut().expect("project").remove("studio");
        let keys = keys(value);
        assert_eq!(keys.lanes, Vec::new());
        assert_eq!(keys.orbit, ids(&[2, 3, 4, 5, 6]));
    }
}
