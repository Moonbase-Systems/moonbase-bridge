//! What the packages are made of, pinned: addresses, sizes and SHA-256 sums.
//!
//! **Face.** The sums of the archives are the ones the GitHub release API publishes (`digest`) and they
//! match what was computed on the downloaded files. The sums of the files taken out of the
//! archives, of the model and of its licence were computed from the downloaded files in stage 11,
//! part H1 (see `docs/stage-11-director.md`). The model is addressed by a commit, so its bytes
//! cannot change; the git blob hashes (`a5e23096986e29ffbd2e113288050b1a91d76551` for the model,
//! `794483de9578a726c7f0df601373aa20236d0459` for the licence) match the GitHub contents API.
//!
//! **Browser** (ADR-022, ADR-023). The minimal build of the Chromium Embedded Framework from the
//! project's own server, for Linux on x86-64. Its versions are in `engines/linux-x86_64.json`, which
//! `tools/browser-engine.mjs` writes. The library in it carries 1.2 GB of names for a debugger, so
//! Bridge keeps only the part a program loads ([`Keep::Loaded`]), and the sum is of that part.

use std::borrow::Cow;

use bridge_contract::director_module;

use crate::engines::{EngineList, EngineVersion};

/// Version of the face package. Part of the folder name.
pub const FACE_VERSION: &str = "1.0.0";
/// File name of the model inside the package.
pub const MODEL_FILE: &str = "version-RFB-320.onnx";
/// File name of the licence of the model inside the package.
pub const MODEL_LICENSE_FILE: &str = "ultraface-LICENSE.txt";
/// File name of the licence of ONNX Runtime inside the package.
pub const RUNTIME_LICENSE_FILE: &str = "onnxruntime-LICENSE.txt";
/// File name of the third-party notices of ONNX Runtime inside the package.
pub const RUNTIME_NOTICES_FILE: &str = "onnxruntime-ThirdPartyNotices.txt";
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
    /// One of [`director_module`].
    pub id: &'static str,
    /// [`FACE_VERSION`], or the one of the Chromium Embedded Framework.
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

const MODEL: Pinned = Pinned {
    url: Cow::Borrowed(
        "https://raw.githubusercontent.com/Linzaer/Ultra-Light-Fast-Generic-Face-Detector-1MB/dffdddda9794a50607cba8f318507a28c1c27cab/models/onnx/version-RFB-320.onnx",
    ),
    sha256: Cow::Borrowed("34cd7e60aeff28744c657de7a3dc64e872d506741de66987f3426f2b79f88017"),
    size: 1_270_727,
};

const MODEL_LICENSE: Pinned = Pinned {
    url: Cow::Borrowed(
        "https://raw.githubusercontent.com/Linzaer/Ultra-Light-Fast-Generic-Face-Detector-1MB/dffdddda9794a50607cba8f318507a28c1c27cab/LICENSE",
    ),
    sha256: Cow::Borrowed("21f0df2b54c9fef1b4f4061dd0b153bc72f071b5ce9fc04234f13ebfd093b44c"),
    size: 1063,
};

/// The face package for a platform: ONNX Runtime 1.31.0 (Microsoft, MIT) and the `UltraFace`
/// RFB-320 model (MIT).
///
/// Windows: the zip also holds `onnxruntime_providers_shared.dll`, PDB files and headers; only
/// the three files below are taken. Linux: `libonnxruntime.so` and `libonnxruntime.so.1` are
/// symbolic links to `libonnxruntime.so.1.31.0`, the regular file taken here.
pub fn face_package(platform: Platform) -> Package {
    match platform {
        Platform::WindowsX64 => Package {
            id: director_module::FACE,
            version: Cow::Borrowed(FACE_VERSION),
            platform,
            archive: Pinned {
                url: Cow::Borrowed(
                    "https://github.com/microsoft/onnxruntime/releases/download/v1.31.0/onnxruntime-win-x64-1.31.0.zip",
                ),
                sha256: Cow::Borrowed("3958d8a44984160692c1b4ffd0de3cb48f8c39f9d34bb31e433db06e30b82195"),
                size: 82_887_349,
            },
            archive_kind: ArchiveKind::Zip,
            extracted: vec![
                Extracted {
                    entry: Cow::Borrowed("onnxruntime-win-x64-1.31.0/lib/onnxruntime.dll"),
                    name: Cow::Borrowed("onnxruntime.dll"),
                    sha256: Cow::Borrowed("0c42dc4e278f0968fdf9ebf1b1e54a74c657a9942e70803e453c91993451cf4c"),
                    size: 17_253_176,
                    keep: Keep::Whole,
                },
                Extracted {
                    entry: Cow::Borrowed("onnxruntime-win-x64-1.31.0/LICENSE"),
                    name: Cow::Borrowed(RUNTIME_LICENSE_FILE),
                    sha256: Cow::Borrowed("c250d6278f0b47a6439fb7592b08b58a55eb9f535aa49a1db63211c3f982b674"),
                    size: 1094,
                    keep: Keep::Whole,
                },
                Extracted {
                    entry: Cow::Borrowed("onnxruntime-win-x64-1.31.0/ThirdPartyNotices.txt"),
                    name: Cow::Borrowed(RUNTIME_NOTICES_FILE),
                    sha256: Cow::Borrowed("c53a76501ef60db6f865f20599f220761201ac4057683acefdab37d861b86622"),
                    size: 344_457,
                    keep: Keep::Whole,
                },
            ],
            plain: vec![
                (Cow::Borrowed(MODEL_FILE), MODEL),
                (Cow::Borrowed(MODEL_LICENSE_FILE), MODEL_LICENSE),
            ],
        },
        Platform::LinuxX64 => Package {
            id: director_module::FACE,
            version: Cow::Borrowed(FACE_VERSION),
            platform,
            archive: Pinned {
                url: Cow::Borrowed(
                    "https://github.com/microsoft/onnxruntime/releases/download/v1.31.0/onnxruntime-linux-x64-1.31.0.tgz",
                ),
                sha256: Cow::Borrowed("cc5c72baf5ae5c8238a6841f0897227be2d02826b9cf98eaf02fdefaeeb03a57"),
                size: 11_408_003,
            },
            archive_kind: ArchiveKind::TarGz,
            extracted: vec![
                Extracted {
                    entry: Cow::Borrowed("onnxruntime-linux-x64-1.31.0/lib/libonnxruntime.so.1.31.0"),
                    name: Cow::Borrowed("libonnxruntime.so.1.31.0"),
                    sha256: Cow::Borrowed("469849977cb60744ea160927e1a3a0643fd4c55c0aff743251c6d293402e334e"),
                    size: 29_345_384,
                    keep: Keep::Whole,
                },
                Extracted {
                    entry: Cow::Borrowed("onnxruntime-linux-x64-1.31.0/LICENSE"),
                    name: Cow::Borrowed(RUNTIME_LICENSE_FILE),
                    sha256: Cow::Borrowed("2f07c72751aed99790b8a4869cf2311df85a860b22ded05fa22803587a48922c"),
                    size: 1073,
                    keep: Keep::Whole,
                },
                Extracted {
                    entry: Cow::Borrowed("onnxruntime-linux-x64-1.31.0/ThirdPartyNotices.txt"),
                    name: Cow::Borrowed(RUNTIME_NOTICES_FILE),
                    sha256: Cow::Borrowed("143764b952fdb1a7c69ce653bfba74a7744d6a8a573bfb73e235fba356c83de3"),
                    size: 338_088,
                    keep: Keep::Whole,
                },
            ],
            plain: vec![
                (Cow::Borrowed(MODEL_FILE), MODEL),
                (Cow::Borrowed(MODEL_LICENSE_FILE), MODEL_LICENSE),
            ],
        },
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
    std::iter::once(face_package(platform))
        .chain(browser_package(platform))
        .collect()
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
    fn size_is_archive_plus_model_plus_licence() {
        let package = face_package(Platform::LinuxX64);
        assert_eq!(package.size_bytes(), 11_408_003 + 1_270_727 + 1063);
    }

    #[test]
    fn the_browser_engine_is_offered_on_linux_only() {
        let ids = |platform| packages(platform).iter().map(|package| package.id).collect::<Vec<_>>();
        assert_eq!(ids(Platform::WindowsX64), ["face"]);
        assert_eq!(ids(Platform::LinuxX64), ["face", "browser"]);
    }
}
