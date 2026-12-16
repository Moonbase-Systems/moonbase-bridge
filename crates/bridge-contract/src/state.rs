//! Session and RTMP states.
//!
//! The two machines are independent. A session error does not change RTMP, and an RTMP
//! error does not change the session. Allowed transitions are described in `docs/contract.md`
//! and implemented in `bridge-session`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::ErrorPayload;
use crate::ids::SceneId;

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
}
