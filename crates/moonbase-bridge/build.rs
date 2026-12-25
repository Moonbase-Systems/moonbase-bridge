//! Embeds the icon and `VERSIONINFO` into the Windows exe as a hand-written `.res` file.
//! Only for `windows` + `msvc`; `link.exe` and `lld-link` take a `.res` as an input.
#![allow(clippy::print_stdout)]

#[path = "build/resources.rs"]
mod resources;

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=build/resources.rs");
    let var = |name: &str| std::env::var(name).unwrap_or_default();
    if var("CARGO_CFG_TARGET_OS") != "windows" || var("CARGO_CFG_TARGET_ENV") != "msvc" {
        return;
    }
    let ico_path = PathBuf::from(var("CARGO_MANIFEST_DIR")).join("../../packaging/icons/moonbase-bridge.ico");
    println!("cargo:rerun-if-changed={}", ico_path.display());
    let ico = std::fs::read(&ico_path).unwrap_or_else(|e| panic!("{}: {e}", ico_path.display()));
    let part = |name: &str| var(name).parse::<u16>().unwrap_or_else(|e| panic!("{name}: {e}"));
    let info = resources::VersionInfo {
        version: [
            part("CARGO_PKG_VERSION_MAJOR"),
            part("CARGO_PKG_VERSION_MINOR"),
            part("CARGO_PKG_VERSION_PATCH"),
            0,
        ],
        description: "Moonbase Bridge",
        company: "Moonbase Systems",
        original_filename: "moonbase-bridge.exe",
        copyright: "MIT OR Apache-2.0",
    };
    let res = resources::build_res(&ico, &info).unwrap_or_else(|e| panic!("resources: {e}"));
    let out = PathBuf::from(var("OUT_DIR")).join("moonbase-bridge.res");
    std::fs::write(&out, res).unwrap_or_else(|e| panic!("{}: {e}", out.display()));
    println!("cargo:rustc-link-arg-bins={}", out.display());
}
