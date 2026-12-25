//! Downloadable packages: the face model of the director (stage 11, part H) and the browser engine
//! of Linux (ADR-022).
//!
//! A package is a few files Bridge does not ship: for `face` the ONNX Runtime library of
//! Microsoft and the `UltraFace` model, for `browser` the Chromium Embedded Framework. Bridge downloads them on the command of Studio, over
//! HTTPS only, from addresses fixed in [`catalog`], checks the size and SHA-256 of every file
//! against values fixed there, and moves the finished folder in place in one rename. At every
//! start it checks the files again. Nothing is downloaded without the command.

pub mod archive;
pub mod catalog;
pub mod fetch;
pub mod install;
pub mod service;

pub use catalog::{
    ALLOWED_HOSTS, ArchiveKind, BROWSER_VERSION, Extracted, FACE_VERSION, Keep, MODEL_FILE, MODEL_LICENSE_FILE,
    Package, Pinned, Platform, browser_package, face_package, packages,
};
#[cfg(target_arch = "x86_64")]
pub use fetch::HttpsFetcher;
pub use fetch::{FetchError, Fetcher, allowed};
pub use install::{InstallError, Installed, Installer, target};
pub use service::{ModulesHandle, PublishModules, Runtime, spawn};
