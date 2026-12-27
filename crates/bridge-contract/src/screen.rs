//! Picking a screen or a window in the system's own dialog (the Linux portal). Added in 1.22.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::RequestId;

/// What the dialog offers: the values of `screen.settings.captureTarget`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ScreenPickTarget {
    /// A whole screen.
    Display,
    /// One window.
    Window,
}

/// Payload of `screen.pick`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ScreenPick {
    /// What the dialog offers.
    pub target: ScreenPickTarget,
}

/// How a `screen.pick` ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ScreenPickOutcome {
    /// The operator picked. `displayId` and `captureTarget` are set.
    Picked,
    /// The operator closed the dialog.
    Cancelled,
    /// Another pick is waiting for its answer. No dialog was shown for this one.
    Busy,
    /// The pick did not work. `code` and `message` are set.
    Failed,
}

/// Payload of `screen.picked`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ScreenPickedPayload {
    /// The `id` of the `screen.pick` this answers.
    pub command_id: RequestId,
    /// How it ended.
    pub outcome: ScreenPickOutcome,
    /// The value for `screen.displayId`, `portal:` and 32 hex digits. With `picked`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_id: Option<String>,
    /// What was picked. With `picked`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_target: Option<ScreenPickTarget>,
    /// Width in pixels, when the system says it. With `picked`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Height in pixels, when the system says it. With `picked`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    /// A `source.error` code. With `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// For the operator and the log. With `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}
