//! Makes a `libcef.so` with the names of the real one and nothing in them, and links against it.
//!
//! The engine is 340 MB to download and is fetched by Bridge on demand, so a build must not need
//! it. The program looks for a library of this name when it starts, and finds the real one in the
//! folder Bridge puts in `LD_LIBRARY_PATH`.

use std::error::Error;
use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;
use std::{env, fs};

const SYMBOLS: &str = "cef-symbols.txt";

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-changed={SYMBOLS}");
    println!("cargo::rerun-if-env-changed=CC");
    if env::var("CARGO_CFG_TARGET_OS")? != "linux" || env::var("CARGO_CFG_TARGET_ARCH")? != "x86_64" {
        return Ok(());
    }
    let out = env::var("OUT_DIR")?;
    let source = Path::new(&out).join("stub.c");
    let library = Path::new(&out).join("libcef.so");
    let mut code = String::new();
    for name in fs::read_to_string(SYMBOLS)?.lines().filter(|name| !name.is_empty()) {
        writeln!(code, "void {name}(void) {{}}")?;
    }
    fs::write(&source, code)?;
    let compiler = env::var("CC").unwrap_or_else(|_| "cc".to_owned());
    let status = Command::new(&compiler)
        .args([
            "-shared",
            "-fPIC",
            "-nostdlib",
            "-fno-builtin",
            "-w",
            "-Wl,-soname,libcef.so",
            "-o",
        ])
        .args([&library, &source])
        .status()?;
    if !status.success() {
        return Err(format!("{compiler} could not make the stub of libcef.so").into());
    }
    // Not as a plain argument: that would put it behind the C library. Chromium replaces `close` and
    // looks for the real one in the libraries after its own, and ends the program without it.
    println!("cargo::rustc-link-search=native={out}");
    println!("cargo::rustc-link-lib=dylib=cef");
    Ok(())
}
