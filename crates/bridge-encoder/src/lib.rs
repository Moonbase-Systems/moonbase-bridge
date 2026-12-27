//! Publishes the Moonbase Bridge program over RTMP with `ffmpeg` as a child process (ADR-003).
//!
//! The pure parts (command line, `-progress` parser, failure classification, encoder choice)
//! are tested without a process. [`FfmpegOutput`] runs them behind the session's `Output` port.
//! Stage 6 publishes a test pattern. Stage 7 replaces it with raw frames on stdin. Stage 9 sends the
//! program mix as f32le PCM over one loopback TCP connection.
//!
//! [`encoder_fps`] measures an encoder with the stream's own arguments and generated frames, for the
//! benchmark of the configuration wizard.
//!
//! The same child process decodes video files for Program Output: [`VideoSessions`] adds them to
//! the source manager's sessions, and [`AudioFileSessions`] decodes audio files for the mixer.

mod args;
mod avsync;
mod bench;
mod child_guard;
mod classify;
mod decode;
mod disk;
mod encoders;
mod input_queue;
mod locate;
mod output;
mod probe;
mod process;
mod progress;
mod recorder;
mod recording_file;
mod simulated_camera;
mod target;
mod vaapi;

pub use args::{EncoderJob, Input, build_args, redacted_args};
pub use bench::{BenchError, BenchFrames, BenchTiming, encoder_fps};
pub use bridge_project::Rate;
pub use classify::{FailureReason, classify};
pub use decode::{
    AudioClips, AudioFileSessions, AviError, AviReader, Chunk, OutputStream, PlayClock, ProbedInput, VideoSessions,
    align, decode_args, decode_args_for, parse_input, parse_output_sound, parse_output_stream,
};
pub use disk::{DiskLimits, FreeSpace, free_bytes};
pub use encoders::{EncoderSpec, LIBX264, Pick, candidates, candidates_for, info, pick, spec};
pub use locate::{EXE_NAME, locate};
pub use output::{
    CONNECT_TIMEOUT, FfmpegConfig, FfmpegOutput, PCM_ACCEPT_TIMEOUT, RENDER_UNAVAILABLE, STOP_GRACE, ShutdownSignal,
    ShutdownTrigger, shutdown_pair,
};
pub use probe::{probe_encoders, version};
pub use process::{AudioTelemetry, Telemetry};
pub use progress::{EncoderProgress, ProgressParser};
pub use recorder::{
    DISK_CHECK, FfmpegRecorder, NamedHook, RECORDER_STOP_GRACE, RecorderConfig, STALL_TIMEOUT, START_TIMEOUT,
};
pub use recording_file::file_name as recording_file_name;
pub use simulated_camera::SimulatedCameras;
pub use target::{Destination, MASK, NotUtf8Path, Target};
pub use vaapi::force_vaapi_device;
