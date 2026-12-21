//! What the face package is made of, pinned: addresses, sizes and SHA-256 sums.
//!
//! The sums of the archives are the ones the GitHub release API publishes (`digest`) and they
//! match what was computed on the downloaded files. The sums of the files taken out of the
//! archives, of the model and of its licence were computed from the downloaded files in stage 11,
//! part H1 (see `docs/stage-11-director.md`). The model is addressed by a commit, so its bytes
//! cannot change; the git blob hashes (`a5e23096986e29ffbd2e113288050b1a91d76551` for the model,
//! `794483de9578a726c7f0df601373aa20236d0459` for the licence) match the GitHub contents API.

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
/// Hosts a download may start at. Redirects may go elsewhere, over HTTPS only.
pub const ALLOWED_HOSTS: [&str; 2] = ["github.com", "raw.githubusercontent.com"];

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

/// A file Bridge takes out of a downloaded archive, pinned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Extracted {
    /// Path of the entry inside the archive.
    pub entry: &'static str,
    /// File name in the package folder.
    pub name: &'static str,
    /// Lower-case hex SHA-256.
    pub sha256: &'static str,
    /// Size in bytes.
    pub size: u64,
}

/// How an archive is packed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveKind {
    /// `.zip`.
    Zip,
    /// `.tgz`.
    TarGz,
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

/// What the face package is made of on one platform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    /// [`director_module::FACE`].
    pub id: &'static str,
    /// [`FACE_VERSION`].
    pub version: &'static str,
    /// The platform it is made for.
    pub platform: Platform,
    /// The ONNX Runtime archive.
    pub archive: Pinned,
    /// How the archive is packed.
    pub archive_kind: ArchiveKind,
    /// The library taken out of it.
    pub runtime: Extracted,
    /// Licence and third-party notices taken out of it.
    pub notices: [Extracted; 2],
    /// The model.
    pub model: Pinned,
    /// The licence of the model.
    pub model_license: Pinned,
}

impl Package {
    /// Bytes downloaded: archive, model and model licence.
    pub fn size_bytes(&self) -> u64 {
        self.archive.size + self.model.size + self.model_license.size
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
            runtime: Extracted {
                entry: "onnxruntime-win-x64-1.31.0/lib/onnxruntime.dll",
                name: "onnxruntime.dll",
                sha256: "0c42dc4e278f0968fdf9ebf1b1e54a74c657a9942e70803e453c91993451cf4c",
                size: 17_253_176,
            },
            notices: [
                Extracted {
                    entry: "onnxruntime-win-x64-1.31.0/LICENSE",
                    name: RUNTIME_LICENSE_FILE,
                    sha256: "c250d6278f0b47a6439fb7592b08b58a55eb9f535aa49a1db63211c3f982b674",
                    size: 1094,
                },
                Extracted {
                    entry: "onnxruntime-win-x64-1.31.0/ThirdPartyNotices.txt",
                    name: RUNTIME_NOTICES_FILE,
                    sha256: "c53a76501ef60db6f865f20599f220761201ac4057683acefdab37d861b86622",
                    size: 344_457,
                },
            ],
            model: MODEL,
            model_license: MODEL_LICENSE,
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
            runtime: Extracted {
                entry: "onnxruntime-linux-x64-1.31.0/lib/libonnxruntime.so.1.31.0",
                name: "libonnxruntime.so.1.31.0",
                sha256: "469849977cb60744ea160927e1a3a0643fd4c55c0aff743251c6d293402e334e",
                size: 29_345_384,
            },
            notices: [
                Extracted {
                    entry: "onnxruntime-linux-x64-1.31.0/LICENSE",
                    name: RUNTIME_LICENSE_FILE,
                    sha256: "2f07c72751aed99790b8a4869cf2311df85a860b22ded05fa22803587a48922c",
                    size: 1073,
                },
                Extracted {
                    entry: "onnxruntime-linux-x64-1.31.0/ThirdPartyNotices.txt",
                    name: RUNTIME_NOTICES_FILE,
                    sha256: "143764b952fdb1a7c69ce653bfba74a7744d6a8a573bfb73e235fba356c83de3",
                    size: 338_088,
                },
            ],
            model: MODEL,
            model_license: MODEL_LICENSE,
        },
    }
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
            let package = face_package(platform);
            for pinned in [package.archive, package.model, package.model_license] {
                let rest = pinned.url.strip_prefix("https://").expect("https");
                let host = rest.split('/').next().expect("host");
                assert!(ALLOWED_HOSTS.contains(&host), "{host}");
                assert!(is_lower_hex_64(pinned.sha256), "{}", pinned.url);
                assert!(pinned.size > 0);
            }
            for extracted in std::iter::once(package.runtime).chain(package.notices) {
                assert!(is_lower_hex_64(extracted.sha256), "{}", extracted.name);
                assert!(extracted.size > 0);
                assert!(!extracted.entry.is_empty());
            }
        }
    }

    #[test]
    fn size_is_archive_plus_model_plus_licence() {
        let package = face_package(Platform::LinuxX64);
        assert_eq!(package.size_bytes(), 11_408_003 + 1_270_727 + 1063);
    }
}
