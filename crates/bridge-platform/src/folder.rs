//! Opens a folder in the file manager of the machine (`recording.openFolder`).
//!
//! The caller is Bridge, with a folder of its own. The path never comes from a client. What this
//! module still guards: Explorer runs a file it is given, so the path must be a folder; the
//! program is `explorer.exe` of the Windows directory, found by the system call and not by `PATH`;
//! there is no shell; and Explorer is not waited for.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

/// Whether this system can open a folder in a file manager. Only Windows can for now.
#[must_use]
pub const fn can_open_folders() -> bool {
    cfg!(windows)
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

/// Opens `dir` in Explorer. Fails when `dir` is not an existing folder. Never creates it. Does not
/// wait for Explorer and ignores how it ends.
///
/// # Errors
///
/// The folder is missing or is not a folder, or Explorer cannot be started. Other systems than
/// Windows give [`io::ErrorKind::Unsupported`].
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

#[cfg(not(windows))]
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
        let argument = explorer_argument(Path::new("C:\\Videos\\a,b\\MoonBase"));
        assert_eq!(argument, OsString::from("\"C:\\Videos\\a,b\\MoonBase\""));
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

    #[cfg(not(windows))]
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
