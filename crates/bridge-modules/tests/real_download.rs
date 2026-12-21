//! Downloads the real packages from GitHub and checks every pin. Needs the network and about
//! 95 MB, so it is ignored by default: `cargo nextest run -p bridge-modules --run-ignored only`.
//!
//! The Windows package is installed on any system: the installer never loads the library.
//! With `MOONBASE_KEEP_DIR` set, the Linux package is installed into that folder (the modules
//! folder, so the package lands in `<dir>/face/1.0.0`) and kept, for the face tests of part H2.

#![cfg(target_arch = "x86_64")]

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use bridge_modules::{HttpsFetcher, Installer, Platform, face_package};

#[allow(clippy::print_stderr)] // The time of the download is the point of running it by hand.
fn download(platform: Platform, root: &Path) {
    let package = face_package(platform);
    let total = package.size_bytes();
    let fetcher = Arc::new(HttpsFetcher::new("test"));
    let installer = Installer::open(root.to_path_buf(), package, fetcher).expect("open");
    let started = Instant::now();
    let mut last = 0;
    let package_dir = installer.install(&mut |done, _| last = done).expect("install");
    eprintln!("{platform:?}: {last} bytes in {:?}", started.elapsed());
    assert_eq!(last, total);
    assert!(package_dir.runtime.is_file());
    assert!(package_dir.model.is_file());
    assert!(installer.check().is_some(), "the installed package checks again");
}

#[test]
#[ignore = "network: downloads about 95 MB from GitHub"]
fn the_windows_package_downloads_and_matches_its_pins() {
    let dir = tempfile::tempdir().expect("dir");
    download(Platform::WindowsX64, dir.path());
}

#[test]
#[ignore = "network: downloads about 95 MB from GitHub"]
fn the_linux_package_downloads_and_matches_its_pins() {
    if let Some(keep) = std::env::var_os("MOONBASE_KEEP_DIR") {
        download(Platform::LinuxX64, Path::new(&keep));
    } else {
        let dir = tempfile::tempdir().expect("dir");
        download(Platform::LinuxX64, dir.path());
    }
}
