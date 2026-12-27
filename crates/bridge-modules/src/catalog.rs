//! What the packages are made of, pinned: addresses, sizes and SHA-256 sums.
//!
//! **Browser** (ADR-022, ADR-023). The minimal build of the Chromium Embedded Framework from the
//! project's own server, for Linux on x86-64. Its versions are in `engines/linux-x86_64.json`, which
//! `tools/browser-engine.mjs` writes. The library in it carries 1.2 GB of names for a debugger, so
//! Bridge keeps only the part a program loads ([`Keep::Loaded`]), and the sum is of that part.

use std::borrow::Cow;

use crate::engines::{EngineList, EngineVersion};

/// Hosts a download may start at. Redirects may go elsewhere, over HTTPS only.
pub const ALLOWED_HOSTS: [&str; 3] = ["github.com", "raw.githubusercontent.com", "cef-builds.spotifycdn.com"];

/// Text that is fixed in the program, or comes from the signed list of engines.
pub type Text = Cow<'static, str>;

/// A file Bridge downloads, pinned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pinned {
    /// `https://` address.
    pub url: Text,
    /// Lower-case hex SHA-256.
    pub sha256: Text,
    /// Size in bytes.
    pub size: u64,
}

/// How much of a file in an archive Bridge keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keep {
    /// All of it.
    Whole,
    /// Of an ELF library, the part that a program loads. The rest is for debuggers.
    Loaded,
}

/// A file Bridge takes out of a downloaded archive, pinned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extracted {
    /// Path of the entry inside the archive.
    pub entry: Text,
    /// Path in the package folder, with `/`.
    pub name: Text,
    /// Lower-case hex SHA-256 of what is kept.
    pub sha256: Text,
    /// Size of what is kept, in bytes.
    pub size: u64,
    /// How much of it is kept.
    pub keep: Keep,
}

/// How an archive is packed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveKind {
    /// `.zip`.
    Zip,
    /// `.tgz`.
    TarGz,
    /// `.tar.bz2`.
    TarBz2,
    /// `.tar.xz`.
    TarXz,
}

/// A platform with a package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// Windows on x86-64.
    WindowsX64,
    /// Linux on x86-64.
    LinuxX64,
}

impl Platform {
    /// The platform Bridge runs on, `None` where no package exists.
    pub fn current() -> Option<Self> {
        if cfg!(all(windows, target_arch = "x86_64")) {
            Some(Self::WindowsX64)
        } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            Some(Self::LinuxX64)
        } else {
            None
        }
    }

    /// Name for the manifest and the log.
    pub fn label(self) -> &'static str {
        match self {
            Self::WindowsX64 => "windows-x86_64",
            Self::LinuxX64 => "linux-x86_64",
        }
    }
}

/// Whether `s` is a SHA-256 sum as the catalog writes it.
pub(crate) fn is_lower_hex_64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// What a package is made of on one platform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    /// One of [`bridge_contract::director_module`].
    pub id: &'static str,
    /// The version of the Chromium Embedded Framework.
    pub version: Text,
    /// The platform it is made for.
    pub platform: Platform,
    /// The archive.
    pub archive: Pinned,
    /// How the archive is packed.
    pub archive_kind: ArchiveKind,
    /// The files taken out of it. The first is the library that Bridge loads or runs.
    pub extracted: Vec<Extracted>,
    /// Files downloaded as they are, with their names.
    pub plain: Vec<(Text, Pinned)>,
}

impl Package {
    /// Bytes downloaded.
    pub fn size_bytes(&self) -> u64 {
        self.archive.size + self.plain.iter().map(|(_, pinned)| pinned.size).sum::<u64>()
    }
}

/// The engine of browser sources on Linux: the Chromium Embedded Framework (BSD) with Chromium, in the
/// newest version this Bridge was built with. `None` where Bridge has no use for it: Windows has
/// `WebView2`, and other processors wait. A signed list may offer newer ones ([`crate::engines`]).
///
/// Not taken from the archive: the helper of an older sandbox (it would have to belong to root), the
/// drawing library for 3D pages without a graphics card, and every language but English, which no page
/// shows.
pub fn browser_package(platform: Platform) -> Option<Package> {
    if platform != Platform::LinuxX64 {
        return None;
    }
    EngineList::built_in()?.versions.first().map(EngineVersion::package)
}

/// Every package for a platform.
pub fn packages(platform: Platform) -> Vec<Package> {
    browser_package(platform).into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_are_https_lowercase_hex_and_known_hosts() {
        for platform in [Platform::WindowsX64, Platform::LinuxX64] {
            for package in packages(platform) {
                let plain = package.plain.iter().map(|(_, pinned)| pinned);
                for pinned in plain.chain([&package.archive]) {
                    let rest = pinned.url.strip_prefix("https://").expect("https");
                    let host = rest.split('/').next().expect("host");
                    assert!(ALLOWED_HOSTS.contains(&host), "{host}");
                    assert!(is_lower_hex_64(&pinned.sha256), "{}", pinned.url);
                    assert!(pinned.size > 0);
                }
                assert_ne!(package.extracted, []);
                for extracted in &package.extracted {
                    assert!(is_lower_hex_64(&extracted.sha256), "{}", extracted.name);
                    assert!(extracted.size > 0);
                    assert!(!extracted.entry.is_empty());
                }
            }
        }
    }

    #[test]
    fn the_browser_engine_is_offered_on_linux_only() {
        let ids = |platform| packages(platform).iter().map(|package| package.id).collect::<Vec<_>>();
        assert!(ids(Platform::WindowsX64).is_empty());
        assert_eq!(ids(Platform::LinuxX64), ["browser"]);
    }
}
