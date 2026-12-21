//! Rules: how well a scene fits the live signals.

use std::collections::BTreeSet;

use bridge_contract::SceneId;

use crate::face::FACE;
use crate::occlusion::OCCLUSION;
use crate::signal::SignalBoard;
use crate::stage::{CandidateScene, MAX_WEIGHT, Shot, Stage};

/// Rule id: the scene shows who speaks.
pub const RULE_SPEAKER: &str = "speaker";
/// Rule id: the kind of shot fits the number of speakers.
pub const RULE_SHOT: &str = "shot";
/// Rule id: the priority of the cameras of the scene.
pub const RULE_PRIORITY: &str = "priority";
/// Rule id: a camera of the scene has a covered lens.
pub const RULE_OCCLUSION: &str = OCCLUSION;
/// Rule id: a close or medium camera of the scene sees no face.
pub const RULE_FACE: &str = FACE;

/// One rule. A rule may later also stretch the switching limits (a speaker finishing a
/// thought); no rule does today.
pub trait Rule: Send {
    /// Rule id: the key in `settings.director.analyses` and `RuleContribution.rule`.
    fn id(&self) -> &'static str;
    /// 0..1. No signal, or only expired ones, must give the neutral value of the rule.
    fn value(&self, scene: &CandidateScene, board: &SignalBoard, now_ms: u64) -> f64;
    /// A penalty multiplies the score instead of adding to it (see `score_scenes`). Its neutral
    /// value is 1.
    fn penalty(&self) -> bool {
        false
    }
}

/// A camera of the scene has a covered lens: 0, otherwise 1. It is a penalty.
#[derive(Debug, Default, Clone, Copy)]
pub struct OcclusionRule;

impl Rule for OcclusionRule {
    fn id(&self) -> &'static str {
        RULE_OCCLUSION
    }

    fn penalty(&self) -> bool {
        true
    }

    fn value(&self, scene: &CandidateScene, board: &SignalBoard, now_ms: u64) -> f64 {
        let covered = board.occluded_cameras(now_ms);
        if scene.cameras.iter().any(|camera| covered.contains(&camera.camera_id)) {
            0.0
        } else {
            1.0
        }
    }
}

/// A close or medium camera of the scene that targets someone sees no face: 0, otherwise 1. It
/// is a penalty. Without a signal (no package) it is 1.
#[derive(Debug, Default, Clone, Copy)]
pub struct FaceRule;

impl Rule for FaceRule {
    fn id(&self) -> &'static str {
        RULE_FACE
    }

    fn penalty(&self) -> bool {
        true
    }

    fn value(&self, scene: &CandidateScene, board: &SignalBoard, now_ms: u64) -> f64 {
        let faceless = board.faceless_cameras(now_ms);
        if scene
            .cameras
            .iter()
            .any(|camera| camera.wants_face() && faceless.contains(&camera.camera_id))
        {
            0.0
        } else {
            1.0
        }
    }
}

/// The scene shows the people who speak.
#[derive(Debug, Default, Clone, Copy)]
pub struct SpeakerRule;

impl Rule for SpeakerRule {
    fn id(&self) -> &'static str {
        RULE_SPEAKER
    }

    #[expect(clippy::cast_precision_loss, reason = "a handful of people")]
    fn value(&self, scene: &CandidateScene, board: &SignalBoard, now_ms: u64) -> f64 {
        let speakers = board.speakers(now_ms);
        if speakers.is_empty() || scene.people.is_empty() {
            return 0.5;
        }
        let shown: BTreeSet<_> = speakers.intersection(&scene.people).collect();
        if shown.is_empty() {
            return 0.0;
        }
        0.5 + 0.5 * shown.len() as f64 / speakers.len() as f64
    }
}

/// The kind of shot fits the number of speakers: a close-up of one, a wide shot otherwise.
#[derive(Debug, Default, Clone, Copy)]
pub struct ShotRule;

impl Rule for ShotRule {
    #[expect(clippy::cast_precision_loss, reason = "a handful of cameras")]
    fn value(&self, scene: &CandidateScene, board: &SignalBoard, now_ms: u64) -> f64 {
        let speakers = board.speakers(now_ms);
        let one = speakers.len() == 1;
        let total: f64 = scene
            .cameras
            .iter()
            .map(|camera| match camera.shot {
                Shot::Unknown | Shot::Medium => 0.5,
                // A close-up helps only when it shows the one who speaks.
                Shot::Close if one => f64::from(u8::from(camera.people.iter().any(|p| speakers.contains(p)))),
                Shot::Close => 0.0,
                Shot::Wide => f64::from(u8::from(!one)),
            })
            .sum();
        total / scene.cameras.len().max(1) as f64
    }

    fn id(&self) -> &'static str {
        RULE_SHOT
    }
}

/// The operator's priority of the cameras of the scene.
#[derive(Debug, Default, Clone, Copy)]
pub struct PriorityRule;

impl Rule for PriorityRule {
    fn id(&self) -> &'static str {
        RULE_PRIORITY
    }

    #[expect(clippy::cast_precision_loss, reason = "a handful of cameras")]
    fn value(&self, scene: &CandidateScene, _board: &SignalBoard, _now_ms: u64) -> f64 {
        let total: f64 = scene
            .cameras
            .iter()
            .map(|camera| f64::from(camera.priority.clamp(1, 5) - 1) / 4.0)
            .sum();
        total / scene.cameras.len().max(1) as f64
    }
}

/// The score of one scene.
#[derive(Debug, Clone, PartialEq)]
pub struct Score {
    /// The scene.
    pub scene_id: SceneId,
    /// 0..1.
    pub score: f64,
    /// Weighted share of each rule. They add up to `score`. A penalty is listed only when it
    /// lowers the score, with a negative value.
    pub contributions: Vec<(&'static str, f64)>,
}

/// Scores of every candidate, in document order. The rules that add make the base score, a
/// weighted mean. A penalty then multiplies it by `1 - weight / MAX_WEIGHT * (1 - value)`.
pub fn score_scenes(stage: &Stage, rules: &[Box<dyn Rule>], board: &SignalBoard, now_ms: u64) -> Vec<Score> {
    let (penalties, additive): (Vec<_>, Vec<_>) = rules
        .iter()
        .filter_map(|rule| {
            let weight = *stage.weights.get(rule.id())?;
            (weight > 0.0).then_some((rule.as_ref(), weight))
        })
        .partition(|(rule, _)| rule.penalty());
    let total: f64 = additive.iter().map(|&(_, weight)| weight).sum();
    stage
        .scenes
        .iter()
        .map(|scene| {
            if total <= 0.0 {
                return Score {
                    scene_id: scene.scene_id.clone(),
                    score: 0.0,
                    contributions: Vec::new(),
                };
            }
            let mut contributions: Vec<(&'static str, f64)> = additive
                .iter()
                .map(|&(rule, weight)| {
                    (
                        rule.id(),
                        weight * rule.value(scene, board, now_ms).clamp(0.0, 1.0) / total,
                    )
                })
                .collect();
            let mut score: f64 = contributions.iter().map(|&(_, value)| value).sum();
            for &(rule, weight) in &penalties {
                let value = rule.value(scene, board, now_ms).clamp(0.0, 1.0);
                let next = score * (1.0 - weight / MAX_WEIGHT * (1.0 - value));
                if next < score {
                    contributions.push((rule.id(), next - score));
                }
                score = next;
            }
            Score {
                scene_id: scene.scene_id.clone(),
                score,
                contributions,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use bridge_contract::{SignalSubject, SignalSubjectType, signal_kind};

    use super::*;
    use crate::signal::Observation;
    use crate::testing::{camera, scene, stage_two_people};

    fn board(speaking: &[&str]) -> SignalBoard {
        let mut board = SignalBoard::default();
        for &person in speaking {
            board.put(Observation {
                kind: signal_kind::SPEAKING,
                subject: SignalSubject {
                    subject_type: SignalSubjectType::Person,
                    id: person.to_owned(),
                },
                value: 1.0,
                confidence: 1.0,
                at_ms: 0,
                ttl_ms: 500,
                source: "speaker",
            });
        }
        board
    }

    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    fn standard() -> Vec<Box<dyn Rule>> {
        vec![Box::new(SpeakerRule), Box::new(ShotRule), Box::new(PriorityRule)]
    }

    #[test]
    fn speaker_is_neutral_in_silence() {
        let stage = stage_two_people();
        for scene in &stage.scenes {
            assert!(near(SpeakerRule.value(scene, &board(&[]), 0), 0.5));
        }
    }

    #[test]
    fn speaker_rewards_coverage_and_punishes_silent_only() {
        let stage = stage_two_people();
        let (anna, marek, wide) = (&stage.scenes[0], &stage.scenes[1], &stage.scenes[2]);
        let one = board(&["anna"]);
        assert!(near(SpeakerRule.value(anna, &one, 0), 1.0));
        assert!(near(SpeakerRule.value(wide, &one, 0), 1.0));
        assert!(near(SpeakerRule.value(marek, &one, 0), 0.0));
        let both = board(&["anna", "marek"]);
        assert!(near(SpeakerRule.value(anna, &both, 0), 0.75));
        assert!(near(SpeakerRule.value(wide, &both, 0), 1.0));
    }

    #[test]
    fn shot_prefers_close_for_one_speaker_and_wide_otherwise() {
        let stage = stage_two_people();
        let (anna, marek, wide) = (&stage.scenes[0], &stage.scenes[1], &stage.scenes[2]);
        let one = board(&["anna"]);
        assert!(near(ShotRule.value(anna, &one, 0), 1.0));
        // A close-up of someone who is silent does not help.
        assert!(near(ShotRule.value(marek, &one, 0), 0.0));
        assert!(near(ShotRule.value(wide, &one, 0), 0.0));
        for none_or_many in [board(&[]), board(&["anna", "marek"])] {
            assert!(near(ShotRule.value(wide, &none_or_many, 0), 1.0));
            assert!(near(ShotRule.value(anna, &none_or_many, 0), 0.0));
        }
    }

    #[test]
    fn shot_averages_the_cameras_of_a_scene() {
        let mixed = scene(
            "mixed",
            vec![
                camera("a", Shot::Close, 3, &["anna"]),
                camera("b", Shot::Wide, 3, &["anna", "marek"]),
                camera("c", Shot::Unknown, 3, &[]),
            ],
        );
        // One speaker: close 1.0, wide 0.0, unknown 0.5.
        assert!(near(ShotRule.value(&mixed, &board(&["anna"]), 0), 0.5));
    }

    #[test]
    fn priority_maps_one_to_zero_and_five_to_one() {
        let low = scene("low", vec![camera("a", Shot::Wide, 1, &[])]);
        let high = scene("high", vec![camera("a", Shot::Wide, 5, &[])]);
        let both = scene(
            "both",
            vec![camera("a", Shot::Wide, 1, &[]), camera("b", Shot::Wide, 5, &[])],
        );
        let empty = board(&[]);
        assert!(near(PriorityRule.value(&low, &empty, 0), 0.0));
        assert!(near(PriorityRule.value(&high, &empty, 0), 1.0));
        assert!(near(PriorityRule.value(&both, &empty, 0), 0.5));
    }

    #[test]
    fn contributions_add_up_to_the_score() {
        let stage = stage_two_people();
        let scores = score_scenes(&stage, &standard(), &board(&["anna"]), 0);
        assert_eq!(scores.len(), 3);
        for score in &scores {
            let sum: f64 = score.contributions.iter().map(|&(_, v)| v).sum();
            assert!(near(sum, score.score));
        }
        // Anna: (5*1 + 3*1 + 1*0.75) / 9.
        assert!(near(scores[0].score, 8.75 / 9.0));
        assert!(near(scores[2].score, 5.5 / 9.0));
        assert!(near(scores[1].score, 0.75 / 9.0));
    }

    #[test]
    fn zero_weights_score_zero() {
        let mut stage = stage_two_people();
        for weight in stage.weights.values_mut() {
            *weight = 0.0;
        }
        let scores = score_scenes(&stage, &standard(), &board(&["anna"]), 0);
        assert!(scores.iter().all(|s| s.score == 0.0 && s.contributions.is_empty()));
    }

    fn covered(cameras: &[(&str, f64)]) -> SignalBoard {
        let mut board = board(&["anna"]);
        for &(camera, value) in cameras {
            board.put(Observation {
                kind: signal_kind::OCCLUDED,
                subject: SignalSubject {
                    subject_type: SignalSubjectType::Camera,
                    id: camera.to_owned(),
                },
                value,
                confidence: 1.0,
                at_ms: 0,
                ttl_ms: 1500,
                source: "occlusion",
            });
        }
        board
    }

    fn with_occlusion() -> Vec<Box<dyn Rule>> {
        let mut rules = standard();
        rules.push(Box::new(OcclusionRule));
        rules
    }

    #[test]
    fn occlusion_rule_is_zero_for_a_scene_with_a_covered_camera() {
        let two = scene(
            "two",
            vec![camera("a", Shot::Close, 3, &[]), camera("b", Shot::Close, 3, &[])],
        );
        assert!(near(OcclusionRule.value(&two, &covered(&[("b", 1.0)]), 0), 0.0));
        assert!(near(OcclusionRule.value(&two, &covered(&[]), 0), 1.0));
        assert!(near(OcclusionRule.value(&two, &covered(&[("b", 0.0)]), 0), 1.0));
        assert!(OcclusionRule.penalty());
    }

    #[test]
    fn a_penalty_multiplies_and_is_listed_only_when_it_lowers() {
        let stage = stage_two_people();
        let scores = score_scenes(&stage, &with_occlusion(), &covered(&[("camera-1", 1.0)]), 0);
        // Anna's close-up: 8.75 / 9 before the penalty, 0 after, and the penalty takes all of it.
        assert!(near(scores[0].score, 0.0));
        let (rule, value) = *scores[0].contributions.last().expect("contribution");
        assert_eq!(rule, "occlusion");
        assert!(near(value, -8.75 / 9.0));
        assert!(near(scores[2].score, 5.5 / 9.0));
        assert!(scores[2].contributions.iter().all(|&(rule, _)| rule != "occlusion"));
        for score in &scores {
            let sum: f64 = score.contributions.iter().map(|&(_, v)| v).sum();
            assert!(near(sum, score.score));
        }
    }

    #[test]
    fn healthy_scenes_score_as_without_the_rule() {
        let stage = stage_two_people();
        let plain = score_scenes(&stage, &standard(), &board(&["anna"]), 0);
        let with = score_scenes(&stage, &with_occlusion(), &covered(&[]), 0);
        assert_eq!(plain, with);
    }

    #[test]
    fn the_penalty_follows_the_weight() {
        let mut stage = stage_two_people();
        let board = covered(&[("camera-1", 1.0)]);
        stage.weights.insert("occlusion".to_owned(), 3.0);
        let scores = score_scenes(&stage, &with_occlusion(), &board, 0);
        assert!(near(scores[0].score, 8.75 / 9.0 * 0.4));
        stage.weights.insert("occlusion".to_owned(), 1.0);
        let scores = score_scenes(&stage, &with_occlusion(), &board, 0);
        assert!(near(scores[0].score, 8.75 / 9.0 * 0.8));
        stage.weights.remove("occlusion");
        let scores = score_scenes(&stage, &with_occlusion(), &board, 0);
        assert!(near(scores[0].score, 8.75 / 9.0));
    }

    fn faceless(cameras: &[(&str, f64)]) -> SignalBoard {
        let mut board = board(&["anna"]);
        for &(camera, value) in cameras {
            board.put(Observation {
                kind: signal_kind::FACE_VISIBLE,
                subject: SignalSubject {
                    subject_type: SignalSubjectType::Camera,
                    id: camera.to_owned(),
                },
                value,
                confidence: 1.0,
                at_ms: 0,
                ttl_ms: 1500,
                source: "face",
            });
        }
        board
    }

    fn with_face() -> Vec<Box<dyn Rule>> {
        let mut rules = standard();
        rules.push(Box::new(FaceRule));
        rules
    }

    #[test]
    fn face_rule_is_zero_for_a_scene_whose_close_camera_sees_no_face() {
        let close = scene("close", vec![camera("a", Shot::Close, 3, &["anna"])]);
        assert!(near(FaceRule.value(&close, &faceless(&[("a", 0.0)]), 0), 0.0));
        assert!(near(FaceRule.value(&close, &faceless(&[("a", 1.0)]), 0), 1.0));
        assert!(near(FaceRule.value(&close, &faceless(&[]), 0), 1.0));
        // A signal that expired counts as none.
        assert!(near(FaceRule.value(&close, &faceless(&[("a", 0.0)]), 2000), 1.0));
        assert!(FaceRule.penalty());
    }

    #[test]
    fn the_face_penalty_follows_the_weight() {
        let mut stage = stage_two_people();
        let board = faceless(&[("camera-1", 0.0)]);
        stage.weights.insert("face".to_owned(), 3.0);
        let scores = score_scenes(&stage, &with_face(), &board, 0);
        assert!(near(scores[0].score, 8.75 / 9.0 * 0.4), "{}", scores[0].score);
        assert!((scores[0].score - 0.389).abs() < 0.001);
        stage.weights.insert("face".to_owned(), 2.0);
        let scores = score_scenes(&stage, &with_face(), &board, 0);
        assert!((scores[0].score - 0.583).abs() < 0.001);
        stage.weights.remove("face");
        let scores = score_scenes(&stage, &with_face(), &board, 0);
        assert!(near(scores[0].score, 8.75 / 9.0));
        assert!(scores[0].contributions.iter().all(|&(rule, _)| rule != "face"));
    }

    #[test]
    fn a_wide_camera_without_a_face_costs_nothing() {
        let stage = stage_two_people();
        let plain = score_scenes(&stage, &standard(), &board(&["anna"]), 0);
        let with = score_scenes(&stage, &with_face(), &faceless(&[("camera-3", 0.0)]), 0);
        assert_eq!(plain, with);
        // The same for a close camera that aims at nobody.
        let nobody = scene("nobody", vec![camera("n", Shot::Close, 3, &[])]);
        assert!(near(FaceRule.value(&nobody, &faceless(&[("n", 0.0)]), 0), 1.0));
    }
}
