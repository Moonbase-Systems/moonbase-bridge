//! Opens a folder in the file manager of the machine (`recording.openFolder`).
//!
//! The caller is Bridge, with a folder of its own. The path never comes from a client. What this
//! module still guards: a file manager may run a file it is given, so the path must be a folder;
//! there is no shell; and the program is not waited for. On Windows it is `explorer.exe` of the
//! Windows directory, found by the system call and not by `PATH`. On Linux it is `xdg-open` from
//! an absolute entry of `PATH`, and only in a graphical session.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

/// Whether this system can open a folder in a file manager: Windows, and Linux with `xdg-open`
/// and a graphical session.
#[cfg(not(target_os = "linux"))]
#[must_use]
pub const fn can_open_folders() -> bool {
    cfg!(windows)
}

/// Whether this system can open a folder in a file manager: Windows, and Linux with `xdg-open`
/// and a graphical session.
#[cfg(target_os = "linux")]
#[must_use]
pub fn can_open_folders() -> bool {
    xdg_open(
        std::env::var_os("PATH"),
        std::env::var_os("DISPLAY"),
        std::env::var_os("WAYLAND_DISPLAY"),
    )
    .is_some()
}

/// `xdg-open`, when there is a display to show the window on.
#[cfg(target_os = "linux")]
fn xdg_open(path: Option<OsString>, display: Option<OsString>, wayland: Option<OsString>) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt as _;

    if [display, wayland].iter().flatten().all(|value| value.is_empty()) {
        return None;
    }
    std::env::split_paths(&path?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("xdg-open"))
        .find(|file| std::fs::metadata(file).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0))
}

/// The one argument of `explorer.exe`: the path in quotes, because Explorer splits an unquoted
/// one on commas. A Windows path holds no quote, so there is nothing to escape.
#[cfg_attr(
    not(windows),
    allow(dead_code, reason = "used by the Windows launch; tested on every system")
)]
fn explorer_argument(dir: &Path) -> OsString {
    let mut argument = OsString::from("\"");
    argument.push(dir.as_os_str());
    argument.push("\"");
    argument
}

/// `explorer.exe` in the Windows directory.
#[cfg_attr(
    not(windows),
    allow(dead_code, reason = "used by the Windows launch; tested on every system")
)]
fn explorer_program(windows_dir: &Path) -> PathBuf {
    windows_dir.join("explorer.exe")
}

/// Checks that `dir` is an existing folder and returns its absolute path. A file is refused:
/// Explorer would run it.
fn existing_folder(dir: &Path) -> io::Result<PathBuf> {
    let absolute = std::path::absolute(dir)?;
    if std::fs::metadata(&absolute)?.is_dir() {
        Ok(absolute)
    } else {
        Err(io::Error::new(io::ErrorKind::NotADirectory, "not a folder"))
    }
}

/// Opens `dir` in the file manager. Fails when `dir` is not an existing folder. Never creates it.
/// Does not wait for the file manager and ignores how it ends.
///
/// # Errors
///
/// The folder is missing or is not a folder, or the file manager cannot be started. Without one
/// (another system, no `xdg-open`, no graphical session) the error is
/// [`io::ErrorKind::Unsupported`].
pub fn open_folder(dir: &Path) -> io::Result<()> {
    let absolute = existing_folder(dir)?;
    launch(&absolute)
}

/// The Windows directory, from the system and not from an environment variable.
#[cfg(windows)]
#[allow(unsafe_code, reason = "one Win32 call with a buffer on the stack")]
fn windows_directory() -> io::Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;

    use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;

    let mut buffer = [0_u16; 520];
    // SAFETY: the buffer is valid for its length, and the call writes at most that many units.
    let written = unsafe { GetSystemWindowsDirectoryW(Some(&mut buffer)) } as usize;
    if written == 0 || written >= buffer.len() {
        return Err(io::Error::other("cannot find the Windows directory"));
    }
    Ok(PathBuf::from(OsString::from_wide(&buffer[..written])))
}

#[cfg(windows)]
fn launch(absolute: &Path) -> io::Result<()> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    // The child is not waited for: Explorer hands the window to the running shell and exits.
    Command::new(explorer_program(&windows_directory()?))
        .raw_arg(explorer_argument(absolute))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
}

#[cfg(target_os = "linux")]
fn launch(absolute: &Path) -> io::Result<()> {
    let program = xdg_open(
        std::env::var_os("PATH"),
        std::env::var_os("DISPLAY"),
        std::env::var_os("WAYLAND_DISPLAY"),
    )
    .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "no xdg-open or no graphical session"))?;
    start(&program, absolute)
}

/// Starts `program` with the folder as its one argument, detached from the terminal, and waits for
/// it on a thread of its own so that no zombie stays.
#[cfg(target_os = "linux")]
fn start(program: &Path, folder: &Path) -> io::Result<()> {
    use std::os::unix::process::CommandExt as _;
    use std::process::{Command, Stdio};

    let mut child = Command::new(program)
        .arg(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    std::thread::Builder::new()
        .name("reap".to_owned())
        .spawn(move || drop(child.wait()))
        .map(drop)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn launch(_absolute: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "opening a folder is not supported here",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_comma_in_the_path_stays_inside_the_quotes() {
        let argument = explorer_argument(Path::new("C:\\Videos\\a,b\\Moonbase"));
        assert_eq!(argument, OsString::from("\"C:\\Videos\\a,b\\Moonbase\""));
    }

    #[test]
    fn the_program_is_explorer_in_the_windows_directory() {
        let program = explorer_program(Path::new("/win"));
        assert_eq!(program, Path::new("/win").join("explorer.exe"));
    }

    #[test]
    fn a_missing_folder_and_a_file_are_refused_and_nothing_is_made() {
        let root = tempfile::tempdir().expect("temp dir");
        let missing = root.path().join("not-yet");
        assert!(open_folder(&missing).is_err());
        assert!(!missing.exists(), "the folder is not created");
        let file = root.path().join("a.mkv");
        std::fs::write(&file, b"x").expect("file");
        let error = existing_folder(&file).expect_err("a file");
        assert_eq!(error.kind(), io::ErrorKind::NotADirectory);
        assert!(existing_folder(root.path()).expect("a folder").is_absolute());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn xdg_open_needs_an_executable_and_a_display() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().expect("temp dir");
        let program = root.path().join("xdg-open");
        std::fs::write(&program, "#!/bin/sh\n").expect("file");
        let path = || Some(std::env::join_paths([Path::new("relative"), root.path()]).expect("path"));
        let screen = || Some(OsString::from(":0"));
        assert_eq!(xdg_open(path(), screen(), None), None, "not executable");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("mode");
        assert_eq!(xdg_open(path(), screen(), None), Some(program.clone()));
        assert_eq!(xdg_open(path(), None, screen()), Some(program));
        assert_eq!(xdg_open(path(), None, None), None);
        assert_eq!(xdg_open(path(), Some(OsString::new()), None), None);
        assert_eq!(xdg_open(None, screen(), None), None);
    }

    /// The folder arrives as one argument, spaces and all, and no shell reads it.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_folder_is_the_one_argument() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().expect("temp dir");
        let program = root.path().join("open");
        std::fs::write(
            &program,
            "#!/bin/sh\nprintf '%s|' \"$@\" > \"$0.part\"\nmv \"$0.part\" \"$0.seen\"\n",
        )
        .expect("file");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("mode");
        let folder = root.path().join("a b; $(x)");
        start(&program, &folder).expect("started");
        let seen = root.path().join("open.seen");
        for _ in 0..200 {
            if seen.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert_eq!(
            std::fs::read_to_string(seen).expect("seen"),
            format!("{}|", folder.display())
        );
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    #[test]
    fn other_systems_cannot_open_a_folder() {
        assert!(!can_open_folders());
        let root = tempfile::tempdir().expect("temp dir");
        let error = open_folder(root.path()).expect_err("not supported");
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    }

    /// The program of the real code, without starting it.
    #[cfg(windows)]
    #[test]
    fn the_real_program_is_absolute_and_is_explorer() {
        let program = explorer_program(&windows_directory().expect("windows directory"));
        assert!(program.is_absolute(), "{program:?}");
        assert!(program.ends_with("explorer.exe"), "{program:?}");
        assert!(program.is_file(), "explorer.exe is there");
    }
}
