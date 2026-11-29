//! Session lifecycle of MoonBase Bridge.
//!
//! [`Session`] is the session and RTMP machine from `docs/contract.md` as plain data: a
//! command or an output report goes in, the new state and a list of [`Effect`]s come out. It
//! has no I/O, clock, or runtime, so every transition is tested without a socket or `ffmpeg`.

mod session;

pub use session::{Command, Effect, LoadedProject, OutputCommand, OutputEvent, ProgramChange, Session, StreamSettings};
