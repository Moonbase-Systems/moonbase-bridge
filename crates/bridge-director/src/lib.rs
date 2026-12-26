//! The automatic director of Moonbase Bridge.
//!
//! Analyses read what the machine knows (today the microphone levels) and make signals. Rules
//! turn the live signals into a score for each scene the operator made available. The decision
//! picks the best scene, held back by `minShotMs` and `switchMargin`. The core has no thread and
//! no clock: time is a plain number of milliseconds. `runner` runs it on its own thread.
//!
//! A failure of the director turns automatic choice off. It never stops the program.

mod analyzer;
mod core;
mod decide;
mod face;
mod manifest;
mod occlusion;
mod rules;
mod runner;
mod signal;
mod speaker;
mod stage;
#[cfg(test)]
mod testing;
mod values;

pub use analyzer::{Analyzer, AnalyzerInput, CameraFrame, FaceReading};
pub use core::{Decision, Director};
pub use decide::{Timing, decide};
pub use face::{FACE, FACE_FPS, FACE_TTL_MS, FaceAnalyzer};
pub use manifest::{
    MANIFEST_FILE, MAX_MANIFEST_BYTES, ManifestError, PluginFolder, load_folder, parse_manifest, platform,
};
pub use occlusion::{
    FRAME_FPS, FRAME_WIDTH, FrameStats, OCCLUDED_TTL_MS, OCCLUSION, OcclusionAnalyzer, looks_covered, measure,
};
pub use rules::{
    FaceRule, OcclusionRule, PriorityRule, RULE_FACE, RULE_OCCLUSION, RULE_PRIORITY, RULE_SHOT, RULE_SPEAKER, Rule,
    Score, ShotRule, SpeakerRule, score_scenes,
};
pub use runner::{
    Delivery, Handle, LEVELS_QUEUE, Ports, PublishState, STATE_PERIOD_MS, SwitchScene, TICK, spawn, spawn_with,
};
pub use signal::{Observation, SignalBoard};
pub use speaker::{CROSSTALK_DB, SIGNAL_TTL_MS, SPEAKER, SpeakerAnalyzer};
pub use stage::{
    CandidateScene, Limits, MAX_WATCHED_CAMERAS, Microphone, SceneKeys, Shot, Stage, StageCamera, WatchedCamera,
};
pub use values::clean_values;
