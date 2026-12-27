//! The browser helper of Moonbase Bridge on Linux: shows web pages with the Chromium Embedded
//! Framework (CEF) and hands their pictures to Bridge (ADR-022).
//!
//! Bridge starts one of these with its first page. A fault of the engine ends this program, or one
//! of its children, and never Bridge. CEF starts this same program again for its own processes, with
//! `--type=...`.
//!
//! - [`engine`]: the start, the main thread and the orders of Bridge.
//! - [`page`]: one page: its pictures and its documents.
//! - [`rules`]: what a page may do and may not do (docs/stage-10-browser.md).
//! - [`signal`]: keeps the sound of a page coming while the page is silent.
//! - [`check`]: `--check`, whether this computer can run the engine in its sandbox.

#![cfg_attr(all(target_os = "linux", target_arch = "x86_64"), no_main)]
// The boundary to the engine, as docs/architecture.md allows it.
#![allow(unsafe_code)]
#![allow(clippy::transmute_ptr_to_ptr, reason = "inside the macros of `cef`")]

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod check;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod engine;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod page;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod rules;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod signal;

/// The C entry point and not Rust's: the engine writes the kind of each of its processes over the
/// arguments the system gave (`--type=renderer`), and needs them as they are for that.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[unsafe(no_mangle)]
extern "C" fn main(argc: std::ffi::c_int, arguments: *mut *mut std::ffi::c_char) -> std::ffi::c_int {
    engine::main(&cef::MainArgs { argc, argv: arguments })
}

/// The engine is pinned for x64 Linux only.
#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(2)
}
