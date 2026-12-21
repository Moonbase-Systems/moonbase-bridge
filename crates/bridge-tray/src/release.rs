//! GitHub release model, asset selection, checksum files and the URL allow-list.

use serde::Deserialize;

/// One asset of a release.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Asset {
    /// File name.
    pub name: String,
    /// Size in bytes.
    #[serde(default)]
    pub size: u64,
    /// `uploaded` when complete.
    #[serde(default)]
    pub state: String,
    /// Download URL.
    #[serde(default)]
    pub browser_download_url: String,
    /// `sha256:<hex>`.
    #[serde(default)]
    pub digest: Option<String>,
}

/// Answer of `releases/latest`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Release {
    /// Tag, `v0.1.2`.
    pub tag_name: String,
    /// Draft release.
    #[serde(default)]
    pub draft: bool,
    /// Pre-release.
    #[serde(default)]
    pub prerelease: bool,
    /// Release page.
    #[serde(default)]
    pub html_url: String,
    /// Files.
    #[serde(default)]
    pub assets: Vec<Asset>,
}

/// The installer and its checksum file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupAsset {
    /// `moonbase-bridge-{v}-windows-{arch}-setup.exe`.
    pub name: String,
    /// Download URL of the installer.
    pub url: String,
    /// Exact size in bytes.
    pub size: u64,
    /// Download URL of `{name}.sha256`.
    pub checksum_url: String,
    /// SHA-256 from the asset's `digest`, when GitHub gave one.
    pub digest: Option<String>,
}

/// What a release offers for this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetPlan {
    /// Version without the `v`.
    pub version: String,
    /// Release page.
    pub release_url: String,
    /// The installer; `None` when the release has no usable one.
    pub setup: Option<SetupAsset>,
}

/// URL of the latest release, built from the repository URL.
pub fn latest_url() -> String {
    let repo = env!("CARGO_PKG_REPOSITORY").trim_end_matches('/');
    let path = repo.strip_prefix("https://github.com/").unwrap_or(repo);
    format!("https://api.github.com/repos/{path}/releases/latest")
}

/// Picks the installer for `arch` (`x64` or `arm64`) from a release.
pub fn plan(release: &Release, arch: &str) -> AssetPlan {
    let _ = arch;
    AssetPlan {
        version: release.tag_name.trim_start_matches('v').to_owned(),
        release_url: release.html_url.clone(),
        setup: None,
    }
}

/// Reads a `.sha256` file: one line `<64 hex>  <name>`; returns the lowercase hex.
pub fn parse_checksum(text: &str, name: &str) -> Option<String> {
    let _ = (text, name);
    None
}

/// Which URLs a download may touch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowList {
    /// Ports on 127.0.0.1 that may be reached over plain http (tests only).
    pub loopback_ports: Vec<u16>,
}

impl AllowList {
    /// The GitHub hosts over https.
    pub fn github() -> Self {
        Self {
            loopback_ports: Vec::new(),
        }
    }

    /// GitHub plus plain-http loopback on `ports`, for tests.
    pub fn with_loopback(ports: &[u16]) -> Self {
        Self {
            loopback_ports: ports.to_vec(),
        }
    }

    /// True when `url` may be requested.
    pub fn allows(&self, url: &str) -> bool {
        let _ = url;
        false
    }
}
