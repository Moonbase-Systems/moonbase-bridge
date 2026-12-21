//! The update state machine and the commands, as an async task.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, watch};

use crate::api::{Command, Exit, FailReason, Fetch, Live, Status, System, Ui};
use crate::release::AllowList;

/// Settings of the controller.
#[derive(Debug, Clone)]
pub struct ControllerConfig {
    /// Running version.
    pub version: String,
    /// First `--origin`, opened by "Open MoonBase Studio".
    pub studio_url: Option<String>,
    /// Logs folder.
    pub log_dir: PathBuf,
    /// Folder for downloaded installers.
    pub update_dir: PathBuf,
    /// Automatic checks on.
    pub auto_check: bool,
    /// Delay of the first automatic check.
    pub first_check_after: Duration,
    /// Process id, for the installer's `/WAITPID`.
    pub pid: u32,
    /// `x64` or `arm64`.
    pub arch: String,
    /// URL allow-list.
    pub allow: AllowList,
}

/// The running controller.
#[derive(Debug)]
pub struct ControllerHandle {
    #[allow(dead_code, reason = "used by the controller task once it exists")]
    exit_tx: watch::Sender<Option<Exit>>,
    exit_rx: watch::Receiver<Option<Exit>>,
}

impl ControllerHandle {
    /// Watch that turns `Some` when the process should leave.
    pub fn exit(&self) -> watch::Receiver<Option<Exit>> {
        self.exit_rx.clone()
    }

    /// Reports that Bridge did not start.
    pub fn fail(&self, reason: FailReason) {
        let _ = reason;
    }
}

/// Entry point of the controller.
#[derive(Debug)]
pub struct Controller;

impl Controller {
    /// Starts the task; it ends when `commands` closes.
    pub fn spawn(
        config: ControllerConfig,
        ui: Arc<dyn Ui>,
        system: Arc<dyn System>,
        fetch: Arc<dyn Fetch>,
        commands: mpsc::UnboundedReceiver<Command>,
        live: watch::Receiver<Live>,
        status: watch::Receiver<Status>,
    ) -> ControllerHandle {
        let _ = (config, ui, system, fetch, commands, live, status);
        let (exit_tx, exit_rx) = watch::channel(None);
        ControllerHandle { exit_tx, exit_rx }
    }
}
