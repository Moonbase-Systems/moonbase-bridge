//! Session lifecycle of Moonbase Bridge.
//!
//! [`Session`] is the session and RTMP machine from `docs/contract.md` as plain data: a
//! command or an output report goes in, the new state and a list of [`Effect`]s come out. It
//! has no I/O, clock, or runtime, so every transition is tested without a socket or `ffmpeg`.
//!
//! [`SessionApp`] runs it for `bridge-server`: it executes the effects, publishes events, and
//! feeds reports from the [`Output`] back into the session.

mod driver;
mod films;
mod live_mix;
mod overlay;
mod recording;
mod session;

pub use driver::{
    Clock, NoOutput, Output, ProgramView, RecorderReporter, Reporter, SessionApp, SimulatedOutput, WindowLister,
};

pub use films::Films;
pub use live_mix::{LiveMix, LiveStrip};
pub use overlay::{OverlayVoices, VoiceRequest};
pub use recording::{Recorder, RecorderCommand, RecorderEvent, RecordingSettings};
pub use session::{Command, Effect, LoadedProject, OutputCommand, OutputEvent, ProgramChange, Session, StreamSettings};
