//! Frames on the wire: `{ "type", "id"?, "payload" }`.
//!
//! Bridge reads a [`RawFrame`] first. [`parse_client_frame`] then turns it into a [`ClientFrame`]
//! or an error that still carries the request id. An unknown command does not drop the socket.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::command::{
    DevicesList, MediaControl, OverlayVoiceGain, OverlayVoiceStart, OverlayVoiceStop, ProgramSetScene, ProjectUpdate,
    SessionLoad,
};
use crate::director::{
    DirectorCancelNext, DirectorModulesChoose, DirectorModulesInstall, DirectorModulesStatePayload, DirectorSetMode,
    DirectorStatePayload,
};
use crate::error::{ErrorCode, ErrorPayload};
use crate::event::{
    AudioLevels, DevicesChanged, OverlayVoiceEnded, RuntimeStats, SourceError, SourceRecovered, WindowsListed,
};
use crate::hello::{BridgeHello, ClientHello};
use crate::hotkeys::{HotkeysSet, HotkeysStatePayload};
use crate::ids::RequestId;
use crate::mixer::MixerSet;
use crate::plugin::DirectorPluginsStatePayload;
use crate::preview::PreviewSetScene;
use crate::screen::{ScreenPick, ScreenPickedPayload};
use crate::state::{
    BenchmarkStatePayload, MediaStatePayload, MonitorStatePayload, RecordingStatePayload, RtmpStatePayload,
    SessionStatePayload,
};

/// Largest frame the transport accepts, in bytes.
///
/// Stage 2 enforces this. The contract records the number so both sides share it.
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// WebSocket close code Bridge uses when `hello` reports a different contract major.
///
/// Stage 2 sends it. Studio treats the socket as closed on purpose.
pub const CLOSE_CONTRACT_MISMATCH: u16 = 4001;

/// Commands Studio may send.
///
/// [`parse_client_frame`] uses this list to tell `unknown_command` from `invalid_payload`.
pub const CLIENT_COMMANDS: &[&str] = &[
    "hello",
    "session.load",
    "project.update",
    "program.setScene",
    "stream.start",
    "stream.stop",
    "stream.pause",
    "stream.resume",
    "devices.list",
    "windows.list",
    "overlay.voice.start",
    "overlay.voice.stop",
    "overlay.voice.gain",
    "recording.start",
    "recording.stop",
    "recording.openFolder",
    "benchmark.start",
    "benchmark.cancel",
    "media.control",
    "director.setMode",
    "director.pause",
    "director.modules.install",
    "director.modules.choose",
    "director.plugins.rescan",
    "director.plugins.restart",
    "director.plugins.openFolder",
    "director.cancelNext",
    "hotkeys.set",
    "preview.setScene",
    "mixer.set",
    "screen.pick",
];

/// Payload of a command that takes no parameters.
///
/// An empty struct serializes as `{}`. A unit struct would serialize as `null`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Empty {}

/// Envelope Bridge reads before it knows the command.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RawFrame {
    /// Command or event name, for example `session.load`.
    #[serde(rename = "type")]
    pub frame_type: String,
    /// Present on commands, `ack`, and command errors. Absent on events and on frames that failed before the id was known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<RequestId>,
    /// Required on the wire, including `{}`.
    ///
    /// A missing payload reads as `null` here, so the frame still yields its id and becomes
    /// `invalid_payload` instead of an unreadable frame.
    #[serde(default)]
    pub payload: Value,
}

/// A command Studio sends.
///
/// Every variant has a request id and a payload. The payload is `{}` when the command takes nothing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type")]
pub enum ClientFrame {
    /// Studio introduces itself. Required before any other command.
    #[serde(rename = "hello")]
    Hello { id: RequestId, payload: ClientHello },
    /// Replace the loaded project.
    #[serde(rename = "session.load")]
    SessionLoad { id: RequestId, payload: SessionLoad },
    /// Replace the loaded project after an edit. `baseRevision` must match.
    #[serde(rename = "project.update")]
    ProjectUpdate { id: RequestId, payload: ProjectUpdate },
    /// Switch Program to another scene without dropping RTMP.
    #[serde(rename = "program.setScene")]
    ProgramSetScene { id: RequestId, payload: ProgramSetScene },
    /// Start the program and the publication. Settings come from the loaded document.
    #[serde(rename = "stream.start")]
    StreamStart { id: RequestId, payload: Empty },
    /// Stop the program. The loaded project stays.
    #[serde(rename = "stream.stop")]
    StreamStop { id: RequestId, payload: Empty },
    /// Disconnect RTMP. The process and the project stay.
    #[serde(rename = "stream.pause")]
    StreamPause { id: RequestId, payload: Empty },
    /// Publish again after `stream.pause`.
    #[serde(rename = "stream.resume")]
    StreamResume { id: RequestId, payload: Empty },
    /// Ask for a device list. The list arrives as `devices.changed`.
    #[serde(rename = "devices.list")]
    DevicesList { id: RequestId, payload: DevicesList },
    /// Ask for the windows that can be captured. The list arrives as `windows.listed`. Added in 1.5.
    #[serde(rename = "windows.list")]
    WindowsList { id: RequestId, payload: Empty },
    /// Play an overlay sound on the overlay bus. Added in 1.6.
    #[serde(rename = "overlay.voice.start")]
    OverlayVoiceStart { id: RequestId, payload: OverlayVoiceStart },
    /// Stop an overlay voice. Added in 1.6.
    #[serde(rename = "overlay.voice.stop")]
    OverlayVoiceStop { id: RequestId, payload: OverlayVoiceStop },
    /// Change the gain of an overlay voice. Added in 1.6.
    #[serde(rename = "overlay.voice.gain")]
    OverlayVoiceGain { id: RequestId, payload: OverlayVoiceGain },
    /// Record Program and the mix to a file in Bridge's folder. Added in 1.9.
    #[serde(rename = "recording.start")]
    RecordingStart { id: RequestId, payload: Empty },
    /// Finish the recording. Added in 1.9.
    #[serde(rename = "recording.stop")]
    RecordingStop { id: RequestId, payload: Empty },
    /// Open Bridge's recording folder in the file manager of the machine Bridge runs on. Carries
    /// nothing: Bridge opens its own folder and never one a client names. Added in 1.13.
    #[serde(rename = "recording.openFolder")]
    RecordingOpenFolder { id: RequestId, payload: Empty },
    /// Measure the renderer and each encoder. Carries no numbers: Bridge decides what to measure.
    /// Added in 1.10.
    #[serde(rename = "benchmark.start")]
    BenchmarkStart { id: RequestId, payload: Empty },
    /// End a running benchmark. `ack` when none runs. Added in 1.10.
    #[serde(rename = "benchmark.cancel")]
    BenchmarkCancel { id: RequestId, payload: Empty },
    /// Play, pause, stop or restart the film of one `animation` source. Sent with `media_control`
    /// only. Added in 1.12.
    #[serde(rename = "media.control")]
    MediaControl { id: RequestId, payload: MediaControl },
    /// Switch the director between auto and manual. Added in 1.15.
    #[serde(rename = "director.setMode")]
    DirectorSetMode { id: RequestId, payload: DirectorSetMode },
    /// Pause the director in `auto`: Program stays and the director does not switch
    /// (`director.state.paused`). `director.setMode { auto }` resumes it. Added in 1.18.
    #[serde(rename = "director.pause")]
    DirectorPause { id: RequestId, payload: Empty },
    /// Download and install a director package. Sent with `director_modules` only. Added in 1.16.
    #[serde(rename = "director.modules.install")]
    DirectorModulesInstall {
        id: RequestId,
        payload: DirectorModulesInstall,
    },
    /// Choose the version of a package, or automatic updates. For a package with `versions` only.
    /// Added in 1.24.
    #[serde(rename = "director.modules.choose")]
    DirectorModulesChoose {
        id: RequestId,
        payload: DirectorModulesChoose,
    },
    /// Read the directors folder again. Sent with `director_plugins` only. Added in 1.26.
    #[serde(rename = "director.plugins.rescan")]
    DirectorPluginsRescan { id: RequestId, payload: Empty },
    /// Start the plugin of the loaded document again. `invalid_state` when the document names none
    /// or it is not installed. Added in 1.26.
    #[serde(rename = "director.plugins.restart")]
    DirectorPluginsRestart { id: RequestId, payload: Empty },
    /// Open the directors folder in the file manager of the machine Bridge runs on. Added in 1.26.
    #[serde(rename = "director.plugins.openFolder")]
    DirectorPluginsOpenFolder { id: RequestId, payload: Empty },
    /// Cancel the announced next scene. `ack` also when it is already gone. Added in 1.26.
    #[serde(rename = "director.cancelNext")]
    DirectorCancelNext { id: RequestId, payload: DirectorCancelNext },
    /// Replace the global hotkeys and turn them on or off. Sent with `global_hotkeys` only.
    /// Added in 1.19.
    #[serde(rename = "hotkeys.set")]
    HotkeysSet { id: RequestId, payload: HotkeysSet },
    /// Choose the scene `GET /preview.mjpeg` shows. Sent with `scene_preview` only. Added in 1.20.
    #[serde(rename = "preview.setScene")]
    PreviewSetScene { id: RequestId, payload: PreviewSetScene },
    /// Change a strip of the mix without a document revision. Sent with `mixer_control` only.
    /// Added in 1.21.
    #[serde(rename = "mixer.set")]
    MixerSet { id: RequestId, payload: MixerSet },
    /// Open the system's dialog that picks a screen or a window. `ack` means the dialog was asked
    /// for; `screen.picked` carries the answer. Sent with `screen_pick` only. Added in 1.22.
    #[serde(rename = "screen.pick")]
    ScreenPick { id: RequestId, payload: ScreenPick },
}

/// A frame Bridge sends.
///
/// `ack` and `error` answer one command. Every other variant is an event and has no request id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type")]
pub enum ServerFrame {
    /// The command was accepted. The effect arrives later as an event.
    #[serde(rename = "ack")]
    Ack { id: RequestId, payload: Empty },
    /// The command or the connection failed.
    ///
    /// `id` is omitted when the bytes could not be parsed, so there is no command to answer.
    #[serde(rename = "error")]
    Error {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<RequestId>,
        payload: ErrorPayload,
    },
    /// Sent once, immediately after the socket opens, before Studio says `hello`.
    #[serde(rename = "bridge.hello")]
    BridgeHello { payload: BridgeHello },
    /// Current session state. Also part of the snapshot after `hello`.
    #[serde(rename = "session.state")]
    SessionState { payload: SessionStatePayload },
    /// Current RTMP state. Also part of the snapshot after `hello`.
    #[serde(rename = "rtmp.state")]
    RtmpState { payload: RtmpStatePayload },
    /// Full device list. Replaces the previous list.
    #[serde(rename = "devices.changed")]
    DevicesChanged { payload: DevicesChanged },
    /// One sample of encoder and process numbers.
    #[serde(rename = "runtime.stats")]
    RuntimeStats { payload: RuntimeStats },
    /// One source failed. The rest of the program keeps drawing.
    #[serde(rename = "source.error")]
    SourceError { payload: SourceError },
    /// A source that had failed is producing frames again.
    #[serde(rename = "source.recovered")]
    SourceRecovered { payload: SourceRecovered },
    /// Windows that can be captured, after `windows.list`. Added in 1.5.
    #[serde(rename = "windows.listed")]
    WindowsListed { payload: WindowsListed },
    /// Meters of the program mix, up to 15 per second, lossy, not in the snapshot. Added in 1.6.
    #[serde(rename = "audio.levels")]
    AudioLevels { payload: AudioLevels },
    /// An overlay voice stopped playing. Added in 1.6.
    #[serde(rename = "overlay.voice.ended")]
    OverlayVoiceEnded { payload: OverlayVoiceEnded },
    /// What the headphone monitor is doing. Sent with `audio_monitor` only. Added in 1.7.
    #[serde(rename = "monitor.state")]
    MonitorState { payload: MonitorStatePayload },
    /// What the recording is doing. Sent with `recording` only. Added in 1.9.
    #[serde(rename = "recording.state")]
    RecordingState { payload: RecordingStatePayload },
    /// What the benchmark is doing. Sent with `benchmark` only. Added in 1.10.
    #[serde(rename = "benchmark.state")]
    BenchmarkState { payload: BenchmarkStatePayload },
    /// The films the operator holds. Sent with `media_control` only. Added in 1.12.
    #[serde(rename = "media.state")]
    MediaState { payload: MediaStatePayload },
    /// What the director does. Sent with `director` only. Added in 1.15.
    #[serde(rename = "director.state")]
    DirectorState { payload: DirectorStatePayload },
    /// The director packages Bridge offers and where each is. Sent with `director_modules` only.
    /// Added in 1.16.
    #[serde(rename = "director.modules.state")]
    DirectorModulesState { payload: DirectorModulesStatePayload },
    /// The director plugins of the machine. Sent with `director_plugins` only. Added in 1.26.
    #[serde(rename = "director.plugins.state")]
    DirectorPluginsState { payload: DirectorPluginsStatePayload },
    /// The global hotkeys Bridge holds. Sent with `global_hotkeys` only. Added in 1.19.
    #[serde(rename = "hotkeys.state")]
    HotkeysState { payload: HotkeysStatePayload },
    /// How a `screen.pick` ended. Sent with `screen_pick` only, not in the snapshot.
    /// Added in 1.22.
    #[serde(rename = "screen.picked")]
    ScreenPicked { payload: ScreenPickedPayload },
}

/// Failure of [`parse_client_frame`].
#[derive(Debug, Clone, PartialEq, Error)]
pub enum ClientFrameError {
    /// The bytes are not a frame. No request id is available.
    #[error("{message}")]
    Unreadable {
        /// Serde's explanation, prefixed so logs name the contract error.
        message: String,
    },
    /// The envelope was read and then rejected.
    #[error("{}", payload.message)]
    Rejected {
        /// Request id from the envelope, when it had one.
        id: Option<RequestId>,
        /// Error Bridge would put in an `error` frame.
        payload: ErrorPayload,
    },
}

impl ClientFrameError {
    /// Contract error code for this failure.
    #[must_use]
    pub const fn code(&self) -> ErrorCode {
        match self {
            Self::Unreadable { .. } => ErrorCode::InvalidFrame,
            Self::Rejected { payload, .. } => payload.code,
        }
    }
}

/// Read a client command.
///
/// A frame that is not JSON, or that has no `type`, is [`ErrorCode::InvalidFrame`] and has no
/// id. A known `type` with a bad or missing payload is [`ErrorCode::InvalidPayload`] and keeps
/// the id. Anything else is [`ErrorCode::UnknownCommand`] and also keeps the id.
pub fn parse_client_frame(bytes: &[u8]) -> Result<ClientFrame, ClientFrameError> {
    let raw = serde_json::from_slice::<RawFrame>(bytes).map_err(|error| ClientFrameError::Unreadable {
        message: format!("invalid frame: {error}"),
    })?;

    if !CLIENT_COMMANDS.contains(&raw.frame_type.as_str()) {
        return Err(ClientFrameError::Rejected {
            id: raw.id,
            payload: ErrorPayload {
                code: ErrorCode::UnknownCommand,
                message: format!("unknown command '{}'", raw.frame_type),
                details: None,
            },
        });
    }

    serde_json::from_slice(bytes).map_err(|error| ClientFrameError::Rejected {
        id: raw.id,
        payload: ErrorPayload {
            code: ErrorCode::InvalidPayload,
            message: error.to_string(),
            details: None,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_payload_is_an_object() {
        assert_eq!(serde_json::to_value(Empty {}).expect("empty"), serde_json::json!({}));
    }

    #[test]
    fn unknown_command_keeps_the_request_id() {
        let error = parse_client_frame(br#"{"type":"nope","id":"c-42","payload":{}}"#).expect_err("unknown");
        assert_eq!(error.code(), ErrorCode::UnknownCommand);
        match error {
            ClientFrameError::Rejected { id, .. } => assert_eq!(id.expect("id").0, "c-42"),
            ClientFrameError::Unreadable { message } => panic!("parsed as unreadable: {message}"),
        }
    }

    #[test]
    fn known_command_with_a_bad_payload_keeps_the_request_id() {
        for command in CLIENT_COMMANDS {
            let json = format!(r#"{{"type":"{command}","id":"c-7","payload":1}}"#);
            let error = parse_client_frame(json.as_bytes()).expect_err("bad payload");
            assert_eq!(error.code(), ErrorCode::InvalidPayload, "{command}");
            match error {
                ClientFrameError::Rejected { id, .. } => assert_eq!(id.expect("id").0, "c-7"),
                ClientFrameError::Unreadable { message } => panic!("{command} unreadable: {message}"),
            }
        }
    }

    #[test]
    fn command_without_payload_keeps_the_request_id() {
        let error = parse_client_frame(br#"{"type":"stream.start","id":"c-1"}"#).expect_err("missing payload");
        assert_eq!(error.code(), ErrorCode::InvalidPayload);
        match error {
            ClientFrameError::Rejected { id, .. } => assert_eq!(id.expect("id").0, "c-1"),
            ClientFrameError::Unreadable { message } => panic!("parsed as unreadable: {message}"),
        }
    }

    #[test]
    fn unreadable_frame_has_no_request_id() {
        let error = parse_client_frame(b"not-json").expect_err("garbage");
        assert_eq!(error.code(), ErrorCode::InvalidFrame);
        assert!(matches!(error, ClientFrameError::Unreadable { .. }));
    }
}
