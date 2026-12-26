//! The director: automatic scene choice. Added in 1.15.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::ids::SceneId;

/// Who picks the Program scene.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DirectorMode {
    /// The director picks the scene.
    Auto,
    /// The operator picks the scene.
    Manual,
}

/// Body of `director.setMode`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DirectorSetMode {
    /// The mode to switch to.
    pub mode: DirectorMode,
}

/// What a signal is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SignalSubjectType {
    /// A person of the studio.
    Person,
    /// A camera of the studio.
    Camera,
}

/// The thing a signal describes.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SignalSubject {
    /// Kind of subject.
    #[serde(rename = "type")]
    pub subject_type: SignalSubjectType,
    /// Person or studio camera id from the document.
    pub id: String,
}

/// One observation of one analysis. The common format of every analysis.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Signal {
    /// `speaking`, `audio_level`, `occluded`, `face_visible`.
    pub kind: String,
    /// What it is about.
    pub subject: SignalSubject,
    /// 0..1.
    pub value: f64,
    /// 0..1.
    pub confidence: f64,
    /// RFC 3339: the moment the signal describes.
    pub at: String,
    /// How long after `at` the signal counts.
    pub ttl_ms: u64,
    /// Id of the analysis that made it, for example `speaker`.
    pub source: String,
}

/// Why the director chose a scene.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DecisionReason {
    /// Stable string, see [`director_reason`]. Studio builds the text.
    pub code: String,
    /// The speaker, when the scene shows exactly one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person_id: Option<String>,
    /// The camera that shows the speaker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_id: Option<String>,
}

/// The scene on Program and why it is there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DirectorDecision {
    /// The scene on Program.
    pub scene_id: SceneId,
    /// RFC 3339: when it was chosen (or when manual mode began).
    pub at: String,
    /// Why.
    pub reason: DecisionReason,
}

/// Body of `director.cancelNext`. Added in 1.27.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DirectorCancelNext {
    /// The `id` of the announcement (`director.state.next.id`).
    pub id: String,
}

/// The scene the plugin announced it will cut to. Added in 1.27.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DirectorNext {
    /// The plugin's id of the announcement, for `director.cancelNext`.
    pub id: String,
    /// The scene.
    pub scene_id: SceneId,
    /// RFC 3339: the announced time of the cut, `null` without one.
    pub at: Option<String>,
    /// Why.
    pub reason: DecisionReason,
}

/// Share of one rule in a score.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RuleContribution {
    /// The `tool` of the plugin (1.27). Before that a rule of Bridge.
    pub rule: String,
    /// Weighted share of the score, as the plugin reports it. May be negative.
    pub value: f64,
}

/// Score of one scene.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SceneScore {
    /// The scene.
    pub scene_id: SceneId,
    /// 0..1.
    pub score: f64,
    /// Where the score comes from.
    pub contributions: Vec<RuleContribution>,
}

/// Body of `director.state`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DirectorStatePayload {
    /// Who picks the Program scene.
    pub mode: DirectorMode,
    /// The director stopped after an internal failure. The mode is `manual` and stays so, and
    /// `decision` is `null`.
    #[serde(default)]
    pub failed: bool,
    /// `auto`, but the director does not switch: the operator put a scene on Program that the
    /// director does not evaluate. `director.setMode { auto }` resumes it. `false` in `manual`.
    /// Added in 1.17.
    #[serde(default)]
    pub paused: bool,
    /// `null` when there is no Program scene.
    pub decision: Option<DirectorDecision>,
    /// Signals that have not expired.
    pub signals: Vec<Signal>,
    /// Scores of the available scenes, in document order, in both modes.
    pub scores: Vec<SceneScore>,
    /// Id of the running plugin. Added in 1.27.
    #[serde(default)]
    pub plugin: Option<String>,
    /// The announced next scene. Added in 1.27.
    #[serde(default)]
    pub next: Option<DirectorNext>,
}

/// Body of `director.modules.install`. Added in 1.16.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DirectorModulesInstall {
    /// Package id, see [`director_module`].
    pub id: String,
}

/// Body of `director.modules.choose`. Added in 1.24.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DirectorModulesChoose {
    /// Id of a package with `versions`, see [`director_module`].
    pub id: String,
    /// One of `versions.offered`, or `null` for automatic updates.
    pub version: Option<String>,
}

/// Where a package is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModuleState {
    /// Not on this machine.
    Missing,
    /// Bridge downloads and checks it.
    Downloading,
    /// Installed and checked.
    Ready,
    /// The last install, or loading it, failed. `error` says why.
    Failed,
}

/// Why a package failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModuleError {
    /// Stable string, see [`module_error`]. Studio builds the text.
    pub code: String,
    /// Log text. Not shown to the operator as-is.
    pub message: String,
}

/// One downloadable analysis package.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DirectorModule {
    /// Package id, for example `face`.
    pub id: String,
    /// Version of the package Bridge installs.
    pub version: String,
    /// Where it is.
    pub state: ModuleState,
    /// 0..1 while `downloading`, otherwise absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<f64>,
    /// Bytes Bridge downloads for it.
    pub size_bytes: u64,
    /// Set when `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ModuleError>,
    /// `Signal.kind` values the package sends in this Bridge now. Empty until it runs.
    pub signals: Vec<String>,
    /// The versions to choose from. Only for a package that has several. Added in 1.24.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub versions: Option<ModuleVersions>,
}

/// The versions of a package, and how Bridge moves between them. Added in 1.24.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModuleVersions {
    /// The version the operator chose, which turns updates off. `null`: Bridge updates by itself.
    pub chosen: Option<String>,
    /// What `director.modules.choose` takes, newest first. Never empty.
    pub offered: Vec<ModuleVersion>,
    /// The version Bridge moves to, while the package goes on with the one in `version`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<ModuleNextVersion>,
    /// Why Bridge uses another version than the operator or an update asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<ModuleNotice>,
}

/// One version of a package. Added in 1.24.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModuleVersion {
    /// Its name, for example `158.0.7`.
    pub version: String,
    /// Bytes Bridge downloads for it.
    pub size_bytes: u64,
    /// Its files are on this machine.
    pub installed: bool,
}

/// Where the next version of a package is. Added in 1.24.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum NextVersionState {
    /// Bridge downloads and checks it.
    Downloading,
    /// It is here. Bridge tries it and changes to it when nothing is streamed or recorded.
    Waiting,
    /// The download failed. `error` says why. Bridge tries again later.
    Failed,
}

/// The version a package moves to. Added in 1.24.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModuleNextVersion {
    /// Its name.
    pub version: String,
    /// Where it is.
    pub state: NextVersionState,
    /// 0..1 while `downloading`, otherwise absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<f64>,
    /// Set when `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ModuleError>,
}

/// Something the operator should know about a version. Added in 1.24.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModuleNotice {
    /// Stable string, see [`module_notice`]. Studio builds the text.
    pub code: String,
    /// The version it is about.
    pub version: String,
}

/// Body of `director.modules.state`. Added in 1.16.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DirectorModulesStatePayload {
    /// Every package this Bridge offers, in a fixed order.
    pub modules: Vec<DirectorModule>,
}

/// `DirectorModule.id` values.
pub mod director_module {
    /// Face detection: ONNX Runtime and the `UltraFace` model.
    pub const FACE: &str = "face";
    /// The engine of `browser` sources on Linux. While it is `ready`, pages draw, and the
    /// `browser_source` feature is in `bridge.hello` of every connection that opens. Added in 1.23.
    pub const BROWSER: &str = "browser";
}

/// `ModuleError.code` values.
pub mod module_error {
    /// The download did not connect, timed out, or the server answered with an error.
    pub const NETWORK: &str = "network";
    /// A file does not match its pinned SHA-256 or size.
    pub const CHECKSUM_MISMATCH: &str = "checksum_mismatch";
    /// Bridge could not write the files.
    pub const DISK: &str = "disk";
    /// The archive does not hold the expected file.
    pub const ARCHIVE: &str = "archive";
    /// The library or the model does not load.
    pub const LOAD_FAILED: &str = "load_failed";
    /// The model stopped working while it ran.
    pub const MODEL_FAILED: &str = "model_failed";
    /// A fault in Bridge itself.
    pub const INTERNAL: &str = "internal";
}

/// `ModuleNotice.code` values. Added in 1.24.
pub mod module_notice {
    /// The version is not offered any more, for example because of a security fault. Bridge moves to
    /// another one.
    pub const WITHDRAWN: &str = "withdrawn";
    /// The version did not start on this machine. Bridge stays with the one before it.
    pub const DID_NOT_START: &str = "did_not_start";
}

/// `DecisionReason.code` values.
pub mod director_reason {
    /// The scene shows who speaks.
    pub const SPEAKER: &str = "speaker";
    /// Nobody speaks.
    pub const SILENCE_WIDE: &str = "silence_wide";
    /// The operator chose: in manual mode, or a pick with `keepAuto` in auto (1.17).
    pub const OPERATOR: &str = "operator";
    /// Someone speaks, but no evaluated scene shows them.
    pub const SCORE: &str = "score";
    /// The director left a scene because a camera of it is covered. `cameraId` names the camera.
    pub const CAMERA_OCCLUDED: &str = "camera_occluded";
    /// The director left a scene because a close or medium camera of it sees no face. `cameraId`
    /// names the camera. Added in 1.16.
    pub const FACE_MISSING: &str = "face_missing";
}

/// `Signal.kind` values sent today.
pub mod signal_kind {
    /// 1 when the person speaks, otherwise 0.
    pub const SPEAKING: &str = "speaking";
    /// Level of the person's loudest microphone, 0..1.
    pub const AUDIO_LEVEL: &str = "audio_level";
    /// 1 when the lens of the camera is covered, otherwise 0. Added with the occlusion analysis.
    pub const OCCLUDED: &str = "occluded";
    /// 1 when a face is in the picture of the camera, otherwise 0. Sent by the package `face`.
    /// Added in 1.16.
    pub const FACE_VISIBLE: &str = "face_visible";
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{ClientFrame, ErrorCode, ProgramSetScene, ServerFrame, parse_client_frame};

    #[test]
    fn director_state_without_failed_reads_as_not_failed() {
        let payload: DirectorStatePayload =
            serde_json::from_value(json!({ "mode": "auto", "decision": null, "signals": [], "scores": [] }))
                .expect("parses");
        assert!(!payload.failed);
    }

    #[test]
    fn director_state_without_paused_reads_as_not_paused() {
        let payload: DirectorStatePayload =
            serde_json::from_value(json!({ "mode": "auto", "decision": null, "signals": [], "scores": [] }))
                .expect("parses");
        assert!(!payload.paused);
    }

    #[test]
    fn set_scene_without_keep_auto_reads_as_false_and_omits_it() {
        let raw = br#"{"type":"program.setScene","id":"c-1","payload":{"sceneId":"scene-1"}}"#;
        let ClientFrame::ProgramSetScene { payload, .. } = parse_client_frame(raw).expect("parses") else {
            panic!("not a program.setScene");
        };
        assert!(!payload.keep_auto);
        let value = serde_json::to_value(&payload).expect("serializes");
        assert!(!value.as_object().expect("object").contains_key("keepAuto"));
        let kept = ProgramSetScene {
            keep_auto: true,
            ..payload
        };
        assert_eq!(serde_json::to_value(&kept).expect("serializes")["keepAuto"], true);
    }

    #[test]
    fn decision_null_round_trips() {
        let frame = ServerFrame::DirectorState {
            payload: DirectorStatePayload {
                mode: DirectorMode::Manual,
                failed: true,
                paused: false,
                decision: None,
                signals: Vec::new(),
                scores: Vec::new(),
                plugin: None,
                next: None,
            },
        };
        let value = serde_json::to_value(&frame).expect("serializes");
        assert_eq!(value["payload"]["decision"], serde_json::Value::Null);
        assert!(value["payload"].as_object().expect("object").contains_key("decision"));
        let back: ServerFrame = serde_json::from_value(value).expect("parses");
        assert_eq!(back, frame);
    }

    #[test]
    fn set_mode_rejects_an_unknown_mode() {
        let raw = br#"{"type":"director.setMode","id":"c-1","payload":{"mode":"auto_pilot"}}"#;
        let error = parse_client_frame(raw).expect_err("unknown mode");
        assert_eq!(error.code(), ErrorCode::InvalidPayload);
        let ok =
            parse_client_frame(br#"{"type":"director.setMode","id":"c-1","payload":{"mode":"auto"}}"#).expect("parses");
        assert!(matches!(ok, ClientFrame::DirectorSetMode { .. }));
    }

    #[test]
    fn director_pause_parses_with_an_empty_payload() {
        let frame = parse_client_frame(br#"{"type":"director.pause","id":"c-13","payload":{}}"#).expect("parses");
        assert!(matches!(frame, ClientFrame::DirectorPause { .. }));
    }

    #[test]
    fn modules_state_omits_progress_and_error_when_absent() {
        let module = DirectorModule {
            id: "face".to_owned(),
            version: "1.0.0".to_owned(),
            state: ModuleState::Ready,
            progress: None,
            size_bytes: 10,
            error: None,
            signals: Vec::new(),
            versions: None,
        };
        let value = serde_json::to_value(&module).expect("serializes");
        assert!(value.get("progress").is_none());
        assert!(value.get("error").is_none());
        assert!(value.get("versions").is_none());
        assert_eq!(value["state"], "ready");
        assert_eq!(value["sizeBytes"], 10);
    }

    #[test]
    fn install_needs_an_id() {
        let error =
            parse_client_frame(br#"{"type":"director.modules.install","id":"c-1","payload":{}}"#).expect_err("no id");
        assert_eq!(error.code(), ErrorCode::InvalidPayload);
    }

    #[test]
    fn an_unknown_module_state_is_refused() {
        let parsed = serde_json::from_value::<DirectorModule>(
            json!({ "id": "face", "version": "1", "state": "paused", "sizeBytes": 1, "signals": [] }),
        );
        assert!(parsed.is_err());
    }
}
