//! Where the `ffmpeg` executable is.

use std::env;
use std::path::{Path, PathBuf};

/// `ffmpeg.exe` on Windows, `ffmpeg` elsewhere.
pub const EXE_NAME: &str = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };

/// Finds `ffmpeg`: the explicit path, then next to the Bridge executable, then `PATH`.
///
/// An explicit path that is not a file returns `None`. The caller logs it, and Bridge does not
/// silently use another `ffmpeg`.
pub fn locate(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = explicit {
        return path.is_file().then(|| path.to_owned());
    }
    let beside = env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(EXE_NAME)));
    beside.filter(|path| path.is_file()).or_else(|| on_path(EXE_NAME))
}

fn on_path(name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_explicit_path_that_is_missing_finds_nothing() {
        assert_eq!(locate(Some(Path::new("/definitely/not/ffmpeg"))), None);
    }

    #[test]
    fn an_explicit_file_is_used() {
        let exe = env::current_exe().expect("test binary");
        assert_eq!(locate(Some(&exe)), Some(exe));
    }
}
