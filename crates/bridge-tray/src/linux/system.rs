//! `System` on `xdg-open`, the autostart entry and `systemctl`.

use std::ffi::OsString;
use std::io;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::api::{InstallKind, RunEntry, System};
use crate::linux::autostart;

/// Linux implementation of [`System`].
#[derive(Debug, Clone)]
pub struct LinuxSystem {
    /// The autostart folder, `None` when neither `XDG_CONFIG_HOME` nor `HOME` names one.
    autostart_dir: Option<PathBuf>,
    /// This process is the systemd user service.
    service: bool,
}

impl LinuxSystem {
    /// Production: the folders of the user and the cgroup of this process.
    pub fn new() -> Self {
        Self::with(
            autostart::directory(std::env::var_os("XDG_CONFIG_HOME"), std::env::var_os("HOME")),
            autostart::runs_as_service(),
        )
    }

    fn with(autostart_dir: Option<PathBuf>, service: bool) -> Self {
        Self { autostart_dir, service }
    }

    fn autostart_dir(&self) -> io::Result<&Path> {
        if self.service {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "systemd starts this Bridge"));
        }
        self.autostart_dir
            .as_deref()
            .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "no home folder"))
    }
}

impl Default for LinuxSystem {
    fn default() -> Self {
        Self::new()
    }
}

/// The running executable. After an update replaced the file, the kernel adds ` (deleted)` to the
/// path; the new file is at the path without it.
fn program() -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let text = exe.to_str().and_then(|text| text.strip_suffix(" (deleted)"));
    Ok(text.map_or_else(|| exe.clone(), PathBuf::from))
}

/// Starts `command` detached from the terminal and waits for it on a thread, so that no zombie
/// stays.
fn spawn_and_reap(mut command: Command) -> io::Result<()> {
    let mut child = command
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

impl System for LinuxSystem {
    fn open_url(&self, url: &str) -> io::Result<()> {
        // The caller checked the URL; this keeps anything else from becoming an option of xdg-open.
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a web address"));
        }
        let mut command = Command::new("xdg-open");
        command.arg(url);
        spawn_and_reap(command)
    }

    fn open_folder(&self, dir: &Path) -> io::Result<()> {
        bridge_platform::open_folder(dir)
    }

    fn install_kind(&self) -> InstallKind {
        let exe = program().unwrap_or_default();
        let dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
        match exe.to_str() {
            // Every copy can start at login. None replaces itself.
            Some(command) if !command.is_empty() => InstallKind::Installed {
                app_id: "moonbase-bridge".to_owned(),
                dir,
                run: RunEntry {
                    name: "moonbase-bridge".to_owned(),
                    command: command.to_owned(),
                },
                updatable: false,
            },
            _ => InstallKind::Portable { dir },
        }
    }

    fn autostart(&self, run: &RunEntry) -> io::Result<bool> {
        autostart::is_on(self.autostart_dir()?, &run.command)
    }

    fn set_autostart(&self, run: &RunEntry, on: bool) -> io::Result<()> {
        autostart::set(self.autostart_dir()?, &run.command, on)
    }

    fn start_installer(&self, _setup: &Path, _args: &str) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Bridge never installs on Linux",
        ))
    }

    fn relaunch(&self) -> io::Result<()> {
        if self.service {
            // A child of the service dies with it; systemd has to do the restart.
            let status = Command::new("systemctl")
                .args(["--user", "--no-block", "restart", autostart::UNIT])
                .stdin(Stdio::null())
                .status()?;
            return if status.success() {
                Ok(())
            } else {
                Err(io::Error::other(format!("systemctl ended with {status}")))
            };
        }
        let args: Vec<OsString> = std::env::args_os()
            .skip(1)
            .filter(|arg| arg != autostart::FLAG)
            .collect();
        Command::new(program()?)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run() -> RunEntry {
        RunEntry {
            name: "moonbase-bridge".to_owned(),
            command: "/usr/bin/moonbase-bridge".to_owned(),
        }
    }

    #[test]
    fn every_copy_may_start_at_login_and_none_installs() {
        let system = LinuxSystem::with(None, false);
        assert!(matches!(
            system.install_kind(),
            InstallKind::Installed { updatable: false, .. }
        ));
        assert!(system.start_installer(Path::new("/x"), "").is_err());
    }

    #[test]
    fn a_service_has_no_autostart_switch() {
        let dir = tempfile::tempdir().expect("temp dir");
        let service = LinuxSystem::with(Some(dir.path().to_owned()), true);
        let error = service.autostart(&run()).expect_err("no switch");
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        assert!(service.set_autostart(&run(), true).is_err());
        let desktop = LinuxSystem::with(Some(dir.path().to_owned()), false);
        desktop.set_autostart(&run(), true).expect("written");
        assert!(desktop.autostart(&run()).expect("read"));
    }

    #[test]
    fn only_web_addresses_are_opened() {
        let system = LinuxSystem::with(None, false);
        for url in ["--version", "/etc/passwd", "file:///etc"] {
            assert!(system.open_url(url).is_err(), "{url}");
        }
    }
}
