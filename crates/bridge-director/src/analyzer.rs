//! The analysis interface.

use bridge_contract::AudioLevels;

use crate::signal::Observation;
use crate::stage::Stage;

/// What an analysis reads. Only `Levels` is delivered in part E.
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
    /// Raw samples, for a later transcription. Declared only.
    Samples,
}

/// One analysis. It makes signals from what it reads.
pub trait Analyzer: Send {
    /// Analysis id: `Signal.source` and the key in `settings.director.analyses`.
    fn id(&self) -> &'static str;
    /// What it reads.
    fn inputs(&self) -> &'static [AnalyzerInput];
    /// Called for every `audio.levels` reading when `inputs` has `Levels`.
    fn on_levels(&mut self, levels: &AudioLevels, stage: &Stage, now_ms: u64, out: &mut Vec<Observation>);
    /// A different project: forget everything.
    fn reset(&mut self) {}
    /// The same project changed. Drop state of people that are gone.
    fn stage_changed(&mut self, _stage: &Stage) {}
}
