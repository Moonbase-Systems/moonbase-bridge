//! The automatic director of MoonBase Bridge.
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
mod rules;
mod runner;
mod signal;
mod speaker;
mod stage;
#[cfg(test)]
mod testing;

pub use analyzer::{Analyzer, AnalyzerInput};
pub use core::{Decision, Director};
pub use decide::{Timing, decide};
pub use rules::{
    PriorityRule, RULE_PRIORITY, RULE_SHOT, RULE_SPEAKER, Rule, Score, ShotRule, SpeakerRule, score_scenes,
};
pub use runner::{
    Delivery, Handle, LEVELS_QUEUE, Ports, PublishState, STATE_PERIOD_MS, SwitchScene, TICK, spawn, spawn_with,
};
pub use signal::{Observation, SignalBoard};
pub use speaker::{CROSSTALK_DB, SIGNAL_TTL_MS, SPEAKER, SpeakerAnalyzer};
pub use stage::{CandidateScene, Limits, Microphone, Shot, Stage, StageCamera};
