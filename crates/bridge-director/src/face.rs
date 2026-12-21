//! The face analysis: whether a studio camera sees a face, from the readings of the downloaded
//! package (stage 11, part H). The package makes the readings; this file turns them into a signal.

use std::collections::HashMap;

use bridge_contract::{SignalSubject, SignalSubjectType, signal_kind};

use crate::analyzer::{Analyzer, AnalyzerInput, FaceReading};
use crate::signal::Observation;
use crate::stage::Stage;

/// Analysis id, rule id and the key in `settings.director.analyses`.
pub const FACE: &str = "face";
/// Readings per second per camera.
pub const FACE_FPS: u32 = 2;
/// Readings without a face for this long make the face missing.
const NONE_MS: u64 = 2000;
/// Readings with a face for this long bring it back.
const SEEN_MS: u64 = 500;
/// A longer gap between readings starts the count again.
const GAP_MS: u64 = 1500;
/// How long a `face_visible` signal counts.
pub const FACE_TTL_MS: u64 = 1500;
/// The readings of a camera reach the debug log at most this often.
const LOG_EVERY_MS: u64 = 2000;

/// Hysteresis of one camera. A camera starts with a face: no reading is no alarm.
#[derive(Debug, Clone)]
struct Tracker {
    visible: bool,
    streak_since: Option<u64>,
    last_ms: Option<u64>,
    last_log_ms: Option<u64>,
}

impl Default for Tracker {
    fn default() -> Self {
        Self {
            visible: true,
            streak_since: None,
            last_ms: None,
            last_log_ms: None,
        }
    }
}

impl Tracker {
    /// Whether a face counts as visible after a reading at `now_ms`.
    fn update(&mut self, seen: bool, now_ms: u64) -> bool {
        if self.last_ms.is_some_and(|last| now_ms.saturating_sub(last) > GAP_MS) {
            self.streak_since = None;
        }
        self.last_ms = Some(now_ms);
        if seen == self.visible {
            self.streak_since = None;
        } else {
            let since = *self.streak_since.get_or_insert(now_ms);
            if now_ms.saturating_sub(since) >= if seen { SEEN_MS } else { NONE_MS } {
                self.visible = seen;
                self.streak_since = None;
            }
        }
        self.visible
    }
}

/// Marks a close or medium studio camera as faceless while the model finds no face in it.
#[derive(Debug, Default)]
pub struct FaceAnalyzer {
    trackers: HashMap<String, Tracker>,
}

impl Analyzer for FaceAnalyzer {
    fn id(&self) -> &'static str {
        FACE
    }

    fn inputs(&self) -> &'static [AnalyzerInput] {
        &[AnalyzerInput::Faces]
    }

    fn on_faces(&mut self, reading: &FaceReading, stage: &Stage, now_ms: u64, out: &mut Vec<Observation>) {
        if !stage.rule_enabled(FACE) {
            self.trackers.clear();
            return;
        }
        if !stage
            .face_cameras()
            .iter()
            .any(|camera| camera.camera_id == reading.camera_id)
        {
            return;
        }
        let tracker = self.trackers.entry(reading.camera_id.clone()).or_default();
        let visible = tracker.update(reading.faces > 0, now_ms);
        if tracker
            .last_log_ms
            .is_none_or(|last| now_ms.saturating_sub(last) >= LOG_EVERY_MS)
        {
            tracker.last_log_ms = Some(now_ms);
            tracing::debug!(
                camera = %reading.camera_id,
                faces = reading.faces,
                best_score = reading.best_score,
                visible,
                "face reading"
            );
        }
        out.push(Observation {
            kind: signal_kind::FACE_VISIBLE,
            subject: SignalSubject {
                subject_type: SignalSubjectType::Camera,
                id: reading.camera_id.clone(),
            },
            value: if visible { 1.0 } else { 0.0 },
            confidence: {
                let best = f64::from(reading.best_score.clamp(0.0, 1.0));
                let best = if best.is_finite() { best } else { 0.0 };
                if visible { best } else { 1.0 - best }
            },
            at_ms: now_ms,
            ttl_ms: FACE_TTL_MS,
            source: FACE,
        });
    }

    fn reset(&mut self) {
        self.trackers.clear();
    }

    fn stage_changed(&mut self, stage: &Stage) {
        let cameras = stage.face_cameras();
        self.trackers
            .retain(|id, _| cameras.iter().any(|camera| &camera.camera_id == id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::stage_two_people;

    /// Readings every 500 ms from `from` to `to` (inclusive) with or without a face.
    fn readings(tracker: &mut Tracker, from: u64, to: u64, seen: bool) -> Vec<(u64, bool)> {
        (from..=to)
            .step_by(500)
            .map(|now| (now, tracker.update(seen, now)))
            .collect()
    }

    #[test]
    fn starts_visible() {
        assert!(Tracker::default().visible);
        assert!(Tracker::default().update(true, 0));
    }

    #[test]
    fn one_empty_reading_is_no_alarm() {
        let mut tracker = Tracker::default();
        assert!(tracker.update(false, 0));
        assert!(tracker.update(true, 500));
        assert!(tracker.update(true, 1000));
    }

    #[test]
    fn two_seconds_without_a_face_makes_it_missing() {
        let mut tracker = Tracker::default();
        let steps = readings(&mut tracker, 0, 2000, false);
        assert!(steps[..4].iter().all(|&(_, visible)| visible), "{steps:?}");
        assert_eq!(steps[3], (1500, true));
        assert_eq!(steps[4], (2000, false));
    }

    #[test]
    fn one_reading_with_a_face_is_not_enough_to_come_back() {
        let mut tracker = Tracker::default();
        readings(&mut tracker, 0, 2000, false);
        assert!(!tracker.visible);
        assert!(!tracker.update(true, 2500));
        assert!(tracker.update(true, 3000));
        // A face for 0.5 s, from the first reading with one.
        let mut tracker = Tracker {
            visible: false,
            ..Tracker::default()
        };
        assert!(!tracker.update(true, 0));
        assert!(tracker.update(true, 500));
    }

    #[test]
    fn a_gap_restarts_the_count() {
        let mut tracker = Tracker::default();
        assert!(tracker.update(false, 0));
        // No reading for 2 s: the empty one at 0 does not count.
        for now in (2000..=3500).step_by(500) {
            assert!(tracker.update(false, now), "{now}");
        }
        assert!(!tracker.update(false, 4000));
    }

    fn reading(camera: &str, faces: u32) -> FaceReading {
        FaceReading {
            camera_id: camera.to_owned(),
            faces,
            best_score: if faces > 0 { 0.9 } else { 0.0 },
        }
    }

    #[test]
    fn the_analyzer_sends_face_visible_for_a_close_camera() {
        let stage = stage_two_people();
        let mut analyzer = FaceAnalyzer::default();
        let mut out = Vec::new();
        analyzer.on_faces(&reading("camera-1", 1), &stage, 100, &mut out);
        let [observation] = &out[..] else {
            panic!("one observation: {out:?}")
        };
        assert_eq!(observation.kind, signal_kind::FACE_VISIBLE);
        assert_eq!(observation.subject.subject_type, SignalSubjectType::Camera);
        assert_eq!(observation.subject.id, "camera-1");
        assert!((observation.value - 1.0).abs() < 1e-9);
        assert!((observation.confidence - 0.9).abs() < 1e-6);
        assert_eq!(observation.ttl_ms, 1500);
        assert_eq!(observation.source, "face");
        // Empty readings until it turns 0, with confidence `1 - best`.
        let mut last = None;
        for now in (600..=2600).step_by(500) {
            out.clear();
            analyzer.on_faces(&reading("camera-1", 0), &stage, now, &mut out);
            last = out.pop();
        }
        let last = last.expect("observation");
        assert!(last.value < 0.5);
        assert!((last.confidence - 1.0).abs() < 1e-9);
    }

    #[test]
    fn a_wide_camera_or_a_disabled_rule_sends_nothing() {
        let mut stage = stage_two_people();
        let mut analyzer = FaceAnalyzer::default();
        let mut out = Vec::new();
        analyzer.on_faces(&reading("camera-1", 1), &stage, 0, &mut out);
        out.clear();
        analyzer.on_faces(&reading("camera-3", 0), &stage, 0, &mut out);
        analyzer.on_faces(&reading("unknown", 0), &stage, 0, &mut out);
        assert!(out.is_empty());
        stage.weights.remove(FACE);
        analyzer.on_faces(&reading("camera-1", 1), &stage, 0, &mut out);
        assert!(out.is_empty());
        assert!(analyzer.trackers.is_empty());
    }

    #[test]
    fn it_keeps_only_the_trackers_of_face_cameras() {
        let stage = stage_two_people();
        let mut analyzer = FaceAnalyzer::default();
        let mut out = Vec::new();
        analyzer.on_faces(&reading("camera-1", 1), &stage, 0, &mut out);
        analyzer.on_faces(&reading("camera-2", 1), &stage, 0, &mut out);
        assert_eq!(analyzer.trackers.len(), 2);
        let mut smaller = stage.clone();
        smaller.scenes.remove(1);
        analyzer.stage_changed(&smaller);
        assert_eq!(analyzer.trackers.len(), 1);
        analyzer.reset();
        assert!(analyzer.trackers.is_empty());
    }
}
