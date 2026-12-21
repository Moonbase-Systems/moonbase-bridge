//! The director's view of the document. The only file that reads the studio types of
//! `bridge-project`.

use std::collections::{BTreeMap, BTreeSet};

use bridge_contract::SceneId;
use bridge_project::{CameraShot, Project};

use crate::face::FACE;
use crate::occlusion::OCCLUSION;
use crate::rules::{RULE_PRIORITY, RULE_SHOT, RULE_SPEAKER};

/// Kind of shot of a camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shot {
    /// Close-up.
    Close,
    /// Medium shot.
    Medium,
    /// Wide shot.
    Wide,
    /// A value from a newer Studio.
    Unknown,
}

/// A studio camera a scene shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageCamera {
    /// Studio camera id.
    pub camera_id: String,
    /// Id of the source the camera draws from.
    pub source_id: String,
    /// Kind of shot.
    pub shot: Shot,
    /// 1..=5.
    pub priority: u8,
    /// People the camera shows (only people that exist).
    pub people: Vec<String>,
}

/// A scene the director may choose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateScene {
    /// Scene id.
    pub scene_id: SceneId,
    /// People the scene shows.
    pub people: BTreeSet<String>,
    /// Cameras the scene shows, in `studio.cameras` order.
    pub cameras: Vec<StageCamera>,
}

/// A microphone with a person and a channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Microphone {
    /// Mixer channel id.
    pub channel_id: String,
    /// Who speaks into it.
    pub person_id: String,
}

/// Switching limits and thresholds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    /// Shortest time a scene stays on Program.
    pub min_shot_ms: u64,
    /// Lead a scene needs over the current one.
    pub switch_margin: f64,
    /// How long a speaker counts after the voice stops.
    pub speaker_hold_ms: u64,
    /// Channel level that counts as speech.
    pub speech_threshold_db: f64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            min_shot_ms: to_ms(bridge_project::DEFAULT_MIN_SHOT_MS, 60_000.0, 0),
            switch_margin: bridge_project::DEFAULT_SWITCH_MARGIN,
            speaker_hold_ms: to_ms(bridge_project::DEFAULT_SPEAKER_HOLD_MS, 10_000.0, 0),
            speech_threshold_db: bridge_project::DEFAULT_SPEECH_THRESHOLD_DB,
        }
    }
}

const DEFAULT_WEIGHTS: [(&str, f64); 5] = [
    (RULE_SPEAKER, 5.0),
    (RULE_SHOT, 3.0),
    (RULE_PRIORITY, 1.0),
    (OCCLUSION, 5.0),
    (FACE, 3.0),
];
/// The heaviest weight of a rule.
pub(crate) const MAX_WEIGHT: f64 = 5.0;

/// Most cameras the director watches at once.
pub const MAX_WATCHED_CAMERAS: usize = 6;

/// A camera whose frames the occlusion analysis reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchedCamera {
    /// Studio camera id.
    pub camera_id: String,
    /// Source the camera draws from.
    pub source_id: String,
}

/// Clamp to `lo..=hi`; a number that is not finite becomes `default`.
fn clamp(value: f64, lo: f64, hi: f64, default: f64) -> f64 {
    if value.is_finite() {
        value.clamp(lo, hi)
    } else {
        default
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is clamped to 0..=hi first"
)]
fn to_ms(value: f64, hi: f64, default: u64) -> u64 {
    if value.is_finite() {
        value.clamp(0.0, hi).round() as u64
    } else {
        default
    }
}

/// What the director sees of the document.
#[derive(Debug, Clone, PartialEq)]
pub struct Stage {
    /// Switching limits and thresholds.
    pub limits: Limits,
    /// Weight of each enabled rule, after defaults. A disabled rule is absent.
    pub weights: BTreeMap<String, f64>,
    /// Scenes the director evaluates, in document order.
    pub scenes: Vec<CandidateScene>,
    /// Microphones that have a person and a channel.
    pub microphones: Vec<Microphone>,
    /// Every person of the studio.
    pub people: BTreeSet<String>,
    /// Ids of all studio cameras, in `studio.cameras` order.
    pub camera_order: Vec<String>,
}

impl Default for Stage {
    /// A stage without scenes, with the default limits and weights.
    fn default() -> Self {
        Self {
            limits: Limits::default(),
            weights: DEFAULT_WEIGHTS
                .iter()
                .map(|&(rule, weight)| (rule.to_owned(), weight))
                .collect(),
            scenes: Vec::new(),
            microphones: Vec::new(),
            people: BTreeSet::new(),
            camera_order: Vec::new(),
        }
    }
}

impl Stage {
    /// Read the studio, the scene settings and the director settings of a document.
    pub fn from_project(project: &Project) -> Self {
        let settings = &project.settings.director;
        let defaults = Limits::default();
        let limits = Limits {
            min_shot_ms: to_ms(settings.min_shot_ms, 60_000.0, defaults.min_shot_ms),
            switch_margin: clamp(settings.switch_margin, 0.0, 1.0, defaults.switch_margin),
            speaker_hold_ms: to_ms(settings.speaker_hold_ms, 10_000.0, defaults.speaker_hold_ms),
            speech_threshold_db: clamp(settings.speech_threshold_db, -60.0, 0.0, defaults.speech_threshold_db),
        };
        let mut weights = BTreeMap::new();
        for (rule, default) in DEFAULT_WEIGHTS {
            match settings.analyses.get(rule) {
                None => {
                    weights.insert(rule.to_owned(), default);
                }
                Some(setting) if setting.enabled => {
                    weights.insert(rule.to_owned(), clamp(setting.weight, 0.0, MAX_WEIGHT, default));
                }
                Some(_) => {}
            }
        }
        let mut stage = Self {
            limits,
            weights,
            ..Self::default()
        };
        let Some(studio) = &project.studio else {
            return stage;
        };
        stage.camera_order = studio.cameras.iter().map(|camera| camera.id.0.clone()).collect();
        stage.people = studio.people.iter().map(|person| person.id.0.clone()).collect();
        stage.microphones = studio
            .microphones
            .iter()
            .filter_map(|microphone| {
                let person = &microphone.person_id.as_ref()?.0;
                stage.people.contains(person).then(|| Microphone {
                    channel_id: microphone.channel_id.to_string(),
                    person_id: person.clone(),
                })
            })
            .collect();
        for scene in &project.scenes {
            if !scene.settings.director.enabled {
                continue;
            }
            let drawn: Vec<_> = scene
                .elements
                .iter()
                .filter(|element| element.visibility)
                .filter_map(|element| element.source_id())
                .collect();
            let mut cameras: Vec<StageCamera> = Vec::new();
            for camera in &studio.cameras {
                if !drawn.contains(&&camera.source_id) || cameras.iter().any(|seen| seen.camera_id == camera.id.0) {
                    continue;
                }
                cameras.push(StageCamera {
                    camera_id: camera.id.0.clone(),
                    source_id: camera.source_id.to_string(),
                    shot: match camera.shot {
                        CameraShot::Close => Shot::Close,
                        CameraShot::Medium => Shot::Medium,
                        CameraShot::Wide => Shot::Wide,
                        CameraShot::Unknown => Shot::Unknown,
                    },
                    priority: camera.priority.clamp(1, 5),
                    people: camera
                        .target
                        .person_ids
                        .iter()
                        .filter(|person| stage.people.contains(&person.0))
                        .map(|person| person.0.clone())
                        .collect(),
                });
            }
            if cameras.is_empty() {
                continue;
            }
            stage.scenes.push(CandidateScene {
                scene_id: scene.id.clone(),
                people: project
                    .scene_people(&scene.id)
                    .iter()
                    .map(|person| person.id.0.clone())
                    .collect(),
                cameras,
            });
        }
        stage
    }

    /// The rule counts in the score (it is not disabled).
    pub fn rule_enabled(&self, rule: &str) -> bool {
        self.weights.contains_key(rule)
    }

    /// The studio camera `camera_id` is one of those `watched_cameras` lists.
    pub fn watches_camera(&self, camera_id: &str) -> bool {
        self.watched_cameras()
            .iter()
            .any(|camera| camera.camera_id == camera_id)
    }

    /// Cameras of the evaluated scenes, once each, in `studio.cameras` order, at most
    /// `MAX_WATCHED_CAMERAS`. Empty when `occlusion` is off.
    pub fn watched_cameras(&self) -> Vec<WatchedCamera> {
        self.watched_cameras_with(false)
    }

    /// Like `watched_cameras`, and with `faces` also while `face` is on (the face package runs).
    pub fn watched_cameras_with(&self, faces: bool) -> Vec<WatchedCamera> {
        if !(self.rule_enabled(OCCLUSION) || (faces && self.rule_enabled(FACE))) {
            return Vec::new();
        }
        self.camera_order
            .iter()
            .filter_map(|id| {
                self.scenes
                    .iter()
                    .flat_map(|scene| &scene.cameras)
                    .find(|camera| &camera.camera_id == id)
            })
            .take(MAX_WATCHED_CAMERAS)
            .map(|camera| WatchedCamera {
                camera_id: camera.camera_id.clone(),
                source_id: camera.source_id.clone(),
            })
            .collect()
    }

    /// Watched cameras whose faces the face analysis reads: close-ups and medium shots that aim
    /// at a person. Empty when `face` is off.
    pub fn face_cameras(&self) -> Vec<WatchedCamera> {
        if !self.rule_enabled(FACE) {
            return Vec::new();
        }
        self.watched_cameras_with(true)
            .into_iter()
            .filter(|watched| {
                self.scenes
                    .iter()
                    .flat_map(|scene| &scene.cameras)
                    .find(|camera| camera.camera_id == watched.camera_id)
                    .is_some_and(StageCamera::wants_face)
            })
            .collect()
    }
}

impl StageCamera {
    /// A close-up or medium shot of at least one person: a face should be in the picture.
    pub fn wants_face(&self) -> bool {
        matches!(self.shot, Shot::Close | Shot::Medium) && !self.people.is_empty()
    }
}

/// The scenes behind the scene keys: the director's scenes, then every other scene, both in
/// document order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneKeys {
    /// Scenes the director evaluates.
    pub lanes: Vec<SceneId>,
    /// Every other scene.
    pub orbit: Vec<SceneId>,
}

impl SceneKeys {
    /// Number the scenes of a document.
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

    fn names(stage: &Stage) -> Vec<&str> {
        stage.scenes.iter().map(|scene| scene.scene_id.0.as_str()).collect()
    }

    const HOST: &str = "00000000-0000-4000-8000-000000000022";
    const GUEST: &str = "00000000-0000-4000-8000-000000000023";

    #[test]
    fn a_visible_camera_element_brings_its_people() {
        let stage = stage(fixture());
        let wide = &stage.scenes[0];
        assert_eq!(wide.people, BTreeSet::from([HOST.to_owned(), GUEST.to_owned()]));
        assert_eq!(wide.cameras.len(), 1);
        assert_eq!(wide.cameras[0].shot, Shot::Wide);
        assert_eq!(wide.cameras[0].priority, 3);
        assert_eq!(stage.scenes[1].cameras[0].shot, Shot::Close);
        assert_eq!(stage.scenes[1].cameras[0].priority, 4);
    }

    #[test]
    fn a_hidden_element_does_not_count() {
        let mut value = fixture();
        let at = scene_index(&value, "Host");
        value["project"]["scenes"][at]["elements"][0]["visibility"] = json!(false);
        let stage = stage(value);
        assert_eq!(stage.scenes.len(), 2);
    }

    #[test]
    fn a_scene_without_a_studio_camera_is_not_a_candidate() {
        // "Board" shows another source and has no `director` setting; enable it.
        let mut value = fixture();
        let at = scene_index(&value, "Board");
        value["project"]["scenes"][at]["settings"]["director"] = json!({ "enabled": true });
        let stage = stage(value);
        assert_eq!(stage.scenes.len(), 3);
    }

    #[test]
    fn director_disabled_scene_is_not_a_candidate_and_absent_settings_are_disabled() {
        // The fixture has Board without `director` and Hidden camera with a hidden element.
        assert_eq!(stage(fixture()).scenes.len(), 3);
        let mut value = fixture();
        let at = scene_index(&value, "Guest");
        value["project"]["scenes"][at]["settings"]["director"] = json!({ "enabled": false });
        assert_eq!(stage(value).scenes.len(), 2);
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

    #[test]
    fn missing_settings_read_as_defaults() {
        let mut value = fixture();
        value["project"]["settings"]["director"] = json!({});
        let stage = stage(value);
        assert_eq!(stage.limits.min_shot_ms, 3000);
        assert!((stage.limits.switch_margin - 0.15).abs() < 1e-9);
        assert_eq!(stage.limits.speaker_hold_ms, 1000);
        assert!((stage.limits.speech_threshold_db + 40.0).abs() < 1e-9);
        assert_eq!(stage.weights.get("speaker"), Some(&5.0));
        assert_eq!(stage.weights.get("shot"), Some(&3.0));
        assert_eq!(stage.weights.get("priority"), Some(&1.0));
        assert_eq!(stage.weights.get("occlusion"), Some(&5.0));
        assert_eq!(stage.weights.get("face"), Some(&3.0));
        assert_eq!(Stage::default().limits, stage.limits);
    }

    #[test]
    fn the_fixture_settings_are_read() {
        let stage = stage(fixture());
        assert_eq!(stage.limits.min_shot_ms, 4000);
        assert_eq!(stage.weights.get("speaker"), Some(&1.0));
        assert!(!stage.weights.contains_key("occlusion"));
    }

    #[test]
    fn watched_cameras_follow_the_evaluated_scenes() {
        let mut value = fixture();
        value["project"]["settings"]["director"]["analyses"]["occlusion"] = json!({ "enabled": true, "weight": 5 });
        let watched = stage(value.clone()).watched_cameras();
        let seen: Vec<_> = watched
            .iter()
            .map(|camera| (camera.camera_id.as_str(), camera.source_id.as_str()))
            .collect();
        // The "Hidden camera" scene is not a candidate and adds nothing.
        assert_eq!(
            seen,
            [
                (
                    "00000000-0000-4000-8000-000000000024",
                    "00000000-0000-4000-8000-000000000007"
                ),
                (
                    "00000000-0000-4000-8000-000000000025",
                    "00000000-0000-4000-8000-000000000008"
                ),
                (
                    "00000000-0000-4000-8000-000000000026",
                    "00000000-0000-4000-8000-000000000009"
                ),
            ]
        );
        assert!(stage(value.clone()).watches_camera("00000000-0000-4000-8000-000000000025"));
        value["project"]["settings"]["director"]["analyses"]["occlusion"] = json!({ "enabled": false, "weight": 5 });
        assert!(stage(value).watched_cameras().is_empty());
    }

    #[test]
    fn face_cameras_are_close_or_medium_cameras_with_people() {
        const HOST_CLOSE: &str = "00000000-0000-4000-8000-000000000025";
        const GUEST_CLOSE: &str = "00000000-0000-4000-8000-000000000026";
        let ids = |cameras: Vec<WatchedCamera>| cameras.into_iter().map(|c| c.camera_id).collect::<Vec<_>>();
        // The fixture has `occlusion` off and `face` on by default.
        let value = fixture();
        assert_eq!(ids(stage(value.clone()).face_cameras()), [HOST_CLOSE, GUEST_CLOSE]);
        assert_eq!(stage(value.clone()).watched_cameras_with(true).len(), 3);
        assert!(stage(value.clone()).watched_cameras().is_empty());
        let mut off = value;
        off["project"]["settings"]["director"]["analyses"]["face"] = json!({ "enabled": false, "weight": 3 });
        assert!(stage(off.clone()).face_cameras().is_empty());
        assert!(stage(off.clone()).watched_cameras_with(true).is_empty());
        off["project"]["settings"]["director"]["analyses"]["occlusion"] = json!({ "enabled": true, "weight": 5 });
        assert_eq!(stage(off.clone()).watched_cameras_with(true).len(), 3);
        assert!(stage(off).face_cameras().is_empty());
    }

    #[test]
    fn out_of_range_settings_are_clamped_and_unknown_analyses_ignored() {
        let mut value = fixture();
        value["project"]["settings"]["director"] = json!({
            "minShotMs": 999_999, "switchMargin": 4, "speakerHoldMs": -5, "speechThresholdDb": -90,
            "analyses": {
                "speaker": { "enabled": true, "weight": 99 },
                "shot": { "enabled": false, "weight": 2 },
                "gaze": { "enabled": true, "weight": 1 },
                "face": { "enabled": true, "weight": 1 }
            }
        });
        let stage = stage(value);
        assert_eq!(stage.limits.min_shot_ms, 60_000);
        assert!((stage.limits.switch_margin - 1.0).abs() < 1e-9);
        assert_eq!(stage.limits.speaker_hold_ms, 0);
        assert!((stage.limits.speech_threshold_db + 60.0).abs() < 1e-9);
        assert_eq!(stage.weights.get("speaker"), Some(&5.0));
        assert!(!stage.rule_enabled("shot"));
        assert!(!stage.weights.contains_key("gaze"));
        assert_eq!(stage.weights.get("face"), Some(&1.0));
        assert!(stage.rule_enabled("priority"));
    }

    #[test]
    fn a_dangling_person_or_channel_is_skipped() {
        let mut value = fixture();
        value["project"]["studio"]["microphones"][1]["personId"] = json!("nobody");
        value["project"]["studio"]["cameras"][1]["target"]["personIds"] = json!([HOST, "nobody"]);
        let stage = stage(value);
        assert_eq!(stage.microphones.len(), 1);
        assert_eq!(stage.microphones[0].person_id, HOST);
        assert_eq!(stage.scenes[1].cameras[0].people, [HOST]);
        assert_eq!(stage.scenes[1].people, BTreeSet::from([HOST.to_owned()]));
    }

    #[test]
    fn scene_people_match_the_shared_fixture() {
        let project = project(fixture());
        let stage = Stage::from_project(&project);
        assert_eq!(names(&stage).len(), 3);
        for scene in &stage.scenes {
            let expected: BTreeSet<String> = project
                .scene_people(&scene.scene_id)
                .iter()
                .map(|person| person.id.0.clone())
                .collect();
            assert_eq!(scene.people, expected);
        }
    }

    #[test]
    fn a_project_without_a_studio_has_no_scenes() {
        let mut value = fixture();
        value["project"].as_object_mut().expect("project").remove("studio");
        value["formatVersion"] = json!(4);
        let stage = stage(value);
        assert!(stage.scenes.is_empty() && stage.microphones.is_empty());
    }
}
