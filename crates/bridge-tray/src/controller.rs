//! The update state machine and the commands, as an async task.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tokio::sync::{mpsc, watch};

use crate::api::{
    Command, Control, Exit, FailReason, Fetch, InstallKind, Live, Notice, Status, System, TrayView, Ui, UpdateView,
};
use crate::download::{self, Verified};
use crate::install;
use crate::release::{self, AllowList};
use crate::schedule;
use crate::update::{self, CheckOutcome, InstallFailure, UpdateError, UpdateEvent, UpdateState};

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

/// Something that finished in the background, or came from the handle.
#[derive(Debug)]
enum Internal {
    CheckDone {
        manual: bool,
        result: Result<CheckOutcome, UpdateError>,
    },
    Progress(u8),
    DownloadDone(Result<Verified, UpdateError>),
    InstallDone(InstallOutcome),
    Fail(FailReason),
}

/// How the attempt to start the installer ended.
#[derive(Debug, Clone, Copy)]
enum InstallOutcome {
    Started,
    /// A stream or recording began meanwhile; nothing was started.
    Deferred,
    Failed(InstallFailure),
}

/// The running controller.
#[derive(Debug)]
pub struct ControllerHandle {
    exit_rx: watch::Receiver<Option<Exit>>,
    internal_tx: mpsc::UnboundedSender<Internal>,
}

impl ControllerHandle {
    /// Watch that turns `Some` when the process should leave. It also reports a closed channel
    /// (`changed()` fails) when the controller ended without an exit value.
    pub fn exit(&self) -> watch::Receiver<Option<Exit>> {
        self.exit_rx.clone()
    }

    /// Reports that Bridge did not start: the view shows the error and a balloon says so. The
    /// controller keeps running, so Quit and Restart still work.
    pub fn fail(&self, reason: FailReason) {
        let _ = self.internal_tx.send(Internal::Fail(reason));
    }
}

/// Entry point of the controller.
#[derive(Debug)]
pub struct Controller;

impl Controller {
    /// Starts the task on the current tokio runtime; it ends when `commands` closes or an exit
    /// value is set.
    #[allow(
        clippy::too_many_arguments,
        reason = "the agreed wiring of the tray, one argument per part"
    )]
    pub fn spawn(
        config: ControllerConfig,
        ui: Arc<dyn Ui>,
        system: Arc<dyn System>,
        fetch: Arc<dyn Fetch>,
        control: Arc<dyn Control>,
        commands: mpsc::UnboundedReceiver<Command>,
        live: watch::Receiver<Live>,
        status: watch::Receiver<Status>,
    ) -> ControllerHandle {
        let (exit_tx, exit_rx) = watch::channel(None);
        let (internal_tx, internal_rx) = mpsc::unbounded_channel();
        let kind = system.install_kind();
        let autostart = match &kind {
            InstallKind::Installed { run, .. } => match system.autostart(run) {
                Ok(on) => Some(on),
                // Something else starts this copy, or it cannot be started at login.
                Err(error) if error.kind() == std::io::ErrorKind::Unsupported => None,
                Err(error) => {
                    tracing::warn!(%error, "could not read the autostart setting");
                    Some(false)
                }
            },
            InstallKind::Portable { .. } => None,
        };
        let core = Core {
            state: UpdateState::new(&config.version),
            clock: Clock::new(),
            config,
            ui,
            system,
            fetch,
            control,
            kind,
            live,
            status,
            autostart,
            failed: None,
            verified: None,
            last_attempt: None,
            failures: 0,
            floor: None,
            internal_tx: internal_tx.clone(),
            exit_tx,
            pushed: None,
            done: false,
        };
        tokio::spawn(core.run(commands, internal_rx));
        ControllerHandle { exit_rx, internal_tx }
    }
}

/// Wall clock; in tests it follows tokio's paused time.
#[derive(Debug)]
struct Clock {
    start: SystemTime,
    #[cfg(test)]
    began: tokio::time::Instant,
}

impl Clock {
    fn new() -> Self {
        Self {
            start: SystemTime::now(),
            #[cfg(test)]
            began: tokio::time::Instant::now(),
        }
    }

    #[cfg(test)]
    fn now(&self) -> SystemTime {
        self.start + self.began.elapsed()
    }

    #[cfg(not(test))]
    #[allow(clippy::unused_self, reason = "same signature as the test clock")]
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// Runs `work` on a blocking thread and logs a failure; nothing waits for it.
fn background(what: &'static str, work: impl FnOnce() -> std::io::Result<()> + Send + 'static) {
    tokio::task::spawn_blocking(move || {
        if let Err(error) = work() {
            tracing::warn!(%error, "{what} failed");
        }
    });
}

struct Core {
    config: ControllerConfig,
    ui: Arc<dyn Ui>,
    system: Arc<dyn System>,
    fetch: Arc<dyn Fetch>,
    control: Arc<dyn Control>,
    kind: InstallKind,
    state: UpdateState,
    clock: Clock,
    live: watch::Receiver<Live>,
    status: watch::Receiver<Status>,
    autostart: Option<bool>,
    failed: Option<FailReason>,
    /// The installer that passed the checks, while the view says `Downloaded`.
    verified: Option<Verified>,
    last_attempt: Option<SystemTime>,
    failures: u32,
    /// No automatic check before this time (rate limit).
    floor: Option<SystemTime>,
    internal_tx: mpsc::UnboundedSender<Internal>,
    exit_tx: watch::Sender<Option<Exit>>,
    pushed: Option<TrayView>,
    done: bool,
}

impl Core {
    async fn run(
        mut self,
        mut commands: mpsc::UnboundedReceiver<Command>,
        mut internal_rx: mpsc::UnboundedReceiver<Internal>,
    ) {
        let dir = self.config.update_dir.clone();
        let _ = tokio::task::spawn_blocking(move || download::cleanup(&dir)).await;
        let (mut live_open, mut status_open) = (true, true);
        self.refresh();
        while !self.done {
            self.auto_check();
            self.refresh();
            let wait = self.wait();
            tokio::select! {
                command = commands.recv() => if let Some(command) = command {
                    self.command(command);
                } else {
                    tracing::debug!("the tray is gone; the controller ends");
                    return;
                },
                Some(event) = internal_rx.recv() => self.internal(event),
                result = self.live.changed(), if live_open => live_open = result.is_ok(),
                result = self.status.changed(), if status_open => status_open = result.is_ok(),
                () = tokio::time::sleep(wait) => {}
            }
        }
        self.refresh();
    }

    fn live(&self) -> Live {
        *self.live.borrow()
    }

    fn updatable(&self) -> bool {
        matches!(self.kind, InstallKind::Installed { updatable: true, .. })
    }

    fn view(&self) -> TrayView {
        let update = match &self.state.view {
            UpdateView::Available { version, install } => UpdateView::Available {
                version: version.clone(),
                install: *install && self.updatable(),
            },
            other => other.clone(),
        };
        TrayView {
            version: self.config.version.clone(),
            portable: matches!(self.kind, InstallKind::Portable { .. }),
            status: self.failed.map_or_else(|| *self.status.borrow(), Status::Failed),
            live: self.live(),
            update,
            autostart: self.autostart,
        }
    }

    /// Pushes the view to the tray when it differs from the last one.
    fn refresh(&mut self) {
        let view = self.view();
        if self.pushed.as_ref() != Some(&view) {
            self.pushed = Some(view.clone());
            self.ui.set_view(view);
        }
    }

    fn notify(&self, notice: Option<Notice>) {
        if let Some(notice) = notice {
            self.ui.notify(notice);
        }
    }

    fn apply(&mut self, event: UpdateEvent) {
        let live = self.live();
        let notice = self.state.apply(event, live);
        self.notify(notice);
    }

    fn exit(&mut self, exit: Exit) {
        self.exit_tx.send_replace(Some(exit));
        self.done = true;
    }

    // Schedule

    fn due(&self) -> Option<SystemTime> {
        if !self.config.auto_check {
            return None;
        }
        let base = match self.last_attempt {
            None => self.clock.start + self.config.first_check_after,
            Some(_) => schedule::next_check(self.clock.now(), self.last_attempt, self.failures, true)?,
        };
        Some(self.floor.map_or(base, |floor| base.max(floor)))
    }

    fn wait(&self) -> Duration {
        let tick = Duration::from_secs(schedule::TICK_SECS);
        match self.due() {
            Some(due) if self.state.can_check() => due.duration_since(self.clock.now()).unwrap_or_default().min(tick),
            _ => tick,
        }
    }

    fn auto_check(&mut self) {
        if self.due().is_some_and(|due| due <= self.clock.now()) {
            self.start_check(false);
        }
    }

    // Checks

    fn start_check(&mut self, manual: bool) {
        if !self.state.can_check() {
            tracing::debug!(manual, "a check is already under way or an install is in progress");
            return;
        }
        self.apply(UpdateEvent::CheckStarted { manual });
        let fetch = Arc::clone(&self.fetch);
        let allow = self.config.allow.clone();
        let (current, arch) = (self.config.version.clone(), self.config.arch.clone());
        let tx = self.internal_tx.clone();
        tokio::task::spawn_blocking(move || {
            let result = update::check(&*fetch, &allow, &current, &arch);
            let _ = tx.send(Internal::CheckDone { manual, result });
        });
    }

    fn check_done(&mut self, manual: bool, result: Result<CheckOutcome, UpdateError>) {
        let now = self.clock.now();
        self.last_attempt = Some(now);
        match &result {
            Ok(_) => {
                self.failures = 0;
                self.floor = None;
            }
            Err(error) => {
                tracing::warn!(%error, manual, "update check failed");
                self.failures = self.failures.saturating_add(1);
                if let UpdateError::RateLimited(wait) = error {
                    self.floor = Some(now + *wait);
                }
            }
        }
        self.apply(UpdateEvent::CheckFinished { manual, result });
    }

    // Install

    fn install(&mut self) {
        if self.live().any() {
            tracing::info!("install refused while a stream or recording is live");
            return;
        }
        if !self.updatable() {
            self.open_release_page();
            return;
        }
        match self.state.view {
            UpdateView::Available { .. } => self.start_download(),
            UpdateView::Downloaded { .. } => self.start_install(),
            _ => tracing::debug!("install click ignored in this state"),
        }
    }

    fn start_download(&mut self) {
        let Some(plan) = self.state.plan.clone() else {
            return;
        };
        let Some(size) = plan.setup.as_ref().map(|setup| setup.size) else {
            return;
        };
        self.apply(UpdateEvent::Progress(0));
        let fetch = Arc::clone(&self.fetch);
        let allow = self.config.allow.clone();
        let dir = self.config.update_dir.clone();
        let tx = self.internal_tx.clone();
        tokio::task::spawn_blocking(move || {
            let mut last = 0_u8;
            let mut progress = |bytes: u64| {
                let percent = u8::try_from(bytes.min(size).saturating_mul(100) / size.max(1)).unwrap_or(100);
                let step = percent / 2 * 2;
                if step != last {
                    last = step;
                    let _ = tx.send(Internal::Progress(step));
                }
            };
            let result = download::download_verified(&*fetch, &allow, &plan, &dir, &mut progress);
            let _ = tx.send(Internal::DownloadDone(result));
        });
    }

    fn download_done(&mut self, result: Result<Verified, UpdateError>) {
        match result {
            Ok(file) => {
                self.verified = Some(file);
                self.apply(UpdateEvent::Downloaded);
                if self.live().any() {
                    tracing::info!("update downloaded; it waits for the end of the stream or recording");
                } else {
                    self.start_install();
                }
            }
            Err(error) => {
                tracing::warn!(%error, "update download failed");
                let failure = if matches!(error, UpdateError::Verify(_)) {
                    InstallFailure::Verify
                } else {
                    InstallFailure::Download
                };
                self.apply(UpdateEvent::InstallFailed(failure));
            }
        }
    }

    fn start_install(&mut self) {
        let (Some(file), InstallKind::Installed { dir, .. }) = (self.verified.clone(), &self.kind) else {
            self.apply(UpdateEvent::InstallFailed(InstallFailure::Installer));
            return;
        };
        let dir = dir.clone();
        let pid = self.config.pid;
        let system = Arc::clone(&self.system);
        let live = self.live.clone();
        let tx = self.internal_tx.clone();
        self.apply(UpdateEvent::InstallStarted);
        tokio::task::spawn_blocking(move || {
            let outcome = (|| {
                if let Err(error) = download::reverify(&file) {
                    tracing::warn!(%error, "the downloaded installer changed");
                    return InstallOutcome::Failed(InstallFailure::Verify);
                }
                // Right before the start: a stream may have begun while the file was read.
                if live.borrow().any() {
                    return InstallOutcome::Deferred;
                }
                let args = match install::installer_arguments(pid, &dir) {
                    Ok(args) => args,
                    Err(error) => {
                        tracing::warn!(%error, "no installer arguments");
                        return InstallOutcome::Failed(InstallFailure::Installer);
                    }
                };
                match system.start_installer(&file.path, &args) {
                    Ok(()) => InstallOutcome::Started,
                    Err(error) => {
                        tracing::warn!(%error, "the installer did not start");
                        InstallOutcome::Failed(InstallFailure::Installer)
                    }
                }
            })();
            let _ = tx.send(Internal::InstallDone(outcome));
        });
    }

    fn install_done(&mut self, outcome: InstallOutcome) {
        match outcome {
            InstallOutcome::Started => self.exit(Exit::Update),
            InstallOutcome::Deferred => self.apply(UpdateEvent::Downloaded),
            InstallOutcome::Failed(failure) => {
                self.verified = None;
                self.apply(UpdateEvent::InstallFailed(failure));
            }
        }
    }

    // Commands

    fn open_release_page(&self) {
        let url = self
            .state
            .plan
            .as_ref()
            .map(|plan| plan.release_url.clone())
            .filter(|url| install::release_page_ok(url))
            .unwrap_or_else(|| format!("https://github.com/{}/releases/latest", release::repo_path()));
        let system = Arc::clone(&self.system);
        background("opening the release page", move || system.open_url(&url));
    }

    fn open_studio(&self) {
        match self.config.studio_url.as_deref() {
            Some(url) if install::studio_url_ok(url) => {
                let (system, url) = (Arc::clone(&self.system), url.to_owned());
                background("opening Studio", move || system.open_url(&url));
            }
            Some(url) => tracing::warn!(url, "the Studio address is not opened: not https or loopback"),
            None => tracing::warn!("no Studio address to open"),
        }
    }

    fn toggle_autostart(&mut self) {
        let InstallKind::Installed { run, .. } = &self.kind else {
            return;
        };
        let current = self.system.autostart(run).unwrap_or_else(|error| {
            tracing::warn!(%error, "could not read the autostart setting");
            false
        });
        if let Err(error) = self.system.set_autostart(run, !current) {
            tracing::warn!(%error, "could not change the autostart setting");
        }
        self.autostart = Some(self.system.autostart(run).unwrap_or(current));
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::OpenStudio => self.open_studio(),
            Command::CheckForUpdates => self.start_check(true),
            Command::InstallUpdate => self.install(),
            Command::OpenReleasePage => self.open_release_page(),
            Command::OpenLogs => {
                let (system, dir) = (Arc::clone(&self.system), self.config.log_dir.clone());
                background("opening the logs folder", move || system.open_folder(&dir));
            }
            Command::ToggleAutostart => self.toggle_autostart(),
            Command::Restart => self.exit(Exit::Restart),
            Command::Quit | Command::SessionEnding => self.exit(Exit::Quit),
            Command::StopStream => {
                self.control.stop_stream();
                tracing::info!(what = "stream", "stopped from the tray");
            }
            Command::StopRecording => {
                self.control.stop_recording();
                tracing::info!(what = "recording", "stopped from the tray");
            }
        }
    }

    fn internal(&mut self, event: Internal) {
        match event {
            Internal::CheckDone { manual, result } => self.check_done(manual, result),
            Internal::Progress(percent) => self.apply(UpdateEvent::Progress(percent)),
            Internal::DownloadDone(result) => self.download_done(result),
            Internal::InstallDone(outcome) => self.install_done(outcome),
            Internal::Fail(reason) => {
                self.failed = Some(reason);
                self.ui.notify(Notice::StartFailed(reason));
            }
        }
    }
}
