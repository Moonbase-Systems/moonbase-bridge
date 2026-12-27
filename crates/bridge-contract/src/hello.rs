//! Handshake payloads and the `GET /health` body.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::version::Version;

/// Where device enumeration comes from on this Bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DevicePlatform {
    /// Windows Media Foundation.
    MediaFoundation,
    /// Linux Video4Linux2.
    V4l2,
    /// This build has no device backend.
    None,
}

/// An encoder the process can use.
///
/// Bridge lists an encoder only after a test encode with it succeeded on this machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct EncoderInfo {
    /// Stable id, for example `libx264` or `h264_nvenc`.
    pub id: String,
    /// Name shown to the operator.
    pub name: String,
    /// `true` when the encoder runs on dedicated hardware.
    pub hardware: bool,
}

/// `capabilities.features` value: `GET /program.mjpeg` serves the Program Output. Added in 1.4.
pub const FEATURE_PROGRAM_PREVIEW: &str = "program_preview";
/// `capabilities.features` value: `PUT /assets/{sha256}` and `POST /assets/missing` accept
/// project files. Added in 1.4.
pub const FEATURE_ASSET_UPLOAD: &str = "asset_upload";
/// `capabilities.features` value: a `screen` source with `captureTarget: display` draws. Added in 1.5.
pub const FEATURE_SCREEN_CAPTURE: &str = "screen_capture";
/// `capabilities.features` value: `windows.list` answers, and a `screen` source with
/// `captureTarget: window` draws. Added in 1.5.
pub const FEATURE_WINDOW_CAPTURE: &str = "window_capture";
/// `capabilities.features` value: a `camera` source draws. Added in 1.5.
pub const FEATURE_CAMERA_CAPTURE: &str = "camera_capture";
/// `capabilities.features` value: `GET /sources/{sourceId}.mjpeg` serves one source. Added in 1.5.
pub const FEATURE_SOURCE_PREVIEW: &str = "source_preview";
/// `capabilities.features` value: the program carries Bridge's mix and `audio.levels` is sent. Added in 1.6.
pub const FEATURE_AUDIO_MIX: &str = "audio_mix";
/// `capabilities.features` value: Bridge plays the monitor output. Added in 1.6.
pub const FEATURE_AUDIO_MONITOR: &str = "audio_monitor";
/// `capabilities.features` value: an `audio` source with `deviceId: "system"` plays. Added in 1.6.
pub const FEATURE_SYSTEM_AUDIO: &str = "system_audio";
/// `capabilities.features` value: `overlay.voice.*` commands play overlay sounds. Added in 1.6.
pub const FEATURE_OVERLAY_SOUNDS: &str = "overlay_sounds";
/// `capabilities.features` value: a Program change to a scene whose default transition is a
/// `fade` fades in. Added in 1.8.
pub const FEATURE_SCENE_TRANSITIONS: &str = "scene_transitions";

/// `capabilities.features` value: `recording.start` and `recording.stop` write Program to a file
/// in Bridge's folder, and `recording.state` is sent. Added in 1.9.
pub const FEATURE_RECORDING: &str = "recording";

/// `capabilities.features` value: `recording.openFolder` opens the recording folder in the file
/// manager. Sent only with `recording`, and only where Bridge can open a folder. Added in 1.13.
pub const FEATURE_RECORDING_OPEN_FOLDER: &str = "recording_open_folder";

/// `capabilities.features` value: `benchmark.start` and `benchmark.cancel` measure the renderer
/// and each encoder, and `benchmark.state` is sent. Added in 1.10.
pub const FEATURE_BENCHMARK: &str = "benchmark";

/// `capabilities.features` value: a mixer channel may list a `video` source, or an `animation`
/// source that is a video file, and Bridge plays its sound with its picture. The sound plays while
/// a visible element of the Program scene shows the source. Added in 1.11.
pub const FEATURE_VISUAL_AUDIO: &str = "visual_audio";

/// `capabilities.features` value: `media.control` plays, pauses, stops and restarts the film of an
/// `animation` source, and `media.state` is sent. Needs a renderer, the asset store and `ffmpeg`,
/// not the mix. Added in 1.12.
pub const FEATURE_MEDIA_CONTROL: &str = "media_control";

/// `capabilities.features` value: a `browser` source shows its page on Program. Bridge advertises it
/// with a renderer and the `WebView2` runtime of Windows. Without it a browser source is reported as
/// `unsupported`. Its sound is [`FEATURE_BROWSER_AUDIO`]. Added in 1.14.
pub const FEATURE_BROWSER_SOURCE: &str = "browser_source";

/// `capabilities.features` value: a mixer channel may list a `browser` source, and Bridge plays the sound
/// of its page. It plays while a visible element of the Program scene shows the source, as with
/// [`FEATURE_VISUAL_AUDIO`]. Sent only with `browser_source` and `audio_mix`, and only on Linux: the
/// engine of Windows hands no sound over, and its pages are silent. Added in 1.25.
pub const FEATURE_BROWSER_AUDIO: &str = "browser_audio";

/// `capabilities.features` value: `director.setMode` works and `director.state` is sent. The
/// director picks the Program scene from the microphone levels. Sent only with `audio_mix`.
/// Added in 1.15.
pub const FEATURE_DIRECTOR: &str = "director";

/// `capabilities.features` value: director plugins run. `director.plugins.state` is sent,
/// `director.plugins.rescan`, `.restart`, `.openFolder` and `director.cancelNext` work, and
/// `director.state` carries `plugin` and `next`. Added in 1.27.
pub const FEATURE_DIRECTOR_PLUGINS: &str = "director_plugins";

/// `capabilities.features` value: Bridge runs with `--simulate-studio`, and `devices.changed`
/// lists cameras and microphones that play files (their ids start with `sim:`). Added in 1.27.
pub const FEATURE_SIMULATED_STUDIO: &str = "simulated_studio";

/// `capabilities.features` value: `director.modules.install` works and `director.modules.state`
/// is sent. Bridge downloads analysis packages for the director. Added in 1.16.
pub const FEATURE_DIRECTOR_MODULES: &str = "director_modules";

/// `capabilities.features` value: `hotkeys.set` works and `hotkeys.state` is sent. Bridge switches
/// Program on a key pressed in any program. Windows only. Added in 1.19.
pub const FEATURE_GLOBAL_HOTKEYS: &str = "global_hotkeys";

/// `capabilities.features` value: `preview.setScene` works and `GET /preview.mjpeg` shows the
/// chosen scene. Added in 1.20.
pub const FEATURE_SCENE_PREVIEW: &str = "scene_preview";

/// `capabilities.features` value: `mixer.set` changes a strip of the mix without a document
/// revision. Sent only with `audio_mix`. Added in 1.21.
pub const FEATURE_MIXER_CONTROL: &str = "mixer_control";

/// `capabilities.features` value: `GET /sources/{sourceId}.jpg` serves one square picture of a
/// source. Sent with `source_preview`. Added in 1.21.
pub const FEATURE_SOURCE_STILL: &str = "source_still";

/// `capabilities.features` value: `screen.pick` opens the system's own dialog for a screen or a
/// window, and Bridge captures what was picked. Linux with a screen cast portal. Added in 1.22.
pub const FEATURE_SCREEN_PICK: &str = "screen_pick";

/// A GPU adapter Bridge can render with. Added in 1.5.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AdapterInfo {
    /// Adapter name as the driver reports it.
    pub name: String,
    /// Graphics API, for example `dx12` or `vulkan`.
    pub backend: String,
    /// `true` for a software adapter.
    pub software: bool,
    /// `true` for the adapter that draws the Program Output.
    pub selected: bool,
}

/// The GPU adapter that draws the Program Output. Added in 1.4.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RendererInfo {
    /// Adapter name as the driver reports it, for example `NVIDIA GeForce RTX 3060`.
    pub adapter: String,
    /// Graphics API, for example `dx12` or `vulkan`.
    pub backend: String,
    /// `true` for a software adapter (WARP, lavapipe). It may not keep up with the frame rate.
    pub software: bool,
    /// Adapters Bridge sees, the selected one included. `--gpu` picks another. Added in 1.5.
    ///
    /// Absent from a 1.4 Bridge, which reads as an empty list.
    #[serde(default)]
    pub adapters: Vec<AdapterInfo>,
}

/// What this Bridge build can do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    /// Device backend compiled into this process.
    pub device_platform: DevicePlatform,
    /// H.264 encoders that work on this machine, most preferred first. Filled from 1.2.
    ///
    /// Empty when `ffmpeg` is missing. Then `stream.start` answers `not_supported`.
    pub encoders: Vec<EncoderInfo>,
    /// Feature flags added in a minor version, for example `program_preview`.
    pub features: Vec<String>,
    /// `formatVersion` values of the project file this Bridge reads. Added in 1.1.
    ///
    /// Studio checks its document against the list before `session.load`. Absent from a
    /// 1.0 Bridge, which reads as an empty list.
    #[serde(default)]
    pub project_format_versions: Vec<u32>,
    /// Adapter that draws the Program Output. Added in 1.4.
    ///
    /// `null` when Bridge has no renderer: then `stream.start` answers `not_supported` with
    /// `details.reason = "render_unavailable"`. Absent from a 1.3 Bridge, which reads as `null`.
    #[serde(default)]
    pub renderer: Option<RendererInfo>,
    /// Types of `element.effects[]` that Program Output draws, for example `chroma-key`.
    /// Added in 1.26.
    ///
    /// Empty when Bridge has no renderer. A Bridge before 1.26 omits it and draws `blur` and
    /// `mask` (alpha, not inverted) only.
    #[serde(default)]
    pub effects: Vec<String>,
}

/// First frame Bridge sends after the socket opens. It has no request id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BridgeHello {
    /// Contract version this process speaks.
    pub contract: Version,
    /// Package version of the Bridge executable (`CARGO_PKG_VERSION`).
    pub bridge_version: String,
    /// `std::env::consts::OS`, for example `windows` or `linux`.
    pub os: String,
    /// `std::env::consts::ARCH`, for example `x86_64` or `aarch64`.
    pub arch: String,
    /// Device backend, encoders, and feature flags.
    pub capabilities: Capabilities,
}

/// Studio, as it introduces itself in `hello`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ClientInfo {
    /// Client name. Studio sends `studio`.
    pub name: String,
    /// Client package version.
    pub version: String,
}

/// Body of the `hello` command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ClientHello {
    /// Contract version Studio speaks.
    pub contract: Version,
    /// Who is connecting.
    pub client: ClientInfo,
}

/// Body of `GET /health`.
///
/// Same identity fields as [`BridgeHello`], without capabilities. The HTTP server is stage 2.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HealthResponse {
    /// Contract version this process speaks.
    pub contract: Version,
    /// Package version of the Bridge executable.
    pub bridge_version: String,
    /// `std::env::consts::OS`.
    pub os: String,
    /// `std::env::consts::ARCH`.
    pub arch: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::version::Version;

    #[test]
    fn capabilities_without_renderer_read_as_none() {
        let value = serde_json::json!({
            "devicePlatform": "none",
            "encoders": [],
            "features": [],
            "projectFormatVersions": [4],
        });
        let capabilities: Capabilities = serde_json::from_value(value).expect("1.3 capabilities");
        assert_eq!(capabilities.renderer, None);
    }

    #[test]
    fn health_fields_are_camel_case() {
        let health = HealthResponse {
            contract: Version { major: 0, minor: 1 },
            bridge_version: "0.1.0".to_owned(),
            os: "linux".to_owned(),
            arch: "x86_64".to_owned(),
        };
        let value = serde_json::to_value(health).expect("health");
        assert_eq!(value["bridgeVersion"], "0.1.0");
        assert!(value.get("bridge_version").is_none());
    }
}
