//! `System` on the registry, `ShellExecuteW` and `CreateProcess`.

use std::io;
use std::path::Path;

use crate::api::{InstallKind, RunEntry, System};

/// Windows implementation of [`System`].
#[derive(Debug, Clone, Default)]
pub struct WinSystem {
    /// Registry key under HKCU that replaces `Software` in tests; `None` in production.
    pub registry_base: Option<String>,
}

impl WinSystem {
    /// Production: the real `Run`, `StartupApproved` and `Uninstall` keys.
    pub fn new() -> Self {
        Self::default()
    }

    /// Tests: the same keys under `base` (for example `Software\MoonBase\Bridge\tests\1-1`).
    pub fn with_registry_base(base: &str) -> Self {
        Self {
            registry_base: Some(base.to_owned()),
        }
    }
}

impl System for WinSystem {
    fn open_url(&self, url: &str) -> io::Result<()> {
        let _ = url;
        Err(io::Error::other("not implemented"))
    }

    fn open_folder(&self, dir: &Path) -> io::Result<()> {
        bridge_platform::open_folder(dir)
    }

    fn install_kind(&self) -> InstallKind {
        InstallKind::Portable {
            dir: std::path::PathBuf::new(),
        }
    }

    fn autostart(&self, run: &RunEntry) -> io::Result<bool> {
        let _ = run;
        Ok(false)
    }

    fn set_autostart(&self, run: &RunEntry, on: bool) -> io::Result<()> {
        let _ = (run, on);
        Err(io::Error::other("not implemented"))
    }

    fn start_installer(&self, setup: &Path, args: &str) -> io::Result<()> {
        let _ = (setup, args);
        Err(io::Error::other("not implemented"))
    }

    fn relaunch(&self) -> io::Result<()> {
        Err(io::Error::other("not implemented"))
    }
}
