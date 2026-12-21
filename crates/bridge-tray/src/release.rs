//! GitHub release model, asset selection, checksum files and the URL allow-list.

use serde::Deserialize;

use crate::version;

/// Largest installer accepted, in bytes.
pub const MAX_SETUP_BYTES: u64 = 256 * 1024 * 1024;
/// Largest `.sha256` file accepted, in bytes.
pub const MAX_CHECKSUM_BYTES: u64 = 1024;
/// Largest release JSON accepted, in bytes.
pub const MAX_JSON_BYTES: u64 = 1024 * 1024;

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

/// `Owner/name` of the repository, from `CARGO_PKG_REPOSITORY`.
pub fn repo_path() -> &'static str {
    let repo = env!("CARGO_PKG_REPOSITORY").trim_end_matches('/');
    repo.strip_prefix("https://github.com/").unwrap_or(repo)
}

/// URL of the latest release, built from the repository URL.
pub fn latest_url() -> String {
    format!("https://api.github.com/repos/{}/releases/latest", repo_path())
}

fn release_page_fallback() -> String {
    format!("https://github.com/{}/releases/latest", repo_path())
}

/// Maps `std::env::consts::ARCH` to the arch of the asset names.
pub fn asset_arch(rust_arch: &str) -> Option<&'static str> {
    match rust_arch {
        "x86_64" => Some("x64"),
        "aarch64" => Some("arm64"),
        _ => None,
    }
}

fn is_hex64(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `Ok(None)` without a digest, `Ok(Some(hex))` for `sha256:<64 hex>`, `Err` for a damaged one.
fn digest_hex(digest: Option<&str>) -> Result<Option<String>, ()> {
    let Some(digest) = digest else {
        return Ok(None);
    };
    match digest.strip_prefix("sha256:") {
        Some(hex) if is_hex64(hex) => Ok(Some(hex.to_ascii_lowercase())),
        Some(_) => Err(()),
        // Another algorithm: not used, the checksum file decides.
        None => Ok(None),
    }
}

fn usable<'a>(release: &'a Release, name: &str) -> Option<&'a Asset> {
    release
        .assets
        .iter()
        .find(|a| a.name == name && a.state == "uploaded" && !a.browser_download_url.is_empty())
}

/// Picks the installer for `arch` (`x64` or `arm64`) from a release.
pub fn plan(release: &Release, arch: &str) -> AssetPlan {
    let version = release
        .tag_name
        .strip_prefix('v')
        .unwrap_or(&release.tag_name)
        .to_owned();
    let release_url = if AllowList::github().allows(&release.html_url) {
        release.html_url.clone()
    } else {
        release_page_fallback()
    };
    AssetPlan {
        setup: setup_asset(release, &version, arch),
        version,
        release_url,
    }
}

fn setup_asset(release: &Release, version: &str, arch: &str) -> Option<SetupAsset> {
    if release.draft || release.prerelease || !matches!(arch, "x64" | "arm64") {
        return None;
    }
    let parsed = version::parse(&release.tag_name, true)?;
    if !parsed.pre.is_empty() || release.tag_name.contains('+') {
        return None;
    }
    let name = format!("moonbase-bridge-{version}-windows-{arch}-setup.exe");
    let setup = usable(release, &name)?;
    let checksum = usable(release, &format!("{name}.sha256"))?;
    if setup.size == 0 || setup.size > MAX_SETUP_BYTES {
        return None;
    }
    let digest = digest_hex(setup.digest.as_deref()).ok()?;
    Some(SetupAsset {
        name,
        url: setup.browser_download_url.clone(),
        size: setup.size,
        checksum_url: checksum.browser_download_url.clone(),
        digest,
    })
}

/// Reads a `.sha256` file: one line `<64 hex>  <name>`; returns the lowercase hex.
///
/// Accepts `hex  name`, `hex *name`, a final `\n` or `\r\n`, at most 1 KiB; the name must match.
pub fn parse_checksum(text: &str, name: &str) -> Option<String> {
    if text.len() as u64 > MAX_CHECKSUM_BYTES {
        return None;
    }
    let line = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    if line.contains(['\n', '\r']) || line.len() < 64 || !line.is_char_boundary(64) {
        return None;
    }
    let (hex, rest) = line.split_at(64);
    if !is_hex64(hex) {
        return None;
    }
    let file = rest.strip_prefix("  ").or_else(|| rest.strip_prefix(" *"))?;
    (file == name).then(|| hex.to_ascii_lowercase())
}

/// The parts of an absolute URL, after the checks every user of it needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UrlParts<'a> {
    pub(crate) scheme: &'a str,
    /// Lowercase host; IPv6 keeps its brackets.
    pub(crate) host: String,
    pub(crate) port: Option<u16>,
    /// `scheme://authority`.
    pub(crate) origin: &'a str,
    /// Path without query and fragment; at least `/`.
    pub(crate) path: &'a str,
}

/// Splits `url`; `None` for anything with user info, control characters, spaces, backslashes,
/// non-ASCII bytes, an empty host or a bad port.
pub(crate) fn parse_url(url: &str) -> Option<UrlParts<'_>> {
    if !url.bytes().all(|b| b.is_ascii_graphic()) || url.contains('\\') {
        return None;
    }
    let (scheme, rest) = url.split_once("://")?;
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port) = if authority.starts_with('[') {
        let close = authority.find(']')?;
        let host = &authority[..=close];
        let after = &authority[close + 1..];
        let port = match after {
            "" => None,
            _ => Some(after.strip_prefix(':')?.parse::<u16>().ok()?),
        };
        (host, port)
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        (host, Some(port.parse::<u16>().ok()?))
    } else {
        (authority, None)
    };
    if host.is_empty() || (!host.starts_with('[') && host.contains(['[', ']', ':'])) {
        return None;
    }
    let path_end = tail.find(['?', '#']).unwrap_or(tail.len());
    let path = &tail[..path_end];
    Some(UrlParts {
        scheme,
        host: host.to_ascii_lowercase(),
        port,
        origin: &url[..scheme.len() + 3 + authority.len()],
        path: if path.is_empty() { "/" } else { path },
    })
}

/// True when `path` starts with `prefix` and has no way to climb out of it.
fn path_under(path: &str, prefix: &str) -> bool {
    if !path.starts_with(prefix) {
        return false;
    }
    let lower = path.to_ascii_lowercase();
    if ["%2e", "%2f", "%5c", "%00"].iter().any(|bad| lower.contains(bad)) {
        return false;
    }
    !path.split('/').any(|segment| segment == ".." || segment == ".")
}

const HOST_API: &str = "api.github.com";
const HOST_GITHUB: &str = "github.com";
const HOSTS_CDN: [&str; 2] = ["release-assets.githubusercontent.com", "objects.githubusercontent.com"];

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

    fn loopback(&self, parts: &UrlParts<'_>) -> bool {
        parts.scheme == "http"
            && parts.host == "127.0.0.1"
            && parts.port.is_some_and(|p| self.loopback_ports.contains(&p))
    }

    /// True when `url` may be requested: https, default port, no user info, an allowed host, and
    /// for GitHub's own hosts a path inside this repository.
    pub fn allows(&self, url: &str) -> bool {
        let Some(parts) = parse_url(url) else {
            return false;
        };
        if self.loopback(&parts) {
            return true;
        }
        if parts.scheme != "https" || parts.port.is_some() {
            return false;
        }
        let repo = repo_path();
        match parts.host.as_str() {
            HOST_API => path_under(parts.path, &format!("/repos/{repo}/")),
            HOST_GITHUB => path_under(parts.path, &format!("/{repo}/releases/")),
            host => HOSTS_CDN.contains(&host),
        }
    }

    /// True when `url` may be the first URL of a download: an asset of this repository's
    /// releases (the CDN hosts only appear as redirect targets).
    pub fn allows_download(&self, url: &str) -> bool {
        let Some(parts) = parse_url(url) else {
            return false;
        };
        if self.loopback(&parts) {
            return true;
        }
        parts.scheme == "https"
            && parts.port.is_none()
            && parts.host == HOST_GITHUB
            && path_under(parts.path, &format!("/{}/releases/download/", repo_path()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    const REAL: &str = include_str!("../tests/fixtures/release-0.1.1.json");
    const SETUP: &str = "moonbase-bridge-0.1.1-windows-x64-setup.exe";
    const HEX: &str = "7da0575f03d79c46579434d3b799c20408d878c688b2887f4e26ca0d2147d479";

    fn real() -> Release {
        serde_json::from_str(REAL).expect("fixture parses")
    }

    #[test]
    fn latest_url_is_pinned() {
        assert_eq!(
            latest_url(),
            "https://api.github.com/repos/Moonbase-Systems/moonbase-bridge/releases/latest"
        );
    }

    #[test]
    fn plan_for_the_real_release() {
        let plan = plan(&real(), "x64");
        let setup = plan.setup.expect("setup found");
        assert_eq!(plan.version, "0.1.1");
        assert_eq!(
            plan.release_url,
            "https://github.com/Moonbase-Systems/moonbase-bridge/releases/tag/v0.1.1"
        );
        assert_eq!(setup.name, SETUP);
        assert_eq!(setup.size, 52_332_605);
        assert_eq!(setup.digest.as_deref(), Some(HEX));
        assert_eq!(
            setup.url,
            format!("https://github.com/Moonbase-Systems/moonbase-bridge/releases/download/v0.1.1/{SETUP}")
        );
        assert_eq!(setup.checksum_url, format!("{}.sha256", setup.url));
    }

    #[test]
    fn plan_needs_matching_arch_and_state() {
        assert!(plan(&real(), "arm64").setup.is_none());
        assert!(plan(&real(), "x86").setup.is_none());
        let mut r = real();
        r.assets[0].state = "starter".into();
        assert!(plan(&r, "x64").setup.is_none());
        let mut r = real();
        r.assets.retain(|a| a.name != format!("{SETUP}.sha256"));
        assert!(plan(&r, "x64").setup.is_none());
        let mut r = real();
        r.assets.retain(|a| a.name != SETUP);
        assert!(plan(&r, "x64").setup.is_none());
    }

    #[test]
    fn plan_skips_draft_prerelease_dev_and_zip() {
        let mut r = real();
        r.draft = true;
        assert!(plan(&r, "x64").setup.is_none());
        let mut r = real();
        r.prerelease = true;
        assert!(plan(&r, "x64").setup.is_none());
        let mut r = real();
        r.tag_name = "v0.1.1-dev".into();
        assert!(plan(&r, "x64").setup.is_none());
        let mut r = real();
        r.assets.retain(|a| a.name.contains(".zip"));
        assert!(plan(&r, "x64").setup.is_none());
        let mut r = real();
        r.assets[0].name = "moonbase-bridge-0.1.1-windows-x64-dev-setup.exe".into();
        assert!(plan(&r, "x64").setup.is_none());
    }

    #[test]
    fn plan_checks_size_and_digest_shape() {
        let mut r = real();
        r.assets[0].size = MAX_SETUP_BYTES + 1;
        assert!(plan(&r, "x64").setup.is_none());
        let mut r = real();
        r.assets[0].size = 0;
        assert!(plan(&r, "x64").setup.is_none());
        let mut r = real();
        r.assets[0].digest = Some("sha256:zz".into());
        assert!(plan(&r, "x64").setup.is_none());
        let mut r = real();
        r.assets[0].digest = None;
        assert_eq!(plan(&r, "x64").setup.expect("setup").digest, None);
        let mut r = real();
        r.assets[0].digest = Some(format!("sha256:{}", HEX.to_ascii_uppercase()));
        assert_eq!(plan(&r, "x64").setup.expect("setup").digest.as_deref(), Some(HEX));
    }

    #[test]
    fn plan_replaces_a_foreign_release_page() {
        let mut r = real();
        r.html_url = "https://evil.example/x".into();
        assert_eq!(
            plan(&r, "x64").release_url,
            "https://github.com/Moonbase-Systems/moonbase-bridge/releases/latest"
        );
    }

    #[test]
    fn arch_names() {
        assert_eq!(asset_arch("x86_64"), Some("x64"));
        assert_eq!(asset_arch("aarch64"), Some("arm64"));
        assert_eq!(asset_arch("riscv64"), None);
    }

    #[test]
    fn checksum_formats() {
        let upper = HEX.to_ascii_uppercase();
        assert_eq!(
            parse_checksum(&format!("{HEX}  {SETUP}\n"), SETUP).as_deref(),
            Some(HEX)
        );
        assert_eq!(
            parse_checksum(&format!("{HEX}  {SETUP}\r\n"), SETUP).as_deref(),
            Some(HEX)
        );
        assert_eq!(parse_checksum(&format!("{HEX}  {SETUP}"), SETUP).as_deref(), Some(HEX));
        assert_eq!(
            parse_checksum(&format!("{HEX} *{SETUP}\n"), SETUP).as_deref(),
            Some(HEX)
        );
        assert_eq!(
            parse_checksum(&format!("{upper}  {SETUP}\n"), SETUP).as_deref(),
            Some(HEX)
        );
    }

    #[test]
    fn checksum_rejects_everything_else() {
        let bad = [
            format!("{HEX}  other.exe\n"),
            format!("{HEX} {SETUP}\n"),
            format!("{HEX}   {SETUP}\n"),
            format!("{HEX}  {SETUP}\n\n"),
            format!("{HEX}  {SETUP}\n{HEX}  {SETUP}\n"),
            format!("{}  {SETUP}\n", &HEX[..63]),
            format!("{HEX}0  {SETUP}\n"),
            format!("{}g  {SETUP}\n", &HEX[..63]),
            format!(" {HEX}  {SETUP}\n"),
            format!("{HEX}  {SETUP}\r\r\n"),
            format!("{HEX}  {SETUP} \n"),
            HEX.to_owned(),
            String::new(),
            format!("{HEX}  {SETUP}{}", " ".repeat(1100)),
            format!("é{HEX}  {SETUP}"),
        ];
        for text in &bad {
            assert_eq!(parse_checksum(text, SETUP), None, "{text:?}");
        }
    }

    #[test]
    fn allow_list_accepts_the_github_hops() {
        let allow = AllowList::github();
        for url in [
            "https://api.github.com/repos/Moonbase-Systems/moonbase-bridge/releases/latest",
            "https://github.com/Moonbase-Systems/moonbase-bridge/releases/download/v0.1.1/a.exe",
            "https://github.com/Moonbase-Systems/moonbase-bridge/releases/tag/v0.1.1",
            "https://release-assets.githubusercontent.com/github-production-release-asset/1?sig=a%2Fb",
            "https://objects.githubusercontent.com/x/y",
            "https://GitHub.com/Moonbase-Systems/moonbase-bridge/releases/latest",
        ] {
            assert!(allow.allows(url), "{url}");
        }
    }

    #[test]
    fn allow_list_rejects_the_rest() {
        let allow = AllowList::github();
        for url in [
            "http://api.github.com/repos/Moonbase-Systems/moonbase-bridge/releases/latest",
            "https://api.github.com:8443/repos/Moonbase-Systems/moonbase-bridge/releases/latest",
            "https://api.github.com:443/repos/Moonbase-Systems/moonbase-bridge/releases/latest",
            "https://user@api.github.com/repos/Moonbase-Systems/moonbase-bridge/releases/latest",
            "https://api.github.com@evil.example/repos/Moonbase-Systems/moonbase-bridge/",
            "https://evil.example/Moonbase-Systems/moonbase-bridge/releases/download/a",
            "https://github.com.evil.example/Moonbase-Systems/moonbase-bridge/releases/download/a",
            "https://evilgithub.com/Moonbase-Systems/moonbase-bridge/releases/download/a",
            "https://github.com/Other/repo/releases/download/v1/a.exe",
            "https://github.com/Moonbase-Systems/moonbase-bridge-evil/releases/download/v1/a.exe",
            "https://github.com/Moonbase-Systems/moonbase-bridge/releases/../../../x",
            "https://github.com/Moonbase-Systems/moonbase-bridge/releases/%2e%2e/x",
            "https://api.github.com/repos/Other/repo/releases/latest",
            "https://api.github.com/user",
            "https://github.com/Moonbase-Systems/moonbase-bridge",
            "https://sub.objects.githubusercontent.com/x",
            "https://githubusercontent.com/x",
            "https://github.com\\@evil.example/",
            "ftp://github.com/Moonbase-Systems/moonbase-bridge/releases/x",
            "https://github.com/Moonbase-Systems/moonbase-bridge/releases/ x",
            "https:///x",
            "",
            "/relative",
            "http://127.0.0.1:9000/x",
            "https://127.0.0.1/x",
        ] {
            assert!(!allow.allows(url), "{url}");
        }
    }

    #[test]
    fn loopback_only_on_given_ports_and_plain_http() {
        let allow = AllowList::with_loopback(&[4000]);
        assert!(allow.allows("http://127.0.0.1:4000/anything"));
        assert!(allow.allows_download("http://127.0.0.1:4000/anything"));
        assert!(!allow.allows("http://127.0.0.1:4001/anything"));
        assert!(!allow.allows("http://127.0.0.1/anything"));
        assert!(!allow.allows("http://localhost:4000/anything"));
        assert!(!allow.allows("https://127.0.0.1:4000/anything"));
        assert!(!allow.allows("http://127.0.0.1:4000@evil.example/"));
    }

    #[test]
    fn download_start_must_be_a_release_asset() {
        let allow = AllowList::github();
        assert!(
            allow.allows_download("https://github.com/Moonbase-Systems/moonbase-bridge/releases/download/v0.1.1/a.exe")
        );
        assert!(!allow.allows_download("https://objects.githubusercontent.com/x"));
        assert!(!allow.allows_download("https://github.com/Moonbase-Systems/moonbase-bridge/releases/tag/v0.1.1"));
        assert!(
            !allow.allows_download("https://api.github.com/repos/Moonbase-Systems/moonbase-bridge/releases/latest")
        );
    }
}
