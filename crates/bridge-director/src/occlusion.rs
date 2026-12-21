//! The occlusion analysis: a covered lens, read from small grey frames of the studio cameras.

use std::collections::HashMap;

use bridge_contract::{SignalSubject, SignalSubjectType, signal_kind};

use crate::analyzer::{Analyzer, AnalyzerInput, CameraFrame};
use crate::signal::Observation;
use crate::stage::Stage;

/// Analysis id, rule id and the key in `settings.director.analyses`.
pub const OCCLUSION: &str = "occlusion";
/// Width of the frames the analysis reads.
pub const FRAME_WIDTH: u32 = 64;
/// Frames per second per camera.
pub const FRAME_FPS: u32 = 4;
/// Below this mean luma (0..255) a frame is dark enough to be covered.
const DARK_MEAN: f64 = 20.0;
/// Below this mean neighbour difference, and below `FLAT_DEVIATION`, a frame is flat.
const FLAT_EDGES: f64 = 2.0;
/// See `FLAT_EDGES`.
const FLAT_DEVIATION: f64 = 16.0;
/// Covered frames for this long make the camera covered.
const ON_MS: u64 = 1000;
/// Clear frames for this long make it clear again.
const OFF_MS: u64 = 2000;
/// A longer gap between frames starts the count again.
const GAP_MS: u64 = 1000;
/// How long an `occluded` signal counts.
pub const OCCLUDED_TTL_MS: u64 = 1500;
/// The statistics of a camera reach the debug log at most this often.
const LOG_EVERY_MS: u64 = 2000;

/// What one grey frame looks like.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameStats {
    /// Mean luma, 0..255.
    pub mean: f64,
    /// Standard deviation of the luma (of the whole picture).
    pub deviation: f64,
    /// Mean absolute difference of neighbouring pixels, horizontal and vertical together.
    pub edges: f64,
}

/// `None` below 2x2 or when `luma` is short.
#[expect(clippy::cast_precision_loss, reason = "pixel counts of a 64 px picture")]
pub fn measure(width: u32, height: u32, luma: &[u8]) -> Option<FrameStats> {
    let (w, h) = (usize::try_from(width).ok()?, usize::try_from(height).ok()?);
    if w < 2 || h < 2 || luma.len() < w.checked_mul(h)? {
        return None;
    }
    let pixels = &luma[..w * h];
    let count = (w * h) as f64;
    let mean = pixels.iter().map(|&value| f64::from(value)).sum::<f64>() / count;
    let variance = pixels
        .iter()
        .map(|&value| (f64::from(value) - mean).powi(2))
        .sum::<f64>()
        / count;
    let mut difference = 0_u64;
    for (y, row) in pixels.chunks_exact(w).enumerate() {
        difference += row
            .windows(2)
            .map(|pair| u64::from(pair[0].abs_diff(pair[1])))
            .sum::<u64>();
        if let Some(below) = pixels.get((y + 1) * w..(y + 2) * w) {
            difference += row
                .iter()
                .zip(below)
                .map(|(&a, &b)| u64::from(a.abs_diff(b)))
                .sum::<u64>();
        }
    }
    let pairs = ((w - 1) * h + w * (h - 1)) as f64;
    Some(FrameStats {
        mean,
        deviation: variance.sqrt(),
        edges: difference as f64 / pairs,
    })
}

/// The test of one frame: very dark, or flat and without edges.
pub fn looks_covered(stats: &FrameStats) -> bool {
    stats.mean < DARK_MEAN || (stats.edges < FLAT_EDGES && stats.deviation < FLAT_DEVIATION)
}

/// Hysteresis of one camera.
#[derive(Debug, Default, Clone)]
struct Tracker {
    occluded: bool,
    streak_since: Option<u64>,
    last_frame_ms: Option<u64>,
    last_log_ms: Option<u64>,
}

impl Tracker {
    /// The state after a frame at `now_ms`.
    fn update(&mut self, covered: bool, now_ms: u64) -> bool {
        if self
            .last_frame_ms
            .is_some_and(|last| now_ms.saturating_sub(last) > GAP_MS)
        {
            self.streak_since = None;
        }
        self.last_frame_ms = Some(now_ms);
        if covered == self.occluded {
            self.streak_since = None;
        } else {
            let since = *self.streak_since.get_or_insert(now_ms);
            if now_ms.saturating_sub(since) >= if covered { ON_MS } else { OFF_MS } {
                self.occluded = covered;
                self.streak_since = None;
            }
        }
        self.occluded
    }
}

/// Marks a studio camera as covered while its frames stay dark or flat.
#[derive(Debug, Default)]
pub struct OcclusionAnalyzer {
    trackers: HashMap<String, Tracker>,
}

impl Analyzer for OcclusionAnalyzer {
    fn id(&self) -> &'static str {
        OCCLUSION
    }

    fn inputs(&self) -> &'static [AnalyzerInput] {
        &[AnalyzerInput::Frames {
            width: FRAME_WIDTH,
            fps: FRAME_FPS,
        }]
    }

    fn on_frame(&mut self, frame: &CameraFrame, stage: &Stage, now_ms: u64, out: &mut Vec<Observation>) {
        if !stage.rule_enabled(OCCLUSION) {
            self.trackers.clear();
            return;
        }
        if !stage.watches_camera(&frame.camera_id) {
            return;
        }
        let Some(stats) = measure(frame.width, frame.height, &frame.luma) else {
            return;
        };
        let covered = looks_covered(&stats);
        let tracker = self.trackers.entry(frame.camera_id.clone()).or_default();
        let occluded = tracker.update(covered, now_ms);
        if tracker
            .last_log_ms
            .is_none_or(|last| now_ms.saturating_sub(last) >= LOG_EVERY_MS)
        {
            tracker.last_log_ms = Some(now_ms);
            tracing::debug!(
                camera = %frame.camera_id,
                mean = stats.mean,
                deviation = stats.deviation,
                edges = stats.edges,
                covered,
                occluded,
                "occlusion frame"
            );
        }
        out.push(Observation {
            kind: signal_kind::OCCLUDED,
            subject: SignalSubject {
                subject_type: SignalSubjectType::Camera,
                id: frame.camera_id.clone(),
            },
            value: if occluded { 1.0 } else { 0.0 },
            confidence: 1.0,
            at_ms: now_ms,
            ttl_ms: OCCLUDED_TTL_MS,
            source: OCCLUSION,
        });
    }

    fn reset(&mut self) {
        self.trackers.clear();
    }

    fn stage_changed(&mut self, stage: &Stage) {
        let watched = stage.watched_cameras();
        self.trackers
            .retain(|id, _| watched.iter().any(|camera| &camera.camera_id == id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::stage_two_people;

    const W: u32 = 64;
    const H: u32 = 36;

    fn image(f: impl Fn(u32, u32) -> u8) -> Vec<u8> {
        (0..H)
            .flat_map(|y| (0..W).map(move |x| (x, y)))
            .map(|(x, y)| f(x, y))
            .collect()
    }

    fn stats(f: impl Fn(u32, u32) -> u8) -> FrameStats {
        measure(W, H, &image(f)).expect("measured")
    }

    fn checkerboard(low: u8, high: u8) -> impl Fn(u32, u32) -> u8 {
        move |x, y| if (x / 8 + y / 8) % 2 == 0 { low } else { high }
    }

    #[test]
    fn black_is_covered() {
        let stats = stats(|_, _| 0);
        assert!(stats.mean.abs() < 1e-9);
        assert!(looks_covered(&stats));
    }

    #[test]
    fn flat_grey_is_covered() {
        let stats = stats(|_, _| 128);
        assert!(stats.edges.abs() < 1e-9 && stats.deviation.abs() < 1e-9);
        assert!(looks_covered(&stats));
    }

    #[test]
    fn grey_with_sensor_noise_is_covered() {
        let stats = stats(|x, y| u8::try_from(128 + (x * 7 + y * 13) % 3 - 1).expect("luma"));
        assert!(stats.edges < 2.0, "{stats:?}");
        assert!(looks_covered(&stats));
    }

    #[test]
    fn a_smooth_bright_ramp_is_not_covered() {
        let stats = stats(|x, _| u8::try_from(60 + 140 * x / 63).expect("luma"));
        assert!(stats.edges < 2.0 && stats.deviation > 16.0, "{stats:?}");
        assert!(!looks_covered(&stats));
    }

    #[test]
    fn a_checkerboard_is_not_covered() {
        let stats = stats(checkerboard(40, 200));
        assert!(stats.edges > 10.0, "{stats:?}");
        assert!(!looks_covered(&stats));
    }

    #[test]
    fn a_studio_like_picture_is_not_covered() {
        // The edges of this picture are close to the limit; the spread of the luma carries it.
        let picture = |x: u32, y: u32| {
            let (dx, dy) = (f64::from(x) - 32.0, f64::from(y) - 14.0);
            if (dx / 10.0).powi(2) + (dy / 8.0).powi(2) <= 1.0 {
                200
            } else if (20..44).contains(&x) && (24..36).contains(&y) {
                50
            } else {
                100
            }
        };
        assert!(!looks_covered(&stats(picture)));
    }

    #[test]
    fn a_dim_textured_room_is_not_covered() {
        let stats = stats(checkerboard(10, 40));
        assert!((stats.mean - 25.0).abs() < 1e-9);
        assert!(!looks_covered(&stats));
    }

    #[test]
    fn a_very_dark_textured_room_counts_as_covered() {
        // On purpose: too dark to show.
        let stats = stats(checkerboard(0, 30));
        assert!((stats.mean - 15.0).abs() < 1e-9);
        assert!(looks_covered(&stats));
    }

    #[test]
    fn measure_refuses_tiny_or_short_input() {
        assert_eq!(measure(1, 1, &[0]), None);
        assert_eq!(measure(4, 4, &[0; 15]), None);
        assert!(measure(2, 2, &[0; 4]).is_some());
    }

    /// Frames every 250 ms from `from` to `to` (inclusive) with the given reading; returns the
    /// state after each.
    fn run(tracker: &mut Tracker, covered: bool, from: u64, to: u64) -> Vec<(u64, bool)> {
        (from..=to)
            .step_by(250)
            .map(|at| (at, tracker.update(covered, at)))
            .collect()
    }

    fn state_at(states: &[(u64, bool)], at: u64) -> bool {
        states.iter().find(|&&(time, _)| time == at).expect("frame").1
    }

    #[test]
    fn one_dark_frame_is_no_alarm() {
        let mut tracker = Tracker::default();
        assert!(run(&mut tracker, false, 0, 1000).iter().all(|&(_, state)| !state));
        assert!(!tracker.update(true, 1250));
        assert!(!tracker.update(false, 1500));
        assert!(!tracker.update(false, 3000));
    }

    #[test]
    fn a_second_of_covered_frames_raises_it() {
        let mut tracker = Tracker::default();
        let states = run(&mut tracker, true, 0, 1000);
        assert!(!state_at(&states, 750));
        assert!(state_at(&states, 1000));
    }

    #[test]
    fn a_clear_frame_restarts_the_count() {
        let mut tracker = Tracker::default();
        run(&mut tracker, true, 0, 500);
        assert!(!tracker.update(false, 750));
        let states = run(&mut tracker, true, 1000, 2000);
        assert!(!state_at(&states, 1750));
        assert!(state_at(&states, 2000));
    }

    #[test]
    fn it_clears_after_two_seconds() {
        let mut tracker = Tracker {
            occluded: true,
            ..Tracker::default()
        };
        let states = run(&mut tracker, false, 0, 2000);
        assert!(state_at(&states, 1750));
        assert!(!state_at(&states, 2000));
    }

    #[test]
    fn a_gap_restarts_the_count() {
        let mut tracker = Tracker::default();
        assert!(!tracker.update(true, 0));
        let states = run(&mut tracker, true, 1500, 2500);
        assert!(!state_at(&states, 2250));
        assert!(state_at(&states, 2500));
    }

    fn frame(camera: &str, value: u8) -> CameraFrame {
        CameraFrame {
            camera_id: camera.to_owned(),
            width: W,
            height: H,
            luma: vec![value; (W * H) as usize],
        }
    }

    #[test]
    fn the_analyzer_sends_occluded_for_a_watched_camera() {
        let stage = stage_two_people();
        let mut analyzer = OcclusionAnalyzer::default();
        let mut out = Vec::new();
        for at in (0..=1000).step_by(250) {
            out.clear();
            analyzer.on_frame(&frame("camera-1", 0), &stage, at, &mut out);
        }
        let [observation] = &out[..] else {
            panic!("one observation per frame")
        };
        assert_eq!(observation.kind, "occluded");
        assert_eq!(observation.subject.subject_type, SignalSubjectType::Camera);
        assert_eq!(observation.subject.id, "camera-1");
        assert!((observation.value - 1.0).abs() < 1e-9);
        assert_eq!((observation.ttl_ms, observation.source), (1500, "occlusion"));
    }

    #[test]
    fn an_unwatched_camera_or_a_disabled_rule_sends_nothing() {
        let mut stage = stage_two_people();
        let mut analyzer = OcclusionAnalyzer::default();
        let mut out = Vec::new();
        analyzer.on_frame(&frame("camera-9", 0), &stage, 0, &mut out);
        assert!(out.is_empty());
        stage.weights.remove(OCCLUSION);
        analyzer.on_frame(&frame("camera-1", 0), &stage, 0, &mut out);
        assert!(out.is_empty());
    }
}
