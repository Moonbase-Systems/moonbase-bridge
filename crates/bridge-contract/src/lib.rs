//! Contract between Moonbase Studio and Moonbase Bridge.
//!
//! Frames on the wire are JSON objects `{ "type", "id"?, "payload" }`. Studio sends
//! [`ClientFrame`]. Bridge sends [`ServerFrame`]. A command carries a [`RequestId`] and is
//! answered by exactly one `ack` or `error` with the same id. `ack` means the command was
//! accepted. The effect arrives later as an event, and Studio shows the state Bridge reports.
//!
//! The project document rides inside `session.load` and `project.update` as opaque JSON.
//! Bridge parses it with `bridge-project`. The schema does not describe the document.
//!
//! This crate does not open a socket, render, or touch the operating system. The rules for
//! the conversation are in `docs/contract.md`.

mod command;
mod device;
mod director;
mod error;
mod event;
mod frame;
mod hello;
mod hotkeys;
mod ids;
mod mixer;
mod plugin;
mod preview;
mod screen;
mod state;
mod version;

pub use command::{
    DevicesList, MediaAction, MediaControl, OverlayVoiceGain, OverlayVoiceStart, OverlayVoiceStop, ProgramSetScene,
    ProjectBlob, ProjectUpdate, SessionLoad,
};
pub use device::{Device, DeviceKind, VideoMode, WindowInfo};
pub use director::{
    DecisionReason, DirectorCancelNext, DirectorDecision, DirectorMode, DirectorModule, DirectorModulesChoose,
    DirectorModulesInstall, DirectorModulesStatePayload, DirectorNext, DirectorSetMode, DirectorStatePayload,
    ModuleError, ModuleNextVersion, ModuleNotice, ModuleState, ModuleVersion, ModuleVersions, NextVersionState,
    RuleContribution, SceneScore, Signal, SignalSubject, SignalSubjectType, director_module, director_reason,
    module_error, module_notice,
};
pub use error::{ErrorCode, ErrorPayload};
pub use event::{
    AssetList, AudioLevels, AudioSourceStats, AudioStats, CapturePath, ChannelLevel, DevicesChanged, EffectReduction,
    LevelReading, Measured, OverlayVoiceEnded, PreviewStats, RecordingStats, RuntimeStats, SourceError,
    SourceRecovered, SourceStats, VoiceEndReason, WindowsListed, capture_path_reason, source_error_code,
};
pub use frame::{
    CLIENT_COMMANDS, CLOSE_CONTRACT_MISMATCH, ClientFrame, ClientFrameError, Empty, MAX_FRAME_BYTES, RawFrame,
    ServerFrame, parse_client_frame,
};
pub use hello::{
    AdapterInfo, BridgeHello, Capabilities, ClientHello, ClientInfo, DevicePlatform, EncoderInfo, FEATURE_ASSET_UPLOAD,
    FEATURE_AUDIO_MIX, FEATURE_AUDIO_MONITOR, FEATURE_BENCHMARK, FEATURE_BROWSER_AUDIO, FEATURE_BROWSER_SOURCE,
    FEATURE_CAMERA_CAPTURE, FEATURE_DIRECTOR, FEATURE_DIRECTOR_MODULES, FEATURE_DIRECTOR_PLUGINS,
    FEATURE_GLOBAL_HOTKEYS, FEATURE_MEDIA_CONTROL, FEATURE_MIXER_CONTROL, FEATURE_OVERLAY_SOUNDS,
    FEATURE_PROGRAM_PREVIEW, FEATURE_RECORDING, FEATURE_RECORDING_OPEN_FOLDER, FEATURE_SCENE_PREVIEW,
    FEATURE_SCENE_TRANSITIONS, FEATURE_SCREEN_CAPTURE, FEATURE_SCREEN_PICK, FEATURE_SIMULATED_STUDIO,
    FEATURE_SOURCE_PREVIEW, FEATURE_SOURCE_STILL, FEATURE_SYSTEM_AUDIO, FEATURE_VISUAL_AUDIO, FEATURE_WINDOW_CAPTURE,
    HealthResponse, RendererInfo,
};
pub use hotkeys::{HotkeyBinding, HotkeyBindingState, HotkeyKeys, HotkeyModifier, HotkeysSet, HotkeysStatePayload};
pub use ids::{DeviceId, RequestId, SceneId, SourceId};
pub use mixer::{MixerSet, MixerTarget};
pub use plugin::{
    CutCode, DIRECTOR_PLUGIN_API, DirectorPlugin, DirectorPluginsStatePayload, HostBridge, HostMedia, HostMessage,
    HostPlugin, PluginAudio, PluginContribution, PluginError, PluginField, PluginFrames, PluginInputs, PluginManifest,
    PluginMessage, PluginRun, PluginScore, PluginSelectOption, PluginSignal, PluginSignalText, PluginStage,
    PluginState, PluginText, PluginTool, SelectedPlugin, StageCameraInfo, StageMicrophone, StagePerson, StageProject,
    StageSceneInfo, StageShot, StateCause, plugin_error,
};
pub use preview::PreviewSetScene;
pub use screen::{ScreenPick, ScreenPickOutcome, ScreenPickTarget, ScreenPickedPayload};
pub use state::{
    BenchmarkKind, BenchmarkProgress, BenchmarkResult, BenchmarkState, BenchmarkStatePayload, EncoderSpeed, MediaFilm,
    MediaFilmState, MediaStatePayload, MonitorState, MonitorStatePayload, RecordingState, RecordingStatePayload,
    RtmpState, RtmpStatePayload, SessionState, SessionStatePayload, SpeedSample,
};
pub use version::{CONTRACT_VERSION, Version};
