//! The director without thread and clock.

use bridge_contract::{
    AudioLevels, DecisionReason, DirectorDecision, DirectorMode, DirectorStatePayload, RuleContribution, SceneId,
    SceneScore, Signal, director_reason,
};

use crate::analyzer::{Analyzer, AnalyzerInput, CameraFrame, FaceReading};
use crate::decide::{Timing, decide};
use crate::face::FaceAnalyzer;
use crate::occlusion::OcclusionAnalyzer;
use crate::rules::{
    FaceRule, OcclusionRule, PriorityRule, RULE_FACE, RULE_OCCLUSION, Rule, Score, ShotRule, SpeakerRule, score_scenes,
};
use crate::signal::SignalBoard;
use crate::speaker::SpeakerAnalyzer;
use crate::stage::Stage;

/// How long to wait after the session refused a switch.
const RETRY_MS: u64 = 1000;

/// The scene on Program and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// The scene on Program.
    pub scene_id: SceneId,
    /// When it was chosen, in the director's time.
    pub at_ms: u64,
    /// Why.
    pub reason: DecisionReason,
}

/// Analyses, rules and the state of the choice.
pub struct Director {
    analyzers: Vec<Box<dyn Analyzer>>,
    rules: Vec<Box<dyn Rule>>,
    board: SignalBoard,
    stage: Stage,
    mode: DirectorMode,
    /// `auto` without switching: the operator put a scene on Program that is not the director's.
    paused: bool,
    /// The pause came from director.pause: resuming keeps the shot lock and the time of the decision.
    hold: bool,
    program: Option<SceneId>,
    seen_program: bool,
    last_change_ms: Option<u64>,
    decision: Option<Decision>,
    scores: Vec<Score>,
    retry_at_ms: u64,
}

impl std::fmt::Debug for Director {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Director")
            .field("mode", &self.mode)
            .field("program", &self.program)
            .field("decision", &self.decision)
            .finish_non_exhaustive()
    }
}

impl Director {
    /// The speaker, occlusion and face analyses and their rules.
    pub fn standard() -> Self {
        Self::new(
            vec![
                Box::new(SpeakerAnalyzer::default()),
                Box::new(OcclusionAnalyzer::default()),
                Box::new(FaceAnalyzer::default()),
            ],
            vec![
                Box::new(SpeakerRule),
                Box::new(ShotRule),
                Box::new(PriorityRule),
                Box::new(OcclusionRule),
                Box::new(FaceRule),
            ],
        )
    }

    /// A director with the given analyses and rules, in manual mode, without a document.
    pub fn new(analyzers: Vec<Box<dyn Analyzer>>, rules: Vec<Box<dyn Rule>>) -> Self {
        Self {
            analyzers,
            rules,
            board: SignalBoard::default(),
            stage: Stage::default(),
            mode: DirectorMode::Manual,
            paused: false,
            hold: false,
            program: None,
            seen_program: false,
            last_change_ms: None,
            decision: None,
            scores: Vec::new(),
            retry_at_ms: 0,
        }
    }

    /// The document changed. With `new_project` it is another project: forget signals, the
    /// analyses' state and the timing. Otherwise (an edit of the same project) only the stage is
    /// replaced and the state of people that are gone is dropped.
    pub fn set_stage(&mut self, stage: Stage, new_project: bool) {
        self.stage = stage;
        if new_project {
            self.paused = false;
            self.hold = false;
            for analyzer in &mut self.analyzers {
                analyzer.reset();
            }
            self.board.clear();
            self.seen_program = false;
            self.program = None;
            self.last_change_ms = None;
            self.decision = None;
            self.scores.clear();
        } else {
            for analyzer in &mut self.analyzers {
                analyzer.stage_changed(&self.stage);
            }
            self.board.retain_people(&self.stage.people);
        }
    }

    /// The Program scene as the session reports it.
    pub fn observe_program(&mut self, scene: Option<SceneId>, now_ms: u64) {
        let first = !self.seen_program;
        if !first && scene == self.program {
            return;
        }
        self.seen_program = true;
        if !first {
            self.last_change_ms = Some(now_ms);
        }
        self.program = scene;
        self.decision = match (&self.mode, &self.program) {
            (DirectorMode::Manual, Some(scene_id)) => Some(operator_decision(scene_id, now_ms)),
            _ => None,
        };
    }

    /// Returns `true` when the mode changed.
    pub fn set_mode(&mut self, mode: DirectorMode, now_ms: u64) -> bool {
        if mode == self.mode {
            return false;
        }
        self.mode = mode;
        self.paused = false;
        self.hold = false;
        self.decision = match (mode, &self.program) {
            (DirectorMode::Manual, Some(scene_id)) => Some(operator_decision(scene_id, now_ms)),
            _ => None,
        };
        true
    }

    /// The operator put `scene` on Program while the director is in `auto` (`keepAuto`). A scene the
    /// director evaluates becomes its new shot (`paused` false); any other scene pauses it.
    pub fn operator_pick(&mut self, scene: SceneId, paused: bool, now_ms: u64) {
        self.seen_program = true;
        self.last_change_ms = Some(now_ms);
        self.paused = paused;
        self.hold = false;
        self.decision = Some(operator_decision(&scene, now_ms));
        self.program = Some(scene);
    }

    /// `director.pause`: stop switching and keep Program. Only in `auto` and when not paused yet.
    /// Returns whether it paused. The decision keeps its scene and time and gets the reason `operator`.
    pub fn pause(&mut self, now_ms: u64) -> bool {
        if self.mode != DirectorMode::Auto || self.paused {
            return false;
        }
        self.paused = true;
        self.hold = true;
        if let Some(decision) = &mut self.decision {
            decision.reason = operator_reason();
        } else if let Some(scene) = &self.program {
            self.decision = Some(operator_decision(scene, now_ms));
        }
        true
    }

    /// The operator asked for `auto` while the director is paused. Returns whether it was paused.
    /// After [`Director::pause`] the shot goes on: the decision keeps its scene and time, gets its
    /// usual reason again, and `minShotMs` still counts from the last Program change. After a pick
    /// outside the director the next `evaluate` may switch at once.
    pub fn resume(&mut self, now_ms: u64) -> bool {
        if !self.paused {
            return false;
        }
        self.paused = false;
        if self.hold {
            self.hold = false;
            if let Some(scene) = self.decision.as_ref().map(|decision| decision.scene_id.clone()) {
                let reason = self.reason_for(&scene, now_ms);
                if let Some(decision) = &mut self.decision {
                    decision.reason = reason;
                }
            }
        } else {
            self.last_change_ms = None;
            self.decision = None;
        }
        true
    }

    /// Whether the director is paused (see [`Director::operator_pick`]).
    pub fn paused(&self) -> bool {
        self.paused
    }

    /// Feed one `audio.levels` reading to the analyses that read levels.
    pub fn on_levels(&mut self, levels: &AudioLevels, now_ms: u64) {
        let mut out = Vec::new();
        for analyzer in &mut self.analyzers {
            if analyzer.inputs().contains(&AnalyzerInput::Levels) {
                analyzer.on_levels(levels, &self.stage, now_ms, &mut out);
            }
        }
        for observation in out {
            self.board.put(observation);
        }
    }

    /// Feed one small camera frame to the analyses that read frames.
    pub fn on_frame(&mut self, frame: &CameraFrame, now_ms: u64) {
        let mut out = Vec::new();
        for analyzer in &mut self.analyzers {
            if analyzer
                .inputs()
                .iter()
                .any(|input| matches!(input, AnalyzerInput::Frames { .. }))
            {
                analyzer.on_frame(frame, &self.stage, now_ms, &mut out);
            }
        }
        for observation in out {
            self.board.put(observation);
        }
    }

    /// Feed one face reading of the downloaded package to the analyses that read faces.
    pub fn on_faces(&mut self, reading: &FaceReading, now_ms: u64) {
        let mut out = Vec::new();
        for analyzer in &mut self.analyzers {
            if analyzer.inputs().contains(&AnalyzerInput::Faces) {
                analyzer.on_faces(reading, &self.stage, now_ms, &mut out);
            }
        }
        for observation in out {
            self.board.put(observation);
        }
    }

    /// Prune signals, score the scenes, and in auto mode say where to switch.
    pub fn evaluate(&mut self, now_ms: u64) -> Option<SceneId> {
        self.board.prune(now_ms);
        self.scores = score_scenes(&self.stage, &self.rules, &self.board, now_ms);
        if self.mode != DirectorMode::Auto {
            return None;
        }
        // An operator pick keeps its reason until the director switches (or resumes).
        if self.decision.is_none()
            && let Some(program) = self.program.clone()
        {
            self.decision = Some(self.decision_for(program, now_ms));
        }
        // Scores and signals go on while it waits for the operator.
        if self.paused {
            return None;
        }
        // Every analysis off: nothing to choose by.
        if self.scores.iter().all(|score| score.contributions.is_empty()) || now_ms < self.retry_at_ms {
            return None;
        }
        decide(
            &self.scores,
            self.program.as_ref(),
            Timing {
                now_ms,
                last_change_ms: self.last_change_ms,
            },
            &self.stage.limits,
        )
    }

    /// The session accepted the switch.
    pub fn switched(&mut self, scene: SceneId, now_ms: u64) {
        let left = self.program.replace(scene.clone());
        self.seen_program = true;
        self.last_change_ms = Some(now_ms);
        // Leaving a scene with a covered camera for one without says so. A covered camera also
        // "sees no face", so the covered lens comes first, then the missing face.
        let covered = match (
            self.occluded_camera_of(left.as_ref(), now_ms),
            self.occluded_camera_of(Some(&scene), now_ms),
        ) {
            (Some(camera_id), None) => Some(camera_id),
            _ => None,
        };
        let faceless = if covered.is_some() {
            None
        } else {
            match (
                self.faceless_camera_of(left.as_ref(), now_ms),
                self.faceless_camera_of(Some(&scene), now_ms),
            ) {
                (Some(camera_id), None) => Some(camera_id),
                _ => None,
            }
        };
        let because = |code: &str, camera_id: String| DecisionReason {
            code: code.to_owned(),
            person_id: None,
            camera_id: Some(camera_id),
        };
        self.decision = Some(match (covered, faceless) {
            (Some(camera_id), _) => Decision {
                scene_id: scene,
                at_ms: now_ms,
                reason: because(director_reason::CAMERA_OCCLUDED, camera_id),
            },
            (None, Some(camera_id)) => Decision {
                scene_id: scene,
                at_ms: now_ms,
                reason: because(director_reason::FACE_MISSING, camera_id),
            },
            (None, None) => self.decision_for(scene, now_ms),
        });
    }

    /// First close or medium camera of `scene` that sees no face, in studio order, if the
    /// director evaluates the scene and `face` counts in the score.
    fn faceless_camera_of(&self, scene: Option<&SceneId>, now_ms: u64) -> Option<String> {
        if !self.stage.weights.get(RULE_FACE).is_some_and(|weight| *weight > 0.0) {
            return None;
        }
        let faceless = self.board.faceless_cameras(now_ms);
        self.stage
            .scenes
            .iter()
            .find(|candidate| Some(&candidate.scene_id) == scene)?
            .cameras
            .iter()
            .find(|camera| camera.wants_face() && faceless.contains(&camera.camera_id))
            .map(|camera| camera.camera_id.clone())
    }

    /// First covered camera of `scene` in studio order, if the director evaluates the scene.
    fn occluded_camera_of(&self, scene: Option<&SceneId>, now_ms: u64) -> Option<String> {
        // A rule with weight 0 does not count in the score, so it gives no reason either.
        if !self
            .stage
            .weights
            .get(RULE_OCCLUSION)
            .is_some_and(|weight| *weight > 0.0)
        {
            return None;
        }
        let covered = self.board.occluded_cameras(now_ms);
        self.stage
            .scenes
            .iter()
            .find(|candidate| Some(&candidate.scene_id) == scene)?
            .cameras
            .iter()
            .find(|camera| covered.contains(&camera.camera_id))
            .map(|camera| camera.camera_id.clone())
    }

    /// The session refused it. Try again in 1 s at the earliest.
    pub fn switch_failed(&mut self, now_ms: u64) {
        self.retry_at_ms = now_ms.saturating_add(RETRY_MS);
    }

    /// The state as `director.state` carries it. `at` turns the director's time into RFC 3339.
    pub fn payload(&self, now_ms: u64, at: &dyn Fn(u64) -> String) -> DirectorStatePayload {
        let mut signals: Vec<(&str, &str, Signal)> = self
            .board
            .alive(now_ms)
            .map(|observation| {
                (
                    observation.subject.id.as_str(),
                    observation.kind,
                    observation.to_contract(at),
                )
            })
            .collect();
        signals.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        DirectorStatePayload {
            mode: self.mode,
            failed: false,
            paused: self.paused,
            decision: self.decision.as_ref().map(|decision| DirectorDecision {
                scene_id: decision.scene_id.clone(),
                at: at(decision.at_ms),
                reason: decision.reason.clone(),
            }),
            signals: signals.into_iter().map(|(_, _, signal)| signal).collect(),
            scores: self
                .scores
                .iter()
                .map(|score| SceneScore {
                    scene_id: score.scene_id.clone(),
                    score: score.score,
                    contributions: score
                        .contributions
                        .iter()
                        .map(|&(rule, value)| RuleContribution {
                            rule: rule.to_owned(),
                            value,
                        })
                        .collect(),
                })
                .collect(),
            plugin: None,
            next: None,
        }
    }

    /// Mode, pause and decision, to tell when a reliable `director.state` is due.
    pub fn summary(&self) -> (DirectorMode, bool, Option<Decision>) {
        (self.mode, self.paused, self.decision.clone())
    }

    fn decision_for(&self, scene_id: SceneId, now_ms: u64) -> Decision {
        let reason = self.reason_for(&scene_id, now_ms);
        Decision {
            scene_id,
            at_ms: now_ms,
            reason,
        }
    }

    fn reason_for(&self, scene_id: &SceneId, now_ms: u64) -> DecisionReason {
        let speakers = self.board.speakers(now_ms);
        let plain = |code: &str| DecisionReason {
            code: code.to_owned(),
            person_id: None,
            camera_id: None,
        };
        if speakers.is_empty() {
            return plain(director_reason::SILENCE_WIDE);
        }
        let Some(scene) = self.stage.scenes.iter().find(|scene| &scene.scene_id == scene_id) else {
            return plain(director_reason::SCORE);
        };
        let shown: Vec<&String> = speakers
            .iter()
            .filter(|person| scene.people.contains(*person))
            .collect();
        match shown.as_slice() {
            [] => plain(director_reason::SCORE),
            [person] => DecisionReason {
                code: director_reason::SPEAKER.to_owned(),
                person_id: Some((*person).clone()),
                camera_id: scene
                    .cameras
                    .iter()
                    .find(|camera| camera.people.contains(*person))
                    .map(|camera| camera.camera_id.clone()),
            },
            _ => plain(director_reason::SPEAKER),
        }
    }
}

fn operator_decision(scene_id: &SceneId, now_ms: u64) -> Decision {
    Decision {
        scene_id: scene_id.clone(),
        at_ms: now_ms,
        reason: operator_reason(),
    }
}

fn operator_reason() -> DecisionReason {
    DecisionReason {
        code: director_reason::OPERATOR.to_owned(),
        person_id: None,
        camera_id: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{levels, stage_two_people};

    const LOUD: f64 = -20.0;
    const QUIET: f64 = -60.0;

    fn id(name: &str) -> SceneId {
        SceneId::from(name)
    }

    fn director(mode: DirectorMode, program: &str) -> Director {
        let mut director = Director::standard();
        director.set_stage(stage_two_people(), true);
        director.set_mode(mode, 0);
        director.observe_program(Some(id(program)), 0);
        director
    }

    fn feed(director: &mut Director, now: u64, anna: f64, marek: f64) {
        director.on_levels(&levels(&[("ch-anna", anna), ("ch-marek", marek)]), now);
    }

    fn at(ms: u64) -> String {
        format!("t{ms}")
    }

    /// Run one tick and apply a switch like the runner does.
    fn tick(director: &mut Director, now: u64) -> Option<SceneId> {
        let target = director.evaluate(now);
        if let Some(target) = &target {
            director.switched(target.clone(), now);
        }
        target
    }

    #[test]
    fn manual_mode_scores_but_never_switches() {
        let mut d = director(DirectorMode::Manual, "scene-wide");
        feed(&mut d, 100, LOUD, QUIET);
        assert_eq!(d.evaluate(100), None);
        assert_eq!(d.payload(100, &at).scores.len(), 3);
    }

    #[test]
    fn first_program_seen_does_not_start_min_shot() {
        let mut d = director(DirectorMode::Auto, "scene-wide");
        feed(&mut d, 0, LOUD, QUIET);
        assert_eq!(d.evaluate(0), Some(id("scene-anna")));
    }

    #[test]
    fn a_later_program_change_does_start_it() {
        let mut d = director(DirectorMode::Auto, "scene-wide");
        d.observe_program(Some(id("scene-marek")), 1000);
        feed(&mut d, 1100, LOUD, QUIET);
        assert_eq!(d.evaluate(1100), None);
        feed(&mut d, 4000, LOUD, QUIET);
        assert_eq!(d.evaluate(4000), Some(id("scene-anna")));
    }

    #[test]
    fn an_operator_change_in_manual_sets_reason_operator() {
        let mut d = director(DirectorMode::Manual, "scene-wide");
        d.observe_program(Some(id("scene-anna")), 500);
        let state = d.payload(500, &at);
        let decision = state.decision.expect("decision");
        assert_eq!(decision.scene_id, id("scene-anna"));
        assert_eq!(decision.reason.code, director_reason::OPERATOR);
        assert_eq!(decision.at, "t500");
    }

    #[test]
    fn an_operator_pick_of_a_director_scene_starts_a_new_shot() {
        let mut d = director(DirectorMode::Auto, "scene-wide");
        feed(&mut d, 0, LOUD, QUIET);
        assert_eq!(tick(&mut d, 0), Some(id("scene-anna")));
        d.operator_pick(id("scene-marek"), false, 5000);
        let state = d.payload(5000, &at);
        assert!(!state.paused);
        let decision = state.decision.expect("decision");
        assert_eq!(
            (decision.scene_id, decision.reason.code.as_str()),
            (id("scene-marek"), director_reason::OPERATOR)
        );
        assert_eq!(decision.at, "t5000");
        for now in (5000..8000).step_by(100) {
            feed(&mut d, now, LOUD, QUIET);
            assert_eq!(d.evaluate(now), None, "min shot at {now}");
        }
        feed(&mut d, 8000, LOUD, QUIET);
        assert_eq!(tick(&mut d, 8000), Some(id("scene-anna")));
        let reason = d.payload(8000, &at).decision.expect("decision").reason.code;
        assert_eq!(reason, director_reason::SPEAKER);
    }

    #[test]
    fn the_operator_reason_stays_until_the_director_switches() {
        let mut d = director(DirectorMode::Auto, "scene-wide");
        d.operator_pick(id("scene-marek"), false, 1000);
        for now in (1000..2000).step_by(100) {
            feed(&mut d, now, QUIET, QUIET);
            assert_eq!(d.evaluate(now), None);
            assert_eq!(d.summary().2.expect("decision").reason.code, director_reason::OPERATOR);
        }
    }

    #[test]
    fn a_pick_outside_the_director_pauses_it() {
        let mut d = director(DirectorMode::Auto, "scene-wide");
        d.operator_pick(id("break"), true, 1000);
        for now in (1000..12_000).step_by(100) {
            feed(&mut d, now, LOUD, QUIET);
            assert_eq!(d.evaluate(now), None, "paused at {now}");
        }
        let state = d.payload(12_000, &at);
        assert!(state.paused);
        assert_eq!(state.mode, DirectorMode::Auto);
        assert_eq!(state.scores.len(), 3);
        assert_eq!(state.decision.expect("decision").reason.code, director_reason::OPERATOR);
    }

    #[test]
    fn resume_skips_min_shot() {
        let mut d = director(DirectorMode::Auto, "scene-wide");
        d.operator_pick(id("scene-marek"), true, 1000);
        feed(&mut d, 1500, LOUD, QUIET);
        assert_eq!(d.evaluate(1500), None);
        assert!(d.resume(1500));
        assert!(!d.resume(1500));
        feed(&mut d, 1500, LOUD, QUIET);
        assert_eq!(d.evaluate(1500), Some(id("scene-anna")));
    }

    #[test]
    fn a_pause_holds_the_shot_while_someone_else_speaks() {
        let mut d = director(DirectorMode::Auto, "scene-wide");
        feed(&mut d, 0, LOUD, QUIET);
        assert_eq!(tick(&mut d, 0), Some(id("scene-anna")));
        assert!(d.pause(5000));
        assert!(!d.pause(5000));
        for now in (5000..12_000).step_by(100) {
            feed(&mut d, now, QUIET, LOUD);
            assert_eq!(d.evaluate(now), None, "paused at {now}");
        }
        let state = d.payload(12_000, &at);
        assert!(state.paused);
        assert_eq!(state.mode, DirectorMode::Auto);
        assert_eq!(state.scores.len(), 3);
        let decision = state.decision.expect("decision");
        assert_eq!(
            (decision.scene_id, decision.reason.code.as_str(), decision.at.as_str()),
            (id("scene-anna"), director_reason::OPERATOR, "t0")
        );
    }

    #[test]
    fn resume_after_a_pause_follows_the_rules() {
        let mut d = director(DirectorMode::Auto, "scene-wide");
        feed(&mut d, 0, LOUD, QUIET);
        assert_eq!(tick(&mut d, 0), Some(id("scene-anna")));
        assert!(d.pause(5000));
        for now in (5000..12_000).step_by(100) {
            feed(&mut d, now, QUIET, LOUD);
            assert_eq!(d.evaluate(now), None, "paused at {now}");
        }
        assert!(d.resume(12_000));
        let decision = d.payload(12_000, &at).decision.expect("decision");
        assert_eq!(decision.at, "t0");
        assert_ne!(decision.reason.code, director_reason::OPERATOR);
        let switched = (12_000..15_000).step_by(100).find_map(|now| {
            feed(&mut d, now, QUIET, LOUD);
            tick(&mut d, now)
        });
        assert_eq!(switched, Some(id("scene-marek")));
    }

    #[test]
    fn resume_after_a_short_pause_keeps_the_shot_lock() {
        let mut d = director(DirectorMode::Auto, "scene-wide");
        feed(&mut d, 0, LOUD, QUIET);
        assert_eq!(tick(&mut d, 0), Some(id("scene-anna")));
        assert!(d.pause(500));
        assert!(d.resume(1000));
        for now in (1000..3000).step_by(100) {
            feed(&mut d, now, QUIET, LOUD);
            assert_eq!(tick(&mut d, now), None, "shot lock at {now}");
        }
        feed(&mut d, 3000, QUIET, LOUD);
        assert_eq!(tick(&mut d, 3000), Some(id("scene-marek")));
    }

    #[test]
    fn pause_does_nothing_in_manual_and_when_paused_by_a_pick() {
        let mut manual = director(DirectorMode::Manual, "scene-wide");
        assert!(!manual.pause(0));
        assert!(!manual.paused());
        let mut d = director(DirectorMode::Auto, "scene-wide");
        d.operator_pick(id("break"), true, 1000);
        assert!(!d.pause(1200));
        assert!(d.resume(1500));
        feed(&mut d, 1500, LOUD, QUIET);
        assert_eq!(d.evaluate(1500), Some(id("scene-anna")));
    }

    #[test]
    fn a_pick_after_a_pause_follows_the_pick() {
        let mut d = director(DirectorMode::Auto, "scene-wide");
        assert!(d.pause(0));
        d.operator_pick(id("scene-marek"), false, 1000);
        assert!(!d.paused());
        for now in (1000..4000).step_by(100) {
            feed(&mut d, now, LOUD, QUIET);
            assert_eq!(d.evaluate(now), None, "min shot at {now}");
        }
        feed(&mut d, 4000, LOUD, QUIET);
        assert_eq!(d.evaluate(4000), Some(id("scene-anna")));

        let mut d = director(DirectorMode::Auto, "scene-wide");
        assert!(d.pause(0));
        d.operator_pick(id("break"), true, 1000);
        assert!(d.resume(1100));
        feed(&mut d, 1100, LOUD, QUIET);
        assert_eq!(d.evaluate(1100), Some(id("scene-anna")));
    }

    #[test]
    fn manual_and_a_new_project_end_the_pause_and_an_edit_keeps_it() {
        let mut d = director(DirectorMode::Auto, "scene-wide");
        d.operator_pick(id("break"), true, 1000);
        d.set_stage(stage_two_people(), false);
        assert!(d.paused());
        d.set_stage(stage_two_people(), true);
        assert!(!d.paused());
        d.operator_pick(id("break"), true, 2000);
        d.set_mode(DirectorMode::Manual, 3000);
        assert!(!d.paused());
        // The same for the operator's pause.
        d.set_mode(DirectorMode::Auto, 4000);
        assert!(d.pause(4000));
        d.set_stage(stage_two_people(), false);
        assert!(d.paused());
        d.set_stage(stage_two_people(), true);
        assert!(!d.paused());
        assert!(d.pause(5000));
        d.set_mode(DirectorMode::Manual, 6000);
        assert!(!d.paused());
    }

    #[test]
    fn a_pick_of_a_director_scene_ends_the_pause() {
        let mut d = director(DirectorMode::Auto, "scene-wide");
        d.operator_pick(id("break"), true, 1000);
        assert!(d.paused());
        d.operator_pick(id("scene-anna"), false, 2000);
        assert!(!d.paused());
        assert!(!d.payload(2000, &at).paused);
    }

    #[test]
    fn a_refused_switch_waits_a_second() {
        let mut d = director(DirectorMode::Auto, "scene-wide");
        feed(&mut d, 0, LOUD, QUIET);
        assert!(d.evaluate(0).is_some());
        d.switch_failed(0);
        feed(&mut d, 500, LOUD, QUIET);
        assert_eq!(d.evaluate(500), None);
        feed(&mut d, 1000, LOUD, QUIET);
        assert!(d.evaluate(1000).is_some());
    }

    #[test]
    fn payload_lists_live_signals_sorted_and_scores_in_document_order() {
        let mut d = director(DirectorMode::Auto, "scene-anna");
        feed(&mut d, 100, LOUD, -50.0);
        d.evaluate(100);
        let state = d.payload(100, &at);
        let keys: Vec<(String, String)> = state
            .signals
            .iter()
            .map(|s| (s.subject.id.clone(), s.kind.clone()))
            .collect();
        assert_eq!(
            keys,
            [
                ("anna", "audio_level"),
                ("anna", "speaking"),
                ("marek", "audio_level"),
                ("marek", "speaking")
            ]
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
        );
        let ids: Vec<&str> = state.scores.iter().map(|s| s.scene_id.0.as_str()).collect();
        assert_eq!(ids, ["scene-anna", "scene-marek", "scene-wide"]);
        // Expired signals are not listed.
        assert!(d.payload(700, &at).signals.is_empty());
    }

    #[test]
    fn two_microphones_drive_the_program() {
        let mut d = director(DirectorMode::Auto, "scene-wide");
        let mut changes: Vec<(u64, SceneId)> = Vec::new();
        let mut reasons: Vec<(u64, DecisionReason)> = Vec::new();
        for now in (0..=12_000).step_by(100) {
            let (anna, marek) = match now {
                0..=4900 => (LOUD, QUIET),
                6000..=11_900 => (QUIET, LOUD),
                _ => (QUIET, QUIET),
            };
            feed(&mut d, now, anna, marek);
            if let Some(target) = tick(&mut d, now) {
                changes.push((now, target));
                reasons.push((now, d.summary().2.expect("decision").reason));
            }
        }
        assert_eq!(changes[0], (0, id("scene-anna")));
        assert_eq!(reasons[0].1.code, director_reason::SPEAKER);
        assert_eq!(reasons[0].1.person_id.as_deref(), Some("anna"));
        assert_eq!(reasons[0].1.camera_id.as_deref(), Some("camera-1"));
        // Anna's hold keeps her on Program through the pause.
        assert_eq!(changes[1], (6000, id("scene-marek")));
        assert_eq!(reasons[1].1.person_id.as_deref(), Some("marek"));
        // Marek's hold ends at 12900: silence, wide.
        for now in (12_100..=13_000).step_by(100) {
            feed(&mut d, now, QUIET, QUIET);
            if let Some(target) = tick(&mut d, now) {
                changes.push((now, target));
                reasons.push((now, d.summary().2.expect("decision").reason));
            }
        }
        assert_eq!(changes[2], (13_000, id("scene-wide")));
        assert_eq!(reasons[2].1.code, director_reason::SILENCE_WIDE);
        assert_eq!(changes.len(), 3);
        // The operator takes over.
        assert!(d.set_mode(DirectorMode::Manual, 14_000));
        d.observe_program(Some(id("scene-anna")), 14_000);
        let decision = d.summary().2.expect("decision");
        assert_eq!(
            (decision.scene_id, decision.reason.code.as_str()),
            (id("scene-anna"), director_reason::OPERATOR)
        );
        for now in (15_000..=17_000).step_by(100) {
            feed(&mut d, now, QUIET, LOUD);
            assert_eq!(d.evaluate(now), None);
        }
        let marek = d
            .payload(17_000, &at)
            .scores
            .into_iter()
            .find(|s| s.scene_id == id("scene-marek"))
            .expect("score");
        assert!(marek.score > 0.9);
    }

    #[test]
    fn alternating_speakers_switch_at_most_once_per_min_shot() {
        for turn_ms in [1000, 2000] {
            let mut d = director(DirectorMode::Auto, "scene-wide");
            let mut change_times = Vec::new();
            for now in (0..20_000).step_by(100) {
                let anna_turn = (now / turn_ms) % 2 == 0;
                let (anna, marek) = if anna_turn { (LOUD, QUIET) } else { (QUIET, LOUD) };
                feed(&mut d, now, anna, marek);
                if tick(&mut d, now).is_some() {
                    change_times.push(now);
                }
            }
            assert!(!change_times.is_empty(), "turn {turn_ms}");
            for pair in change_times.windows(2) {
                assert!(pair[1] - pair[0] >= 3000, "turn {turn_ms}: {change_times:?}");
            }
        }
    }

    #[test]
    fn both_speaking_prefers_the_wide_scene() {
        let mut d = director(DirectorMode::Auto, "scene-anna");
        d.observe_program(Some(id("scene-anna")), 0);
        feed(&mut d, 5000, -22.0, -25.0);
        assert_eq!(d.evaluate(5000), Some(id("scene-wide")));
    }

    #[test]
    fn a_project_edit_keeps_the_timing_and_the_speaker() {
        let mut d = director(DirectorMode::Auto, "scene-wide");
        d.observe_program(Some(id("scene-marek")), 1000);
        feed(&mut d, 1100, LOUD, QUIET);
        d.set_stage(stage_two_people(), false);
        // The edit changed nothing the director keeps: no early switch, the speaker stays.
        assert_eq!(d.evaluate(1200), None);
        assert!(d.board.speakers(1200).contains("anna"));
        d.set_stage(stage_two_people(), true);
        assert!(d.board.speakers(1200).is_empty());
    }

    #[test]
    fn with_every_rule_off_the_director_stays_put() {
        let mut d = director(DirectorMode::Auto, "break");
        let mut stage = stage_two_people();
        stage.weights.clear();
        d.set_stage(stage, false);
        assert_eq!(d.evaluate(0), None);
    }

    #[test]
    fn a_program_that_is_not_evaluated_is_left_at_once() {
        let mut d = director(DirectorMode::Auto, "break");
        feed(&mut d, 0, QUIET, QUIET);
        assert_eq!(d.evaluate(0), Some(id("scene-wide")));
    }

    /// Small grey frames of the three cameras of `stage_two_people`; `camera-1` is black while
    /// `dark(now)`.
    fn feed_frames(d: &mut Director, now: u64, dark: bool) {
        let checker = |x: u32, y: u32| if (x / 8 + y / 8).is_multiple_of(2) { 40 } else { 200 };
        for camera in ["camera-1", "camera-2", "camera-3"] {
            let black = dark && camera == "camera-1";
            let luma = (0..36_u32)
                .flat_map(|y| (0..64_u32).map(move |x| (x, y)))
                .map(|(x, y)| if black { 0 } else { checker(x, y) })
                .collect();
            d.on_frame(
                &CameraFrame {
                    camera_id: camera.to_owned(),
                    width: 64,
                    height: 36,
                    luma,
                },
                now,
            );
        }
    }

    /// Anna speaks the whole time; `camera-1` is covered from 10 s to 20 s.
    fn run_cover(d: &mut Director) -> Vec<(u64, SceneId, DecisionReason)> {
        let mut changes = Vec::new();
        for now in (0..=24_000).step_by(50) {
            feed(d, now, LOUD, QUIET);
            if now % 250 == 0 {
                feed_frames(d, now, (10_000..20_000).contains(&now));
            }
            if let Some(target) = tick(d, now) {
                changes.push((now, target, d.summary().2.expect("decision").reason));
            }
        }
        changes
    }

    #[test]
    fn a_covered_lens_takes_program_away_and_gives_it_back() {
        let mut d = director(DirectorMode::Auto, "scene-anna");
        let changes = run_cover(&mut d);
        let [(away_at, away, why_away), (back_at, back, why_back)] = &changes[..] else {
            panic!("two switches: {changes:?}")
        };
        assert!((11_000..=12_000).contains(away_at), "{away_at}");
        assert_eq!(*away, id("scene-wide"));
        assert_eq!(why_away.code, director_reason::CAMERA_OCCLUDED);
        assert_eq!(why_away.camera_id.as_deref(), Some("camera-1"));
        assert_eq!(why_away.person_id, None);
        assert!((22_000..=23_000).contains(back_at), "{back_at}");
        assert_eq!(*back, id("scene-anna"));
        assert_eq!(why_back.code, director_reason::SPEAKER);
        assert_eq!(why_back.person_id.as_deref(), Some("anna"));
        assert_eq!(why_back.camera_id.as_deref(), Some("camera-1"));
    }

    #[test]
    fn one_dark_frame_does_not_switch() {
        let mut d = director(DirectorMode::Auto, "scene-anna");
        for now in (0..=8000).step_by(50) {
            feed(&mut d, now, LOUD, QUIET);
            if now % 250 == 0 {
                feed_frames(&mut d, now, now == 4000);
            }
            assert_eq!(tick(&mut d, now), None, "{now}");
        }
    }

    #[test]
    fn a_light_penalty_does_not_switch() {
        let mut d = director(DirectorMode::Auto, "scene-anna");
        let mut stage = stage_two_people();
        stage.weights.insert("occlusion".to_owned(), 1.0);
        d.set_stage(stage, false);
        assert!(run_cover(&mut d).is_empty());
        assert_eq!(d.program, Some(id("scene-anna")));
    }

    #[test]
    fn manual_mode_scores_the_penalty_but_never_switches() {
        let mut d = director(DirectorMode::Manual, "scene-anna");
        for now in (0..=12_000).step_by(50) {
            feed(&mut d, now, LOUD, QUIET);
            if now % 250 == 0 {
                feed_frames(&mut d, now, now >= 5000);
            }
            assert_eq!(tick(&mut d, now), None);
        }
        let anna = d
            .payload(12_000, &at)
            .scores
            .into_iter()
            .find(|s| s.scene_id == id("scene-anna"))
            .expect("score");
        assert!(anna.score.abs() < 1e-9);
        assert!(
            anna.contributions
                .iter()
                .any(|c| c.rule == "occlusion" && c.value < 0.0)
        );
    }

    fn face_reading(d: &mut Director, now: u64, camera: &str, faces: u32) {
        d.on_faces(
            &FaceReading {
                camera_id: camera.to_owned(),
                faces,
                best_score: if faces > 0 { 0.9 } else { 0.0 },
            },
            now,
        );
    }

    /// Anna speaks; `camera-1` sees no face from 10 s to 20 s. `cover` also covers its lens.
    fn run_faces(d: &mut Director, cover: bool) -> Vec<(u64, SceneId, DecisionReason)> {
        run_faces_from(d, cover, 10_000)
    }

    /// As `run_faces`, with the face missing from `lost_ms` to 20 s.
    fn run_faces_from(d: &mut Director, cover: bool, lost_ms: u64) -> Vec<(u64, SceneId, DecisionReason)> {
        let mut changes = Vec::new();
        for now in (0..=24_000).step_by(50) {
            feed(d, now, LOUD, QUIET);
            if now % 250 == 0 {
                feed_frames(d, now, cover && (10_000..20_000).contains(&now));
            }
            if now % 500 == 0 {
                face_reading(d, now, "camera-1", u32::from(!(lost_ms..20_000).contains(&now)));
            }
            if let Some(target) = tick(d, now) {
                changes.push((now, target, d.summary().2.expect("decision").reason));
            }
        }
        changes
    }

    #[test]
    fn a_lost_face_takes_program_away_and_gives_it_back() {
        let mut d = director(DirectorMode::Auto, "scene-anna");
        let changes = run_faces(&mut d, false);
        let [(away_at, away, why_away), (back_at, back, why_back)] = &changes[..] else {
            panic!("two switches: {changes:?}")
        };
        assert!((12_000..=13_000).contains(away_at), "{away_at}");
        assert_eq!(*away, id("scene-wide"));
        assert_eq!(why_away.code, director_reason::FACE_MISSING);
        assert_eq!(why_away.camera_id.as_deref(), Some("camera-1"));
        assert_eq!(why_away.person_id, None);
        assert!((20_500..=23_000).contains(back_at), "{back_at}");
        assert_eq!(*back, id("scene-anna"));
        assert_eq!(why_back.code, director_reason::SPEAKER);
        assert_eq!(why_back.person_id.as_deref(), Some("anna"));
    }

    #[test]
    fn a_covered_lens_wins_over_a_lost_face() {
        // A light face weight does not switch alone, so the face is already missing (from 10 s, lost at 8 s)
        // when the covered lens (from 10 s, on after 1 s) makes the director leave: both reasons
        // are there and the covered lens comes first.
        let mut d = director(DirectorMode::Auto, "scene-anna");
        let mut stage = stage_two_people();
        stage.weights.insert("face".to_owned(), 2.0);
        d.set_stage(stage, false);
        let changes = run_faces_from(&mut d, true, 8_000);
        let (away_at, away, why_away) = changes.first().expect("a switch");
        assert!((11_000..=12_000).contains(away_at), "{away_at}");
        assert_eq!(*away, id("scene-wide"));
        assert_eq!(why_away.code, director_reason::CAMERA_OCCLUDED);
        assert_eq!(why_away.camera_id.as_deref(), Some("camera-1"));
    }

    #[test]
    fn without_face_readings_nothing_changes() {
        let mut d = director(DirectorMode::Auto, "scene-anna");
        let changes = run_cover(&mut d);
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].2.code, director_reason::CAMERA_OCCLUDED);
        let mut d = director(DirectorMode::Auto, "scene-anna");
        for now in (0..=12_000).step_by(50) {
            feed(&mut d, now, LOUD, QUIET);
            assert_eq!(tick(&mut d, now), None, "{now}");
        }
    }
}
