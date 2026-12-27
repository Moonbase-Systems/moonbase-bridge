//! Downloads the real packages and checks every pin. Needs the network, about 95 MB for each face
//! package and 340 MB for the browser engine, so it is ignored by default:
//! `cargo nextest run -p bridge-modules --run-ignored only`.
//!
//! The Windows package is installed on any system: the installer never loads the library.
//! With `MOONBASE_KEEP_DIR` set, the Linux packages are installed into that folder (the modules
//! folder, so they land in `<dir>/face/1.0.0` and `<dir>/browser/<version>`) and kept, for the tests
//! that run them. A package that is there already is not downloaded again.

#![cfg(target_arch = "x86_64")]

use std::ops::ControlFlow;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use bridge_modules::{Fetcher, HttpsFetcher, Installer, Package, Platform, browser_package, face_package};

#[allow(clippy::print_stderr)] // The time of the download is the point of running it by hand.
fn download(package: Package, root: &Path) {
    let name = format!("{} for {:?}", package.id, package.platform);
    let total = package.size_bytes();
    let fetcher: Arc<dyn Fetcher> = Arc::new(HttpsFetcher::new("test"));
    let mut installers = Installer::open_all(root, vec![package], &fetcher).expect("open");
    let installer = installers.remove(0);
    if installer.check().is_some() {
        eprintln!("{name}: installed already");
        return;
    }
    let started = Instant::now();
    let mut last = 0;
    let package_dir = installer
        .install(&mut |done, _| {
            last = done;
            ControlFlow::Continue(())
        })
        .expect("install");
    eprintln!("{name}: {last} bytes in {:?}", started.elapsed());
    assert_eq!(last, total);
    assert!(package_dir.library.is_file());
    assert!(installer.check().is_some(), "the installed package checks again");
}

#[test]
#[ignore = "network: downloads about 95 MB from GitHub"]
fn the_windows_package_downloads_and_matches_its_pins() {
    let dir = tempfile::tempdir().expect("dir");
    download(face_package(Platform::WindowsX64), dir.path());
}

/// Into `MOONBASE_KEEP_DIR`, or into a folder that goes away.
fn download_for_linux(package: Package) {
    if let Some(keep) = std::env::var_os("MOONBASE_KEEP_DIR") {
        download(package, Path::new(&keep));
    } else {
        let dir = tempfile::tempdir().expect("dir");
        download(package, dir.path());
    }
}

#[test]
#[ignore = "network: downloads about 95 MB from GitHub"]
fn the_linux_package_downloads_and_matches_its_pins() {
    download_for_linux(face_package(Platform::LinuxX64));
}

#[test]
#[ignore = "network: downloads 340 MB from the server of the Chromium Embedded Framework"]
fn the_browser_engine_downloads_and_matches_its_pins() {
    download_for_linux(browser_package(Platform::LinuxX64).expect("Linux has one"));
}
