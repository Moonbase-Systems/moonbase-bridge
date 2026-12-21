//! Downloadable analysis packages of the director (stage 11, part H).
//!
//! A package is a few files Bridge does not ship: for `face` the ONNX Runtime library of
//! Microsoft and the `UltraFace` model. Bridge downloads them on the command of Studio, over
//! HTTPS only, from addresses fixed in [`catalog`], checks the size and SHA-256 of every file
//! against values fixed there, and moves the finished folder in place in one rename. At every
//! start it checks the files again. Nothing is downloaded without the command.

pub mod archive;
pub mod catalog;
pub mod fetch;
pub mod install;
pub mod service;

pub use catalog::{
    ALLOWED_HOSTS, ArchiveKind, Extracted, FACE_VERSION, MODEL_FILE, MODEL_LICENSE_FILE, Package, Pinned, Platform,
    face_package,
};
#[cfg(target_arch = "x86_64")]
pub use fetch::HttpsFetcher;
pub use fetch::{FetchError, Fetcher, allowed};
pub use install::{InstallError, Installed, Installer};
pub use service::{ModulesHandle, PublishModules, Runtime, spawn};
