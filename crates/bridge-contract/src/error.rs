//! Errors Bridge returns to Studio.
//!
//! `message` is for logs. Studio builds the operator-facing text from [`ErrorCode`].

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Why a command or a connection failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The two sides disagree on the contract major version.
    ContractMismatch,
    /// A command arrived before `hello`.
    HandshakeRequired,
    /// The bytes are not a frame.
    InvalidFrame,
    /// `type` is not a command this Bridge knows.
    UnknownCommand,
    /// `type` is known, but `payload` does not match it.
    InvalidPayload,
    /// The command is not valid in the current session or RTMP state.
    InvalidState,
    /// `baseRevision` does not match the project Bridge has loaded.
    RevisionConflict,
    /// The project object failed the contract check.
    InvalidProject,
    /// The command is known, but this Bridge does not implement it yet.
    NotSupported,
    /// Bridge failed for a reason that is not one of the cases above.
    Internal,
    /// `stream.start` found no usable RTMP destination in the project. Added in 1.2.
    ///
    /// `details.field` names the missing or bad setting.
    StreamNotConfigured,
    /// The output process could not start, connect, or keep publishing. Added in 1.2.
    ///
    /// Arrives in `rtmp.state.error`. `details.reason` is a stable string, for example
    /// `connection_refused`.
    OutputFailed,
    /// A recording could not start, or ended with an error. Added in 1.9.
    ///
    /// Arrives in `recording.state.error`, and as the answer to `recording.start` when the
    /// project cannot be recorded. `details.reason` is a stable string, for example `disk_low`.
    RecordingFailed,
}

/// Body of an `error` frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ErrorPayload {
    /// Machine-readable reason. Studio maps this to a translated message.
    pub code: ErrorCode,
    /// Log text. Not shown to the operator as-is.
    pub message: String,
    /// Extra context for logs. Omitted when empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Map<String, Value>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_codes_are_snake_case() {
        assert_eq!(
            serde_json::to_value(ErrorCode::ContractMismatch).expect("code"),
            "contract_mismatch"
        );
        assert_eq!(
            serde_json::to_value(ErrorCode::HandshakeRequired).expect("code"),
            "handshake_required"
        );
    }
}
