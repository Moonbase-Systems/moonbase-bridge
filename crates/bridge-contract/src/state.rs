//! Session and RTMP states.
//!
//! The two machines are independent. A session error does not change RTMP, and an RTMP
//! error does not change the session. Allowed transitions are described in `docs/contract.md`
//! and implemented in `bridge-session`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::ErrorPayload;
use crate::ids::{SceneId, SourceId};

/// Lifecycle of the loaded project inside Bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// The socket is up and no project is loaded.
    Connected,
    /// `session.load` is in progress.
    Initializing,
    /// A project is loaded and the program is not running.
    Ready,
    /// The program is running. RTMP may still be paused.
    Running,
    /// `stream.stop` is in progress.
    Stopping,
    /// The session failed. RTMP is left as it was.
    Error,
}

/// Lifecycle of the RTMP publication.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RtmpState {
    /// Nothing is publishing.
    Idle,
    /// FFmpeg is opening the RTMP connection.
    Connecting,
    /// Frames are going out.
    Live,
    /// The publication was disconnected on purpose. The process and the project stay.
    Paused,
    /// The publication failed. The session stays up.
    Error,
}

/// Body of a `session.state` event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SessionStatePayload {
    /// State Bridge is in now.
    pub state: SessionState,
    /// Revision of the project Bridge has loaded. Absent when nothing is loaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    /// Scene on Program. Absent when nothing is loaded. Added in 1.1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_scene_id: Option<SceneId>,
    /// `project.id` of the loaded project. Absent when nothing is loaded. Added in 1.3.
    ///
    /// A tab with another project open does not overwrite a running program with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// `project.name` of the loaded project, for the operator. Added in 1.3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    /// Present when `state` is `error`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorPayload>,
}

/// Body of an `rtmp.state` event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RtmpStatePayload {
    /// State of the publication.
    pub state: RtmpState,
    /// RFC 3339 time of the transition into `state`.
    pub since: String,
    /// Present when `state` is `error`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorPayload>,
}

/// What the headphone monitor Bridge plays is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MonitorState {
    /// Nothing plays: no document is loaded or no Studio is connected.
    Idle,
    /// The output is opening.
    Starting,
    /// The output plays.
    Playing,
    /// The chosen output could not be opened or stopped playing. Program is not affected.
    Failed,
}

/// Body of a `monitor.state` event. Added in 1.7.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MonitorStatePayload {
    /// What the monitor is doing now.
    pub state: MonitorState,
    /// Endpoint that plays, or the one that failed. Absent when the default output is not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    /// A `source.error` code. Present when `state` is `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// Explanation for the operator. Present when `state` is `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// System audio is captured from the output the monitor plays on, so monitored sound returns to Program.
    pub echo_risk: bool,
}

/// What the recording to a file in Bridge's folder is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RecordingState {
    /// Nothing is recorded.
    Idle,
    /// The file is opening, or a new one opens after a change of the output profile.
    Starting,
    /// Data is going into the file.
    Recording,
    /// The file is being finished.
    Stopping,
    /// The recording failed or could not start. The session and RTMP are not affected.
    Error,
}

/// Body of a `recording.state` event. Added in 1.9.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecordingStatePayload {
    /// What the recording is doing now.
    pub state: RecordingState,
    /// RFC 3339 time of the transition into `state`.
    pub since: String,
    /// Folder Bridge writes to. Absent until a recording has opened its file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// Name of the file, without the folder. After `stopping` it still names the last file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// The disk is running low. The recording goes on, and stops cleanly when it gets too low.
    pub low_disk: bool,
    /// Present when `state` is `error`. Its `code` is `recording_failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorPayload>,
}

/// What the benchmark is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BenchmarkState {
    /// No benchmark ran since Bridge started, or none is wanted.
    Idle,
    /// Measuring. `progress` says what is being measured.
    Running,
    /// Finished. `result` holds the numbers.
    Completed,
    /// Ended before it finished, and `reason` says why. There is no `result`.
    Cancelled,
    /// Could not give a result, and `reason` says why. There is no `result`.
    Failed,
}

/// What one step of the benchmark measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BenchmarkKind {
    /// How fast the renderer draws a frame and reads it back.
    Render,
    /// How fast one encoder takes frames.
    Encode,
}

/// Where a running benchmark is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BenchmarkProgress {
    /// The step being measured, counted from 1.
    pub index: u32,
    /// Steps in the whole run. Known when the run starts: 2 for the renderer and 2 for each
    /// encoder.
    pub total: u32,
    /// What the step measures.
    pub kind: BenchmarkKind,
    /// The encoder, for an `encode` step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoder: Option<String>,
    /// Frame width of the step.
    pub width: u32,
    /// Frame height of the step.
    pub height: u32,
}

/// Frames per second one stage reached at one frame size.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SpeedSample {
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// The speed. Always finite and above 0: a run that gave no number is not a sample.
    pub fps: f64,
}

/// What one encoder reached.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EncoderSpeed {
    /// Encoder id, as in `capabilities.encoders`.
    pub id: String,
    /// The sizes that gave a number. Empty when the encoder failed at once.
    pub samples: Vec<SpeedSample>,
    /// Present when a run of this encoder failed or ran out of time. A text for logs, not for the
    /// operator. `samples` still holds the runs that worked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The numbers of a finished benchmark. `render` and `encoders` are the shape Studio's
/// recommendation reads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BenchmarkResult {
    /// RFC 3339 time the run finished.
    pub measured_at: String,
    /// The GPU adapter the renderer was measured on, as `capabilities.renderer.adapter`.
    pub adapter: String,
    /// The renderer at each size that worked. Never empty in a `completed` result.
    pub render: Vec<SpeedSample>,
    /// Every working encoder, in Bridge's order. At least one has a sample.
    pub encoders: Vec<EncoderSpeed>,
}

/// Body of a `benchmark.state` event. Added in 1.10.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BenchmarkStatePayload {
    /// What the benchmark is doing now.
    pub state: BenchmarkState,
    /// Where the run is. Present while `state` is `running`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<BenchmarkProgress>,
    /// Why the run ended, when `state` is `cancelled` or `failed`. A stable string: `user`,
    /// `stream_started`, `recording_started`, `no_clients`, `timed_out`, `render_failed`,
    /// `encoders_failed`. A newer Bridge may add more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The numbers. Present when `state` is `completed`, and only then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<BenchmarkResult>,
}

/// What a film is doing, when it does not simply play.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MediaFilmState {
    /// Frozen where it was, by the operator.
    Paused,
    /// Back at the first frame and frozen there, by the operator.
    Stopped,
    /// It reached its end by itself and holds the last frame. `play` or `restart` starts it again.
    Ended,
}

/// One film that does not play.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MediaFilm {
    /// Source of the film.
    pub source_id: SourceId,
    /// Why it does not play.
    pub state: MediaFilmState,
}

/// Body of a `media.state` event. Added in 1.12.
///
/// It lists every film that is paused, stopped, or ended, so Studio replaces what it knew. A
/// source that is not listed plays. It carries no position. Sources that share one file share one
/// film in Bridge, so they are listed together.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MediaStatePayload {
    /// Films that do not play, in no particular order.
    pub films: Vec<MediaFilm>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_and_rtmp_states_are_snake_case() {
        assert_eq!(
            serde_json::to_value(SessionState::Initializing).expect("session state"),
            "initializing"
        );
        assert_eq!(
            serde_json::to_value(RtmpState::Connecting).expect("rtmp state"),
            "connecting"
        );
        assert_eq!(
            serde_json::to_value(RecordingState::Recording).expect("recording state"),
            "recording"
        );
    }

    #[test]
    fn a_running_benchmark_has_progress_and_no_result_or_reason() {
        let payload = BenchmarkStatePayload {
            state: BenchmarkState::Running,
            progress: Some(BenchmarkProgress {
                index: 3,
                total: 6,
                kind: BenchmarkKind::Encode,
                encoder: Some("libx264".to_owned()),
                width: 1920,
                height: 1080,
            }),
            reason: None,
            result: None,
        };
        assert_eq!(
            serde_json::to_value(&payload).expect("payload"),
            serde_json::json!({
                "state": "running",
                "progress": { "index": 3, "total": 6, "kind": "encode", "encoder": "libx264", "width": 1920, "height": 1080 }
            })
        );
    }
}
