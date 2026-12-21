//! Which copy is running, autostart rules, installer arguments and URL checks.

use std::io;
use std::path::Path;

use crate::api::{InstallKind, UninstallEntry};

/// Decides whether the executable at `exe` belongs to one of the installed `entries`.
pub fn classify(exe: &Path, entries: &[UninstallEntry]) -> InstallKind {
    let _ = entries;
    InstallKind::Portable {
        dir: exe.parent().map(Path::to_path_buf).unwrap_or_default(),
    }
}

/// True when the `Run` value exists and `StartupApproved` is missing or enabled (even first byte).
pub fn autostart_on(run_value: Option<&str>, approved_bytes: Option<&[u8]>) -> bool {
    let _ = (run_value, approved_bytes);
    false
}

/// Arguments of the installer: `/S /LAUNCH=1 /WAITPID={pid} /D={dir}`.
pub fn installer_arguments(pid: u32, dir: &Path) -> io::Result<String> {
    let _ = (pid, dir);
    Err(io::Error::other("not implemented"))
}

/// True for https, or http on a loopback host.
pub fn studio_url_ok(url: &str) -> bool {
    let _ = url;
    false
}

/// True for a page under the release prefix of the repository.
pub fn release_page_ok(url: &str) -> bool {
    let _ = url;
    false
}
