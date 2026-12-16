//! Video files as live sources: `ffmpeg` decodes to raw frames on a pipe (ADR-003).
//!
//! The command line, the parsers of what `ffmpeg` prints, and the play clock are plain code with
//! tests. [`VideoSessions`] runs them. [`AudioFileSessions`] plays audio files the same way.

mod args;
mod audio;
mod avi;
mod pace;
mod period;
mod probe;
mod session;
mod sound;

pub use args::{decode_args, decode_args_for};
pub use audio::{AudioClips, AudioFileSessions};
pub use avi::{AviError, AviReader, Chunk};
pub use pace::{PlayClock, align};
pub use probe::{OutputStream, ProbedInput, parse_input, parse_output_sound, parse_output_stream};
pub use session::VideoSessions;
