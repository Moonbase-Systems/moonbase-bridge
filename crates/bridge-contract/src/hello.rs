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
