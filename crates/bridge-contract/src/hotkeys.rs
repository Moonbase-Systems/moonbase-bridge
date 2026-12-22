//! Global hotkeys for the scenes. Added in 1.19.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A modifier of a global hotkey.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyModifier {
    /// Ctrl.
    Ctrl,
    /// Alt. `AltGr` counts as Ctrl and Alt.
    Alt,
    /// Shift.
    Shift,
    /// The Windows key.
    Win,
}

/// The keys of a global hotkey: modifiers and one physical key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HotkeyKeys {
    /// Order does not matter. A repeated modifier counts once.
    pub modifiers: Vec<HotkeyModifier>,
    /// Physical key, named as `KeyboardEvent.code`: `Digit0`…`Digit9`, `KeyA`…`KeyZ`,
    /// `F1`…`F24`, `Numpad0`…`Numpad9`.
    pub code: String,
}

/// The hotkey of one action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HotkeyBinding {
    /// `scene.1`…`scene.9` or `orbit.1`…`orbit.9`.
    pub action: String,
    /// The keys.
    pub keys: HotkeyKeys,
}

/// Body of `hotkeys.set`. The list replaces the stored one. Added in 1.19.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HotkeysSet {
    /// Whether the hotkeys are registered with the system.
    pub enabled: bool,
    /// At most one entry per action. An action that is absent has no hotkey.
    pub bindings: Vec<HotkeyBinding>,
}

/// One stored hotkey and whether the system holds it for Bridge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HotkeyBindingState {
    /// `scene.1`…`scene.9` or `orbit.1`…`orbit.9`.
    pub action: String,
    /// The keys.
    pub keys: HotkeyKeys,
    /// `false` while `enabled` is off, and when another program holds the keys.
    pub registered: bool,
}

/// Body of `hotkeys.state`. Added in 1.19.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HotkeysStatePayload {
    /// Whether the hotkeys are on.
    pub enabled: bool,
    /// The stored hotkeys, in the order of the last `hotkeys.set`.
    pub bindings: Vec<HotkeyBindingState>,
}
