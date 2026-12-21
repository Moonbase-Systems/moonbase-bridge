//! Helpers shared by the unit tests.

use std::collections::BTreeSet;

use bridge_contract::{AudioLevels, ChannelLevel, LevelReading, SceneId};

use crate::stage::{CandidateScene, Microphone, Shot, Stage, StageCamera};

/// A reading with the given channels (`peak_db` equals `rms_db`).
pub(crate) fn levels(channels: &[(&str, f64)]) -> AudioLevels {
    AudioLevels {
        channels: channels
            .iter()
            .map(|&(channel_id, rms_db)| ChannelLevel {
                channel_id: channel_id.to_owned(),
                peak_db: rms_db,
                rms_db,
                live: true,
                position_ms: None,
            })
            .collect(),
        master: LevelReading {
            peak_db: -60.0,
            rms_db: -60.0,
        },
        overlay: LevelReading {
            peak_db: -60.0,
            rms_db: -60.0,
        },
        reductions: Vec::new(),
    }
}

pub(crate) fn camera(id: &str, shot: Shot, priority: u8, people: &[&str]) -> StageCamera {
    StageCamera {
        camera_id: id.to_owned(),
        source_id: format!("source-{id}"),
        shot,
        priority,
        people: people.iter().map(|&person| person.to_owned()).collect(),
    }
}

pub(crate) fn scene(id: &str, cameras: Vec<StageCamera>) -> CandidateScene {
    CandidateScene {
        scene_id: SceneId::from(id),
        people: cameras
            .iter()
            .flat_map(|camera| camera.people.iter().cloned())
            .collect::<BTreeSet<_>>(),
        cameras,
    }
}

/// `scene-anna`, `scene-marek` and `scene-wide`, with two microphones.
pub(crate) fn stage_two_people() -> Stage {
    Stage {
        scenes: vec![
            scene("scene-anna", vec![camera("camera-1", Shot::Close, 4, &["anna"])]),
            scene("scene-marek", vec![camera("camera-2", Shot::Close, 4, &["marek"])]),
            scene(
                "scene-wide",
                vec![camera("camera-3", Shot::Wide, 3, &["anna", "marek"])],
            ),
        ],
        microphones: vec![
            Microphone {
                channel_id: "ch-anna".to_owned(),
                person_id: "anna".to_owned(),
            },
            Microphone {
                channel_id: "ch-marek".to_owned(),
                person_id: "marek".to_owned(),
            },
        ],
        people: BTreeSet::from(["anna".to_owned(), "marek".to_owned()]),
        camera_order: ["camera-1", "camera-2", "camera-3"].map(str::to_owned).to_vec(),
        ..Stage::default()
    }
}
