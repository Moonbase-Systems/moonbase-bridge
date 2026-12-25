//! The program of the browser engine as it was when Bridge started.

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

/// `moonbase-bridge-browser`, held open.
///
/// An upgrade puts a new file in the place of the old one while Bridge runs, and Bridge starts the
/// helper again and again: with the first page, after a pause, after a crash. The two speak a format
/// that belongs to one version, so Bridge keeps the file it came with and runs that one. The engine
/// starts its own processes from `/proc/self/exe`, which is the same file.
#[derive(Debug, Clone)]
pub struct HelperProgram {
    path: PathBuf,
    file: Arc<File>,
}

impl HelperProgram {
    /// Opens the program. Fails when there is none.
    pub fn open(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        let file = File::open(&path)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "it is not a file"));
        }
        Ok(Self {
            path,
            file: Arc::new(file),
        })
    }

    /// A script in the place of the program. Its interpreter opens the path after the start, so this
    /// descriptor stays open there.
    #[cfg(test)]
    pub(crate) fn open_script(path: impl Into<PathBuf>) -> io::Result<Self> {
        let program = Self::open(path)?;
        rustix::io::fcntl_setfd(&program.file, rustix::io::FdFlags::empty())?;
        Ok(program)
    }

    /// Where it was.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Runs the file that is held, under its own name. The descriptor closes when the program starts:
    /// the new process opens the path while it still has it.
    pub(crate) fn command(&self) -> Command {
        let mut command = Command::new(format!("/proc/self/fd/{}", self.file.as_raw_fd()));
        command.arg0(&self.path);
        command
    }

    /// Whether another file is in its place by now, or none.
    pub(crate) fn was_replaced(&self) -> bool {
        let number = |meta: io::Result<std::fs::Metadata>| meta.ok().map(|meta| (meta.dev(), meta.ino()));
        number(std::fs::metadata(&self.path)) != number(self.file.metadata())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn put(path: &Path, from: &str) {
        let part = path.with_extension("new");
        std::fs::copy(from, &part).unwrap();
        std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::rename(&part, path).unwrap();
    }

    #[test]
    fn an_upgrade_does_not_change_the_program_that_runs() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("helper");
        assert!(HelperProgram::open(&path).is_err());
        put(&path, "/bin/sh");
        let program = HelperProgram::open(&path).unwrap();
        let old_runs = || program.command().args(["-c", "exit 7"]).status().unwrap().code() == Some(7);
        assert!(!program.was_replaced());
        assert!(old_runs());

        put(&path, "/bin/cat");
        assert!(program.was_replaced());
        assert!(old_runs(), "the new file ran");
        std::fs::remove_file(&path).unwrap();
        assert!(old_runs(), "the old file is gone");
        assert!(program.was_replaced());
    }
}
