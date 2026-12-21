//! The analysis interface.

use bridge_contract::AudioLevels;

use crate::signal::Observation;
use crate::stage::Stage;

/// What an analysis reads. `Levels`, `Frames` and `Faces` are delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnalyzerInput {
    /// `audio.levels`, about 15 times a second.
    Levels,
    /// Small frames of the cameras of the director's scenes (part G).
    Frames {
        /// Width in pixels.
        width: u32,
        /// Frames per second.
        fps: u32,
    },
    /// Face readings of the downloaded package (part H). Delivered only while it runs.
    Faces,
    /// Raw samples, for a later transcription. Declared only.
    Samples,
}

/// A small grey picture of one studio camera.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraFrame {
    /// Studio camera id.
    pub camera_id: String,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Luma 0..255, full range, rows tight: `width * height` bytes.
    pub luma: Vec<u8>,
}

/// What the face model saw in one picture of a studio camera.
#[derive(Debug, Clone, PartialEq)]
pub struct FaceReading {
    /// Studio camera id.
    pub camera_id: String,
    /// Faces found.
    pub faces: u32,
    /// Score of the best face, 0 when there is none.
    pub best_score: f32,
}

/// One analysis. It makes signals from what it reads.
pub trait Analyzer: Send {
    /// Analysis id: `Signal.source` and the key in `settings.director.analyses`.
    fn id(&self) -> &'static str;
    /// What it reads.
    fn inputs(&self) -> &'static [AnalyzerInput];
    /// Called for every `audio.levels` reading when `inputs` has `Levels`.
    fn on_levels(&mut self, _levels: &AudioLevels, _stage: &Stage, _now_ms: u64, _out: &mut Vec<Observation>) {}
    /// Called for every small camera frame when `inputs` has `Frames`.
    fn on_frame(&mut self, _frame: &CameraFrame, _stage: &Stage, _now_ms: u64, _out: &mut Vec<Observation>) {}
    /// Called for every face reading when `inputs` has `Faces`.
    fn on_faces(&mut self, _reading: &FaceReading, _stage: &Stage, _now_ms: u64, _out: &mut Vec<Observation>) {}
    /// A different project: forget everything.
    fn reset(&mut self) {}
    /// The same project changed. Drop state of people that are gone.
    fn stage_changed(&mut self, _stage: &Stage) {}
}
