//! Director plugins: what a plugin's manifest declares, what Studio gets of it, and the lines
//! Bridge and a plugin exchange. Added in 1.27.
//!
//! The standard is `docs/director-plugins.md`. `schema/director-manifest.json` and
//! `schema/director-plugin-messages.json` are generated from these types for plugin authors.
//! Bridge does not read a manifest through serde: `bridge-director` checks it key by key, so an
//! error names the path of the fault.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::director::{DecisionReason, DirectorMode, SignalSubject};
use crate::event::ChannelLevel;
use crate::ids::SceneId;
use crate::state::SessionState;

/// The version of the plugin API: `api` of a manifest, `hello` and `ready`.
pub const DIRECTOR_PLUGIN_API: u32 = 1;

/// A text of a manifest: one string, or one per language (`pl`, `en`). Studio shows the
/// operator's language, then `en`, then any.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum PluginText {
    /// The same in every language.
    Plain(String),
    /// Language code to string.
    Localized(BTreeMap<String, String>),
}

/// One choice of a `select` field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PluginSelectOption {
    /// What the plugin gets.
    pub value: String,
    /// What Studio shows.
    pub name: PluginText,
}

/// One setting of a plugin. Studio draws the form from these.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PluginField {
    /// A switch.
    Toggle {
        /// Key of the value.
        id: String,
        /// Label.
        name: PluginText,
        /// Longer text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<PluginText>,
        /// Value without a stored one.
        default: bool,
    },
    /// A number on the grid `min + k * step`.
    Slider {
        /// Key of the value.
        id: String,
        /// Label.
        name: PluginText,
        /// Longer text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<PluginText>,
        /// Smallest value.
        min: f64,
        /// Largest value.
        max: f64,
        /// Distance between two values.
        step: f64,
        /// Shown after the number.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unit: Option<String>,
        /// Value without a stored one.
        default: f64,
    },
    /// A number inside `min..max`.
    Number {
        /// Key of the value.
        id: String,
        /// Label.
        name: PluginText,
        /// Longer text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<PluginText>,
        /// Smallest value.
        min: f64,
        /// Largest value.
        max: f64,
        /// A hint for the input, not enforced.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<f64>,
        /// Shown after the number.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unit: Option<String>,
        /// Value without a stored one.
        default: f64,
    },
    /// One of a few choices.
    Select {
        /// Key of the value.
        id: String,
        /// Label.
        name: PluginText,
        /// Longer text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<PluginText>,
        /// 2 to 32 choices.
        options: Vec<PluginSelectOption>,
        /// One of the `value`s.
        default: String,
    },
}

impl PluginField {
    /// Key of the value inside its list.
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Toggle { id, .. } | Self::Slider { id, .. } | Self::Number { id, .. } | Self::Select { id, .. } => id,
        }
    }
}

/// A group of settings in the form.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PluginTool {
    /// Also the `tool` of a score contribution.
    pub id: String,
    /// Title of the group.
    pub name: PluginText,
    /// Longer text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<PluginText>,
    /// The settings of the group. A tool with none is not drawn.
    pub fields: Vec<PluginField>,
}

/// How Studio names the value of a signal kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PluginSignalText {
    /// Name of the kind.
    pub name: PluginText,
    /// Shown when `value >= 0.5`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<PluginText>,
    /// Shown below 0.5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off: Option<PluginText>,
}

/// `inputs.frames` of a manifest: `false`, or the default width of the camera pictures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum PluginFrames {
    /// Only `false`: no pictures.
    Off(bool),
    /// Bridge keeps cameras open and serves their pictures.
    Width {
        /// Default width, 64 to 640.
        width: u32,
    },
}

impl PluginFrames {
    /// The default width, `None` without pictures.
    #[must_use]
    pub const fn width(self) -> Option<u32> {
        match self {
            Self::Off(_) => None,
            Self::Width { width } => Some(width),
        }
    }
}

impl Default for PluginFrames {
    fn default() -> Self {
        Self::Off(false)
    }
}

/// `inputs.audio` of a manifest: `false`, or the sample rate of the microphone sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum PluginAudio {
    /// Only `false`: no sound.
    Off(bool),
    /// Bridge serves the sound of the microphones.
    Rate {
        /// 16000 or 48000.
        #[serde(rename = "sampleRate")]
        sample_rate: u32,
    },
}

impl PluginAudio {
    /// The sample rate, `None` without sound.
    #[must_use]
    pub const fn sample_rate(self) -> Option<u32> {
        match self {
            Self::Off(_) => None,
            Self::Rate { sample_rate } => Some(sample_rate),
        }
    }
}

impl Default for PluginAudio {
    fn default() -> Self {
        Self::Off(false)
    }
}

/// What Bridge gives the plugin beside the studio and the settings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PluginInputs {
    /// Bridge sends `levels`.
    #[serde(default)]
    pub levels: bool,
    /// Bridge serves camera pictures.
    #[serde(default)]
    pub frames: PluginFrames,
    /// Bridge serves the sound of the microphones.
    #[serde(default)]
    pub audio: PluginAudio,
}

/// The program of one platform.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PluginRun {
    /// Path relative to the plugin folder, with `/`.
    pub program: String,
    /// At most 32.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
}

/// `manifest.json` of a plugin folder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PluginManifest {
    /// Must be 1.
    pub api: u32,
    /// Matches `^[a-z0-9]+([._-][a-z0-9]+)*$`, at most 64 characters.
    pub id: String,
    /// 1 to 80 characters.
    pub name: PluginText,
    /// At most 400 characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<PluginText>,
    /// At most 32 characters. Bridge does not compare versions.
    pub version: String,
    /// At most 120 characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// `https://` address, at most 300 characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    /// Program per `{os}-{arch}`, for example `windows-x86_64`.
    pub run: BTreeMap<String, PluginRun>,
    /// What the plugin reads.
    #[serde(default)]
    pub inputs: PluginInputs,
    /// General settings, at most 32.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<PluginField>,
    /// Groups of settings, at most 32.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<PluginTool>,
    /// Text of each `reason.code` the plugin sends.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub reasons: BTreeMap<String, PluginText>,
    /// Text of each `signal.kind`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub signals: BTreeMap<String, PluginSignalText>,
}

/// Where a plugin is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PluginState {
    /// Valid, not running.
    Available,
    /// Started, not `ready` yet.
    Starting,
    /// Running.
    Running,
    /// It stopped by a fault. `error` says why.
    Failed,
    /// Its folder or manifest is wrong. `error` says why. Only `folder` is certain.
    Invalid,
    /// No program for this machine.
    Unsupported,
}

/// Why a plugin is `failed` or `invalid`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PluginError {
    /// Stable string, see [`plugin_error`].
    pub code: String,
    /// Log text. It names the path of a manifest fault.
    pub message: String,
}

/// `PluginError.code` values.
pub mod plugin_error {
    /// The manifest is missing, too large, or breaks a rule.
    pub const MANIFEST_INVALID: &str = "manifest_invalid";
    /// `api` is not 1, in the manifest or in `ready`.
    pub const API_UNSUPPORTED: &str = "api_unsupported";
    /// Another folder has the same `id`.
    pub const DUPLICATE_ID: &str = "duplicate_id";
    /// The program cannot be started.
    pub const SPAWN_FAILED: &str = "spawn_failed";
    /// No `ready` in time.
    pub const HANDSHAKE_TIMEOUT: &str = "handshake_timeout";
    /// The process ended by itself.
    pub const EXITED: &str = "exited";
    /// Nothing on stdout for too long, or the plugin stopped reading.
    pub const SILENT: &str = "silent";
    /// Lines that are not valid messages, or one over 1 MiB.
    pub const PROTOCOL: &str = "protocol";
}

/// One plugin folder of `director.plugins.state`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DirectorPlugin {
    /// Id of the manifest, `null` when the folder is `invalid`.
    pub id: Option<String>,
    /// Name of the sub-folder.
    pub folder: String,
    /// Where it is.
    pub state: PluginState,
    /// Set when `failed` or `invalid`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<PluginError>,
    /// The manifest's, absent when `invalid`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<PluginText>,
    /// The manifest's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<PluginText>,
    /// The manifest's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The manifest's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// The manifest's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    /// The manifest's, absent when `invalid`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inputs: Option<PluginInputs>,
    /// The manifest's general settings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<PluginField>,
    /// The manifest's tools.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<PluginTool>,
    /// The manifest's reason texts.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub reasons: BTreeMap<String, PluginText>,
    /// The manifest's signal texts.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub signals: BTreeMap<String, PluginSignalText>,
}

/// The plugin the loaded document names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SelectedPlugin {
    /// Id the document names.
    pub id: String,
    /// Whether it is in the folder.
    pub installed: bool,
}

/// Body of `director.plugins.state`. Added in 1.27.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DirectorPluginsStatePayload {
    /// The directors folder of this machine.
    pub dir: String,
    /// Whether `director.plugins.openFolder` works: Bridge can open a folder in the file manager.
    #[serde(default)]
    pub can_open_folder: bool,
    /// `null` when the document names no plugin or none is loaded.
    pub selected: Option<SelectedPlugin>,
    /// Every sub-folder, ordered by folder name.
    pub plugins: Vec<DirectorPlugin>,
}

/// `hello.bridge`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostBridge {
    /// Version of Bridge.
    pub version: String,
}

/// `hello.plugin`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HostPlugin {
    /// Id of the manifest.
    pub id: String,
}

/// `hello.media`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HostMedia {
    /// Address of Bridge's HTTP server, without a trailing slash.
    pub base_url: String,
}

/// `stage.project`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StageProject {
    /// Project id.
    pub id: String,
    /// Project name.
    pub name: String,
}

/// `stage.people[]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StagePerson {
    /// Person id.
    pub id: String,
    /// Name in Studio.
    pub name: String,
}

/// `stage.cameras[].shot`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StageShot {
    /// Close-up.
    Close,
    /// Medium shot.
    Medium,
    /// Wide shot.
    Wide,
    /// A value from a newer Studio.
    Unknown,
}

/// `stage.cameras[]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StageCameraInfo {
    /// Studio camera id.
    pub id: String,
    /// Name in Studio.
    pub name: String,
    /// Source the camera draws from.
    pub source_id: String,
    /// Kind of shot.
    pub shot: StageShot,
    /// 1 to 5.
    pub priority: u8,
    /// People the camera shows.
    pub person_ids: Vec<String>,
    /// Where to read its pictures. `null` when the plugin did not ask for frames or the camera is
    /// not watched.
    pub frame_url: Option<String>,
}

/// `stage.microphones[]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StageMicrophone {
    /// Microphone id.
    pub id: String,
    /// Name in Studio.
    pub name: String,
    /// Mixer channel of `levels`.
    pub channel_id: String,
    /// Who speaks into it, `null` without a person.
    pub person_id: Option<String>,
    /// Where to read its sound. `null` when the plugin did not ask for audio, the microphone has
    /// no mixer channel, or it is past the eighth.
    pub audio_url: Option<String>,
}

/// `stage.scenes[]`: an available scene, the only kind a plugin may cut to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StageSceneInfo {
    /// Scene id.
    pub id: SceneId,
    /// Name in Studio.
    pub name: String,
    /// Studio cameras the scene shows.
    pub camera_ids: Vec<String>,
    /// People those cameras show.
    pub person_ids: Vec<String>,
}

/// The studio of the loaded document, `stage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PluginStage {
    /// The document.
    pub project: StageProject,
    /// Every person of the studio.
    pub people: Vec<StagePerson>,
    /// Every camera of the studio.
    pub cameras: Vec<StageCameraInfo>,
    /// Every microphone of the studio.
    pub microphones: Vec<StageMicrophone>,
    /// The available scenes.
    pub scenes: Vec<StageSceneInfo>,
}

/// Why `state` was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StateCause {
    /// The first state after `ready`.
    Start,
    /// The operator changed the mode, paused, resumed or picked a scene.
    Operator,
    /// A cut of the plugin.
    Director,
    /// The document.
    Project,
    /// The session state.
    Session,
}

/// Why a `cut` was refused, `cut.result.code`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CutCode {
    /// The mode is `manual`.
    Manual,
    /// The operator paused the automatic.
    Paused,
    /// The session is not `ready` or `running`.
    Session,
    /// Not an available scene.
    NotAvailable,
    /// The operator cancelled the `next` this cut names.
    Cancelled,
    /// The operator picked a scene at the same moment.
    Operator,
    /// The session refused; `message` says why.
    Refused,
}

/// One line from Bridge to the plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type")]
pub enum HostMessage {
    /// First message, once.
    #[serde(rename = "hello")]
    Hello {
        /// [`DIRECTOR_PLUGIN_API`].
        api: u32,
        /// Who the plugin talks to.
        bridge: HostBridge,
        /// Who the plugin is.
        plugin: HostPlugin,
        /// Where camera pictures are.
        media: HostMedia,
    },
    /// The studio.
    #[serde(rename = "stage")]
    Stage(PluginStage),
    /// The complete cleaned values.
    #[serde(rename = "settings")]
    Settings {
        /// Key to value; a tool's field has the key `toolId.fieldId`.
        values: Map<String, Value>,
    },
    /// Mode and Program.
    #[serde(rename = "state", rename_all = "camelCase")]
    State {
        /// `auto` or `manual`.
        mode: DirectorMode,
        /// The operator paused the automatic.
        paused: bool,
        /// A `cut` would not be refused for mode, pause or session.
        can_cut: bool,
        /// The scene on Program, also one that is not available.
        program_scene_id: Option<SceneId>,
        /// The session state of the contract with Studio.
        session: SessionState,
        /// Why this state was sent.
        cause: StateCause,
    },
    /// Readings of the mixer, lossy.
    #[serde(rename = "levels")]
    Levels {
        /// The channel entries of `audio.levels`.
        channels: Vec<ChannelLevel>,
    },
    /// The answer to a `cut`.
    #[serde(rename = "cut.result", rename_all = "camelCase")]
    CutResult {
        /// The scene of the cut.
        scene_id: SceneId,
        /// Whether Program changed, or already showed the scene.
        ok: bool,
        /// Why not.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<CutCode>,
        /// Log text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// The operator cancelled an announcement.
    #[serde(rename = "next.cancelled")]
    NextCancelled {
        /// The `id` of the `next`.
        id: String,
    },
}

/// Share of one tool in a score, as a plugin reports it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PluginContribution {
    /// SHOULD be the id of a tool of the manifest.
    pub tool: String,
    /// Weighted share.
    pub value: f64,
}

/// Score of one scene, as a plugin reports it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PluginScore {
    /// The scene.
    pub scene_id: SceneId,
    /// 0 to 1.
    pub score: f64,
    /// Where the score comes from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contributions: Vec<PluginContribution>,
}

/// One observation a plugin reports.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PluginSignal {
    /// The plugin's own string.
    pub kind: String,
    /// What it is about.
    pub subject: SignalSubject,
    /// 0 to 1.
    pub value: f64,
    /// 0 to 1, 1 when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
}

/// One line from the plugin to Bridge. A `type` Bridge does not know is ignored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type")]
pub enum PluginMessage {
    /// Once, after `hello`.
    #[serde(rename = "ready")]
    Ready {
        /// [`DIRECTOR_PLUGIN_API`].
        api: u32,
    },
    /// What the board shows; replaces the one before.
    #[serde(rename = "status")]
    Status {
        /// Scores of scenes.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        scores: Vec<PluginScore>,
        /// Observations.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        signals: Vec<PluginSignal>,
    },
    /// Announces the next scene, or withdraws the announcement with `id: null`.
    #[serde(rename = "next", rename_all = "camelCase")]
    Next {
        /// New for each announcement, at most 64 characters.
        id: Option<String>,
        /// Required when `id` is not `null`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scene_id: Option<SceneId>,
        /// Time to the cut from now, 0 to 600000.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        in_ms: Option<u64>,
        /// Required when `id` is not `null`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<DecisionReason>,
    },
    /// Put a scene on Program.
    #[serde(rename = "cut", rename_all = "camelCase")]
    Cut {
        /// An available scene.
        scene_id: SceneId,
        /// The announcement this cut carries out.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next: Option<String>,
        /// Shown on the board and written to the log.
        reason: DecisionReason,
    },
}
