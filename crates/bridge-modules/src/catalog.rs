//! What the packages are made of, pinned: addresses, sizes and SHA-256 sums.
//!
//! **Face.** The sums of the archives are the ones the GitHub release API publishes (`digest`) and they
//! match what was computed on the downloaded files. The sums of the files taken out of the
//! archives, of the model and of its licence were computed from the downloaded files in stage 11,
//! part H1 (see `docs/stage-11-director.md`). The model is addressed by a commit, so its bytes
//! cannot change; the git blob hashes (`a5e23096986e29ffbd2e113288050b1a91d76551` for the model,
//! `794483de9578a726c7f0df601373aa20236d0459` for the licence) match the GitHub contents API.
//!
//! **Browser** (ADR-022). The minimal build of the Chromium Embedded Framework from the project's
//! own server, for Linux on x86-64. The SHA-256 sums were computed from the downloaded file. The
//! library in it carries 1.2 GB of names for a debugger, so Bridge keeps only the part a program
//! loads ([`Keep::Loaded`]), and the sum is of that part. When the version changes, change `cef` in
//! `crates/moonbase-bridge-browser` with it.

use bridge_contract::director_module;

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
/// Version of the browser package: the one of the Chromium Embedded Framework.
pub const BROWSER_VERSION: &str = "158.0.7";
/// Hosts a download may start at. Redirects may go elsewhere, over HTTPS only.
pub const ALLOWED_HOSTS: [&str; 3] = ["github.com", "raw.githubusercontent.com", "cef-builds.spotifycdn.com"];

/// A file Bridge downloads, pinned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pinned {
    /// `https://` address.
    pub url: &'static str,
    /// Lower-case hex SHA-256.
    pub sha256: &'static str,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Extracted {
    /// Path of the entry inside the archive.
    pub entry: &'static str,
    /// Path in the package folder, with `/`.
    pub name: &'static str,
    /// Lower-case hex SHA-256 of what is kept.
    pub sha256: &'static str,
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

/// What a package is made of on one platform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    /// One of [`director_module`].
    pub id: &'static str,
    /// [`FACE_VERSION`] or [`BROWSER_VERSION`].
    pub version: &'static str,
    /// The platform it is made for.
    pub platform: Platform,
    /// The archive.
    pub archive: Pinned,
    /// How the archive is packed.
    pub archive_kind: ArchiveKind,
    /// The files taken out of it. The first is the library that Bridge loads or runs.
    pub extracted: Vec<Extracted>,
    /// Files downloaded as they are, with their names.
    pub plain: Vec<(&'static str, Pinned)>,
}

impl Package {
    /// Bytes downloaded.
    pub fn size_bytes(&self) -> u64 {
        self.archive.size + self.plain.iter().map(|(_, pinned)| pinned.size).sum::<u64>()
    }
}

const MODEL: Pinned = Pinned {
    url: "https://raw.githubusercontent.com/Linzaer/Ultra-Light-Fast-Generic-Face-Detector-1MB/dffdddda9794a50607cba8f318507a28c1c27cab/models/onnx/version-RFB-320.onnx",
    sha256: "34cd7e60aeff28744c657de7a3dc64e872d506741de66987f3426f2b79f88017",
    size: 1_270_727,
};

const MODEL_LICENSE: Pinned = Pinned {
    url: "https://raw.githubusercontent.com/Linzaer/Ultra-Light-Fast-Generic-Face-Detector-1MB/dffdddda9794a50607cba8f318507a28c1c27cab/LICENSE",
    sha256: "21f0df2b54c9fef1b4f4061dd0b153bc72f071b5ce9fc04234f13ebfd093b44c",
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
            version: FACE_VERSION,
            platform,
            archive: Pinned {
                url: "https://github.com/microsoft/onnxruntime/releases/download/v1.31.0/onnxruntime-win-x64-1.31.0.zip",
                sha256: "3958d8a44984160692c1b4ffd0de3cb48f8c39f9d34bb31e433db06e30b82195",
                size: 82_887_349,
            },
            archive_kind: ArchiveKind::Zip,
            extracted: vec![
                Extracted {
                    entry: "onnxruntime-win-x64-1.31.0/lib/onnxruntime.dll",
                    name: "onnxruntime.dll",
                    sha256: "0c42dc4e278f0968fdf9ebf1b1e54a74c657a9942e70803e453c91993451cf4c",
                    size: 17_253_176,
                    keep: Keep::Whole,
                },
                Extracted {
                    entry: "onnxruntime-win-x64-1.31.0/LICENSE",
                    name: RUNTIME_LICENSE_FILE,
                    sha256: "c250d6278f0b47a6439fb7592b08b58a55eb9f535aa49a1db63211c3f982b674",
                    size: 1094,
                    keep: Keep::Whole,
                },
                Extracted {
                    entry: "onnxruntime-win-x64-1.31.0/ThirdPartyNotices.txt",
                    name: RUNTIME_NOTICES_FILE,
                    sha256: "c53a76501ef60db6f865f20599f220761201ac4057683acefdab37d861b86622",
                    size: 344_457,
                    keep: Keep::Whole,
                },
            ],
            plain: vec![(MODEL_FILE, MODEL), (MODEL_LICENSE_FILE, MODEL_LICENSE)],
        },
        Platform::LinuxX64 => Package {
            id: director_module::FACE,
            version: FACE_VERSION,
            platform,
            archive: Pinned {
                url: "https://github.com/microsoft/onnxruntime/releases/download/v1.31.0/onnxruntime-linux-x64-1.31.0.tgz",
                sha256: "cc5c72baf5ae5c8238a6841f0897227be2d02826b9cf98eaf02fdefaeeb03a57",
                size: 11_408_003,
            },
            archive_kind: ArchiveKind::TarGz,
            extracted: vec![
                Extracted {
                    entry: "onnxruntime-linux-x64-1.31.0/lib/libonnxruntime.so.1.31.0",
                    name: "libonnxruntime.so.1.31.0",
                    sha256: "469849977cb60744ea160927e1a3a0643fd4c55c0aff743251c6d293402e334e",
                    size: 29_345_384,
                    keep: Keep::Whole,
                },
                Extracted {
                    entry: "onnxruntime-linux-x64-1.31.0/LICENSE",
                    name: RUNTIME_LICENSE_FILE,
                    sha256: "2f07c72751aed99790b8a4869cf2311df85a860b22ded05fa22803587a48922c",
                    size: 1073,
                    keep: Keep::Whole,
                },
                Extracted {
                    entry: "onnxruntime-linux-x64-1.31.0/ThirdPartyNotices.txt",
                    name: RUNTIME_NOTICES_FILE,
                    sha256: "143764b952fdb1a7c69ce653bfba74a7744d6a8a573bfb73e235fba356c83de3",
                    size: 338_088,
                    keep: Keep::Whole,
                },
            ],
            plain: vec![(MODEL_FILE, MODEL), (MODEL_LICENSE_FILE, MODEL_LICENSE)],
        },
    }
}

/// The engine of browser sources on Linux: the Chromium Embedded Framework (BSD) with Chromium.
/// `None` where Bridge has no use for it: Windows has `WebView2`, and other processors wait.
///
/// Not taken: the helper of an older sandbox (it would have to belong to root), the drawing library
/// for 3D pages without a graphics card, and every language but English, which no page shows.
pub fn browser_package(platform: Platform) -> Option<Package> {
    (platform == Platform::LinuxX64).then(|| Package {
        id: director_module::BROWSER,
        version: BROWSER_VERSION,
        platform,
        archive: Pinned {
            url: "https://cef-builds.spotifycdn.com/cef_binary_158.0.7%2Bg8900448%2Bchromium-158.0.8127.108_linux64_minimal.tar.bz2",
            sha256: "c3000d1c405d083ecc8607908a1c211a1ea069c208a129de32d1fdf462381085",
            size: 339_832_832,
        },
        archive_kind: ArchiveKind::TarBz2,
        extracted: vec![
            Extracted {
                entry: "cef_binary_158.0.7+g8900448+chromium-158.0.8127.108_linux64_minimal/Release/libcef.so",
                name: "libcef.so",
                sha256: "1a89e4cd35adadba9cf01ef76bdfddc050c6eea381a2730ffa5046c611c84429",
                size: 284_823_553,
                keep: Keep::Loaded,
            },
            Extracted {
                entry: "cef_binary_158.0.7+g8900448+chromium-158.0.8127.108_linux64_minimal/Release/v8_context_snapshot.bin",
                name: "v8_context_snapshot.bin",
                sha256: "5bdabaf06c9f17cb318ed361cfbfc8cdaf9d22460f4f8e7d71dbc3b37446e64d",
                size: 709_560,
                keep: Keep::Whole,
            },
            Extracted {
                entry: "cef_binary_158.0.7+g8900448+chromium-158.0.8127.108_linux64_minimal/Resources/icudtl.dat",
                name: "icudtl.dat",
                sha256: "e1ed8f674bb8449731b79cae956042da59f9ecbd37c8d3f86586a22b4836e5b2",
                size: 10_824_576,
                keep: Keep::Whole,
            },
            Extracted {
                entry: "cef_binary_158.0.7+g8900448+chromium-158.0.8127.108_linux64_minimal/Resources/resources.pak",
                name: "resources.pak",
                sha256: "1eac497d3ba10e67280490ad1d2fb10aa3a9ce71341bae79e64481556c8ea204",
                size: 26_322_500,
                keep: Keep::Whole,
            },
            Extracted {
                entry: "cef_binary_158.0.7+g8900448+chromium-158.0.8127.108_linux64_minimal/Resources/chrome_100_percent.pak",
                name: "chrome_100_percent.pak",
                sha256: "1a77a619bd08bb64f97343d7eeced1bd145d16b642ceaa4c984cd29a1d9b1695",
                size: 577_212,
                keep: Keep::Whole,
            },
            Extracted {
                entry: "cef_binary_158.0.7+g8900448+chromium-158.0.8127.108_linux64_minimal/Resources/chrome_200_percent.pak",
                name: "chrome_200_percent.pak",
                sha256: "5d22d6fe35098b0e149a27eb2d7d0c27674206d78d620205e68217729b829944",
                size: 934_827,
                keep: Keep::Whole,
            },
            Extracted {
                entry: "cef_binary_158.0.7+g8900448+chromium-158.0.8127.108_linux64_minimal/Resources/locales/en-US.pak",
                name: "locales/en-US.pak",
                sha256: "42ffc6dd7fafa901a9878f2663f904a3a9425cee2462e87fdc3851567fb8898e",
                size: 601_751,
                keep: Keep::Whole,
            },
            Extracted {
                entry: "cef_binary_158.0.7+g8900448+chromium-158.0.8127.108_linux64_minimal/LICENSE.txt",
                name: "cef-LICENSE.txt",
                sha256: "058c3827ffb827ff3edda471ae7e1bb1d1aa5931985f0126043ccd33409e792f",
                size: 1_662,
                keep: Keep::Whole,
            },
            Extracted {
                entry: "cef_binary_158.0.7+g8900448+chromium-158.0.8127.108_linux64_minimal/CREDITS.html",
                name: "chromium-CREDITS.html",
                sha256: "dfb7dd8d2377ba0c1eb35690fa60019a6c4b2cf2d732a6ffe64191b3b427d3d0",
                size: 5_517_269,
                keep: Keep::Whole,
            },
        ],
        plain: Vec::new(),
    })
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

    fn is_lower_hex_64(s: &str) -> bool {
        s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }

    #[test]
    fn pins_are_https_lowercase_hex_and_known_hosts() {
        for platform in [Platform::WindowsX64, Platform::LinuxX64] {
            for package in packages(platform) {
                let plain = package.plain.iter().map(|(_, pinned)| *pinned);
                for pinned in plain.chain([package.archive]) {
                    let rest = pinned.url.strip_prefix("https://").expect("https");
                    let host = rest.split('/').next().expect("host");
                    assert!(ALLOWED_HOSTS.contains(&host), "{host}");
                    assert!(is_lower_hex_64(pinned.sha256), "{}", pinned.url);
                    assert!(pinned.size > 0);
                }
                assert_ne!(package.extracted, []);
                for extracted in &package.extracted {
                    assert!(is_lower_hex_64(extracted.sha256), "{}", extracted.name);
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
