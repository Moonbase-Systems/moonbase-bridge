//! The tray icon, the update flow and the way they reach Bridge (Windows and Linux).
//!
//! `Desktop` owns the tray, the controller and the two watches the controller reads (what is live,
//! and the server's status). What differs between the two systems is in the `os` module; elsewhere
//! `start` finds nothing to start and Bridge behaves as without a tray.

use std::future::pending;

use bridge_contract::{RecordingState, SessionState};
use bridge_tray::api::{Exit, FailReason, Live};
use tokio::sync::watch;

use crate::benchmark;

/// What the start of the desktop part found.
pub(crate) enum Started {
    /// Another Bridge on this port has a tray; it was told, and this process should exit.
    #[cfg_attr(
        not(any(windows, target_os = "linux")),
        allow(dead_code, reason = "only a tray finds a running Bridge")
    )]
    AlreadyRunning,
    /// The tray, or `None` when there is none (no tray wanted, none on this system, or it did not start).
    Desktop(Option<Desktop>),
}

/// What is live: the rule of `benchmark::busy`. A session that is running or stopping is a stream;
/// a recording that is starting, running or stopping is a recording.
#[cfg_attr(
    not(any(windows, target_os = "linux")),
    allow(dead_code, reason = "only a tray reads it")
)]
pub(crate) const fn live_of(session: SessionState, recording: RecordingState) -> Live {
    Live {
        streaming: benchmark::busy(session, RecordingState::Idle).is_some(),
        recording: benchmark::busy(SessionState::Ready, recording).is_some(),
    }
}

/// Why Bridge did not start, as the tray says it: a busy port (`AddrInUse`, or `WSAEACCES` when
/// another program holds the port exclusively), or anything else.
pub(crate) fn fail_reason(error: &anyhow::Error) -> FailReason {
    const WSAEACCES: i32 = 10013;
    for cause in error.chain() {
        if let Some(bridge_server::BindError::Listen { port, source }) = cause.downcast_ref() {
            let busy = source.kind() == std::io::ErrorKind::AddrInUse || source.raw_os_error() == Some(WSAEACCES);
            return if busy {
                FailReason::PortBusy { port: *port }
            } else {
                FailReason::Other
            };
        }
    }
    FailReason::Other
}

/// Waits for the controller to ask for an exit. Never returns without a tray, and when the
/// controller ended without an exit value (the tray is gone): Bridge keeps serving.
pub(crate) async fn wait_for_exit(exit: Option<watch::Receiver<Option<Exit>>>) -> Exit {
    match exit {
        Some(mut exit) => match next_exit(&mut exit).await {
            Some(value) => value,
            None => pending().await,
        },
        None => pending().await,
    }
}

/// The next exit value, or `None` when the controller is gone.
async fn next_exit(exit: &mut watch::Receiver<Option<Exit>>) -> Option<Exit> {
    loop {
        if let Some(value) = *exit.borrow_and_update() {
            return Some(value);
        }
        if exit.changed().await.is_err() {
            return None;
        }
    }
}

#[cfg(any(windows, target_os = "linux"))]
pub(crate) use imp::Desktop;
#[cfg(not(any(windows, target_os = "linux")))]
pub(crate) use stub::Desktop;

#[cfg(not(any(windows, target_os = "linux")))]
mod stub {
    use bridge_server::Connections;
    use bridge_tray::api::{Exit, FailReason};
    use tokio::sync::watch;

    use super::Started;
    use crate::SessionSlot;
    use crate::cli::Cli;

    /// There is no tray here.
    #[derive(Debug)]
    pub(crate) enum Desktop {}

    impl Desktop {
        pub(crate) fn start(_cli: &Cli, _log_dir: &std::path::Path, _slot: &SessionSlot) -> Started {
            Started::Desktop(None)
        }

        pub(crate) fn server_started(&self, _port: u16, _connections: Connections, _slot: &SessionSlot) {
            match *self {}
        }

        pub(crate) fn exit_watch(&self) -> watch::Receiver<Option<Exit>> {
            match *self {}
        }

        pub(crate) fn stopping(&self) {
            match *self {}
        }

        pub(crate) fn fail(&self, _reason: FailReason) {
            match *self {}
        }

        pub(crate) fn wait_for_exit(&self) -> std::future::Ready<Exit> {
            match *self {}
        }

        pub(crate) fn finish(self, _exit: Exit) {
            match self {}
        }
    }
}

/// The Windows tray, HTTP client and system access, and how a running Bridge is found.
#[cfg(windows)]
mod os {
    use bridge_tray::api::{Command, TrayView};
    pub(super) use bridge_tray::win::http::WinFetch as HttpFetch;
    pub(super) use bridge_tray::win::system::WinSystem as OsSystem;
    pub(super) use bridge_tray::win::tray::Tray;
    use bridge_tray::win::tray::{TrayConfig, poke_running};
    use tokio::sync::mpsc::UnboundedSender;

    use super::imp::Settings;
    use crate::cli::Cli;

    /// Nothing to hold: the tray window is the claim.
    pub(super) type Claim = ();

    /// `None` when another Bridge on the port has a tray; it was told.
    pub(super) fn claim(cli: &Cli) -> Option<Claim> {
        (!poke_running(cli.port)).then_some(())
    }

    pub(super) fn tray(
        settings: &Settings,
        initial: TrayView,
        commands: UnboundedSender<Command>,
    ) -> std::io::Result<Tray> {
        let config = TrayConfig {
            port: settings.port,
            hidden: settings.hidden,
            language: settings.language,
        };
        Tray::start(config, initial, commands)
    }
}

/// The Linux tray, HTTP client and system access, and how a running Bridge is found.
#[cfg(target_os = "linux")]
mod os {
    use bridge_tray::api::{Command, TrayView};
    use bridge_tray::linux::autostart;
    pub(super) use bridge_tray::linux::http::LinuxFetch as HttpFetch;
    use bridge_tray::linux::instance::{self, Instance};
    pub(super) use bridge_tray::linux::system::LinuxSystem as OsSystem;
    pub(super) use bridge_tray::linux::tray::Tray;
    use bridge_tray::linux::tray::TrayConfig;
    use tokio::sync::mpsc::UnboundedSender;

    use super::imp::Settings;
    use crate::cli::Cli;

    /// The held name of the port; `None` when it cannot be held.
    pub(super) type Claim = Option<Instance>;

    /// `None` when another Bridge on the port has a tray. It is told, unless this start is the
    /// automatic one of a login or of systemd, which leaves quietly.
    pub(super) fn claim(cli: &Cli) -> Option<Claim> {
        // Port 0 is any free port: there is nothing to share.
        if cli.port == 0 {
            return Some(None);
        }
        match instance::claim(cli.port, !cli.autostarted && !autostart::runs_as_service()) {
            Ok(instance::Claim::First(instance)) => Some(Some(instance)),
            Ok(instance::Claim::Running) => None,
            Err(error) => {
                tracing::warn!(%error, "cannot tell whether Bridge runs already");
                Some(None)
            }
        }
    }

    #[expect(clippy::unnecessary_wraps, reason = "the Windows tray can fail to start")]
    pub(super) fn tray(
        settings: &Settings,
        initial: TrayView,
        commands: UnboundedSender<Command>,
    ) -> std::io::Result<Tray> {
        let config = TrayConfig {
            hidden: settings.hidden,
            language: settings.language,
        };
        Ok(Tray::start(config, initial, commands))
    }
}

#[cfg(any(windows, target_os = "linux"))]
mod imp {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use bridge_contract::{ClientFrame, Empty, RequestId};
    use bridge_server::Connections;
    use bridge_tray::api::{Control, Exit, FailReason, Language, Live, Notice, Status, System, TrayView, Ui};
    use bridge_tray::controller::{Controller, ControllerConfig, ControllerHandle};
    use bridge_tray::release::AllowList;
    use tokio::sync::{mpsc, watch};
    use tokio::task::JoinHandle;

    use super::os::{self, HttpFetch, OsSystem, Tray};
    use super::{Started, live_of, next_exit};
    use crate::cli::Cli;
    use crate::{Session, SessionSlot, logging};

    /// First automatic update check after the start.
    const FIRST_CHECK_AFTER: Duration = Duration::from_secs(120);
    /// How often the number of Studio connections is read.
    const POLL: Duration = Duration::from_secs(1);

    /// What the desktop part needs, apart from the process itself.
    #[derive(Debug, Clone)]
    pub(super) struct Settings {
        pub(super) port: u16,
        pub(super) hidden: bool,
        pub(super) language: Option<Language>,
        pub(super) studio_url: Option<String>,
        pub(super) log_dir: PathBuf,
        pub(super) update_dir: PathBuf,
        pub(super) auto_check: bool,
    }

    impl Settings {
        fn from_cli(cli: &Cli, log_dir: &Path) -> Self {
            // A hidden tray is a test: it keeps its downloads out of the owner's folder.
            let update_dir = if cli.tray_hidden {
                Ok(log_dir.join("updates"))
            } else {
                logging::update_dir()
            }
            .unwrap_or_else(|_| log_dir.join("updates"));
            Self {
                port: cli.port,
                hidden: cli.tray_hidden,
                language: None,
                studio_url: cli.origins.first().cloned(),
                log_dir: log_dir.to_owned(),
                update_dir,
                auto_check: !cli.no_update_check,
            }
        }
    }

    /// The tray as the controller's `Ui`. The tray can be taken out and dropped while the
    /// controller still holds this.
    #[derive(Debug, Default)]
    struct SharedTray(Mutex<Option<Tray>>);

    impl Ui for SharedTray {
        fn set_view(&self, view: TrayView) {
            if let Some(tray) = self.0.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
                tray.set_view(view);
            }
        }

        fn notify(&self, notice: Notice) {
            if let Some(tray) = self.0.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
                tray.notify(notice);
            }
        }
    }

    /// Stops a stream or a recording the way Studio does: the same command, into the same session.
    /// The tray thread never waits for it.
    struct TrayControl {
        slot: SessionSlot,
        runtime: tokio::runtime::Handle,
    }

    impl TrayControl {
        fn send(&self, what: &'static str, frame: fn(RequestId) -> ClientFrame) {
            let session = self.slot.lock().unwrap_or_else(PoisonError::into_inner).clone();
            let Some(session) = session else {
                tracing::info!(what, "stop from the tray: the session is not there yet");
                return;
            };
            self.runtime.spawn(async move {
                if let Err(error) = Session::handle(&session, frame(RequestId::from("tray"))).await {
                    tracing::info!(what, ?error, "stop from the tray: the session did not accept it");
                }
            });
        }
    }

    impl Control for TrayControl {
        fn stop_stream(&self) {
            self.send("stream.stop", |id| ClientFrame::StreamStop { id, payload: Empty {} });
        }

        fn stop_recording(&self) {
            self.send("recording.stop", |id| ClientFrame::RecordingStop {
                id,
                payload: Empty {},
            });
        }
    }

    /// The tray, the controller and what feeds them.
    pub(crate) struct Desktop {
        tray: Arc<SharedTray>,
        system: Arc<OsSystem>,
        handle: ControllerHandle,
        status: Arc<watch::Sender<Status>>,
        live: Arc<watch::Sender<Live>>,
        #[cfg(all(windows, test))]
        commands: mpsc::UnboundedSender<bridge_tray::api::Command>,
        port: u16,
        poller: Mutex<Option<JoinHandle<()>>>,
        #[cfg(target_os = "linux")]
        claim: Mutex<Option<os::Claim>>,
    }

    impl std::fmt::Debug for Desktop {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter
                .debug_struct("Desktop")
                .field("port", &self.port)
                .finish_non_exhaustive()
        }
    }

    impl Desktop {
        /// Starts the tray unless it is switched off. A running Bridge on the port is told and
        /// reported, so the caller can exit. A tray that cannot start is logged and left out.
        pub(crate) fn start(cli: &Cli, log_dir: &Path, slot: &SessionSlot) -> Started {
            if cli.no_tray {
                return Started::Desktop(None);
            }
            let Some(claim) = os::claim(cli) else {
                return Started::AlreadyRunning;
            };
            match Self::create(Settings::from_cli(cli, log_dir), slot) {
                Ok(desktop) => {
                    desktop.hold(claim);
                    Started::Desktop(Some(desktop))
                }
                Err(error) => {
                    tracing::warn!(%error, "the tray did not start; Bridge runs without it");
                    Started::Desktop(None)
                }
            }
        }

        pub(super) fn create(settings: Settings, slot: &SessionSlot) -> std::io::Result<Self> {
            let system = Arc::new(OsSystem::new());
            let version = env!("CARGO_PKG_VERSION").to_owned();
            let portable = matches!(system.install_kind(), bridge_tray::api::InstallKind::Portable { .. });
            let (live_tx, live_rx) = watch::channel(Live::default());
            let (status_tx, status_rx) = watch::channel(Status::Starting);
            let (command_tx, command_rx) = mpsc::unbounded_channel();
            let initial = TrayView {
                version: version.clone(),
                portable,
                status: Status::Starting,
                live: Live::default(),
                update: bridge_tray::api::UpdateView::Idle,
                autostart: None,
            };
            let tray = os::tray(&settings, initial, command_tx.clone())?;
            let shared = Arc::new(SharedTray(Mutex::new(Some(tray))));
            let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" };
            let config = ControllerConfig {
                version,
                studio_url: settings.studio_url,
                log_dir: settings.log_dir,
                update_dir: settings.update_dir,
                auto_check: settings.auto_check,
                first_check_after: FIRST_CHECK_AFTER,
                pid: std::process::id(),
                arch: arch.to_owned(),
                allow: AllowList::github(),
            };
            let control = Arc::new(TrayControl {
                slot: Arc::clone(slot),
                runtime: tokio::runtime::Handle::current(),
            });
            let handle = Controller::spawn(
                config,
                shared.clone(),
                system.clone(),
                Arc::new(HttpFetch::new()),
                control,
                command_rx,
                live_rx,
                status_rx,
            );
            Ok(Self {
                tray: shared,
                system,
                handle,
                status: Arc::new(status_tx),
                live: Arc::new(live_tx),
                #[cfg(all(windows, test))]
                commands: command_tx,
                port: settings.port,
                poller: Mutex::new(None),
                #[cfg(target_os = "linux")]
                claim: Mutex::new(None),
            })
        }

        /// Keeps the claim until the end; on Linux, second starts are answered from now on.
        #[cfg_attr(windows, allow(clippy::unused_self, reason = "Linux keeps it"))]
        fn hold(&self, claim: os::Claim) {
            #[cfg(target_os = "linux")]
            {
                let mut claim = claim;
                if let Some(instance) = claim.as_mut() {
                    let tray = Arc::clone(&self.tray);
                    if let Err(error) = instance.watch(move || tray.notify(Notice::AlreadyRunning)) {
                        tracing::warn!(%error, "a second start will not be answered");
                    }
                }
                *self.claim.lock().unwrap_or_else(PoisonError::into_inner) = Some(claim);
            }
            #[cfg(windows)]
            let () = claim;
        }

        /// The server listens: the status becomes `Running`, and from now on what is live and
        /// whether Studio is connected follow the session.
        pub(crate) fn server_started(&self, port: u16, connections: Connections, slot: &SessionSlot) {
            let session = slot.lock().unwrap_or_else(PoisonError::into_inner).clone();
            let (status, live) = (Arc::clone(&self.status), Arc::clone(&self.live));
            let task = tokio::spawn(async move {
                let (mut session_rx, mut recording_rx) = match &session {
                    Some(session) => (Some(session.state()), Some(session.recording())),
                    None => (None, None),
                };
                let mut tick = tokio::time::interval(POLL);
                loop {
                    tokio::select! {
                        _ = tick.tick() => {}
                        () = changed(session_rx.as_mut()) => {}
                        () = changed(recording_rx.as_mut()) => {}
                    }
                    if let (Some(session), Some(recording)) = (&session_rx, &recording_rx) {
                        let now = live_of(*session.borrow(), *recording.borrow());
                        live.send_if_modified(|live| std::mem::replace(live, now) != now);
                    }
                    let now = Status::Running {
                        port,
                        studio_connected: connections.open() > 0,
                    };
                    status.send_if_modified(|status| std::mem::replace(status, now) != now);
                }
            });
            *self.poller.lock().unwrap_or_else(PoisonError::into_inner) = Some(task);
        }

        /// Turns `Some` when the controller wants the process to leave.
        pub(crate) fn exit_watch(&self) -> watch::Receiver<Option<Exit>> {
            self.handle.exit()
        }

        /// The server is shutting down.
        pub(crate) fn stopping(&self) {
            if let Some(poller) = self.poller.lock().unwrap_or_else(PoisonError::into_inner).take() {
                poller.abort();
            }
            self.status.send_replace(Status::Stopping);
        }

        /// Bridge did not start: the tray shows it and keeps Quit and Restart.
        pub(crate) fn fail(&self, reason: FailReason) {
            if let Some(poller) = self.poller.lock().unwrap_or_else(PoisonError::into_inner).take() {
                poller.abort();
            }
            self.handle.fail(reason);
        }

        /// Waits for Quit or Restart; Quit when the controller is gone.
        pub(crate) async fn wait_for_exit(&self) -> Exit {
            next_exit(&mut self.handle.exit()).await.unwrap_or(Exit::Quit)
        }

        /// The last step before the process ends. The tray goes first, so a Bridge started next
        /// does not find its window; then a restart starts the new process. An update leaves it
        /// to the installer, which waits for this process.
        pub(crate) fn finish(self, exit: Exit) {
            let tray = self.tray.0.lock().unwrap_or_else(PoisonError::into_inner).take();
            drop(tray);
            #[cfg(target_os = "linux")]
            drop(self.claim.lock().unwrap_or_else(PoisonError::into_inner).take());
            if exit == Exit::Restart
                && let Err(error) = self.system.relaunch()
            {
                tracing::error!(%error, "cannot start Bridge again");
            }
        }

        /// A menu click, as the tray thread sends it.
        #[cfg(all(windows, test))]
        pub(super) fn command(&self, command: bridge_tray::api::Command) {
            let _ = self.commands.send(command);
        }

        #[cfg(all(windows, test))]
        pub(super) fn live(&self) -> watch::Receiver<Live> {
            self.live.subscribe()
        }

        #[cfg(all(windows, test))]
        pub(super) fn status(&self) -> watch::Receiver<Status> {
            self.status.subscribe()
        }
    }

    /// `changed()` of an optional receiver; pending without one or when its sender is gone.
    async fn changed<T>(receiver: Option<&mut watch::Receiver<T>>) {
        if let Some(receiver) = receiver
            && receiver.changed().await.is_ok()
        {
            return;
        }
        std::future::pending::<()>().await;
    }
}

#[cfg(all(windows, test))]
#[path = "desktop_tests.rs"]
mod windows_tests;

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use super::*;
    use crate::cli::Cli;

    #[test]
    fn live_follows_the_busy_rule() {
        use RecordingState as R;
        use SessionState as S;
        let live = |streaming, recording| Live { streaming, recording };
        assert_eq!(live_of(S::Connected, R::Idle), live(false, false));
        assert_eq!(live_of(S::Ready, R::Idle), live(false, false));
        assert_eq!(live_of(S::Error, R::Error), live(false, false));
        assert_eq!(live_of(S::Running, R::Idle), live(true, false));
        assert_eq!(live_of(S::Stopping, R::Idle), live(true, false));
        assert_eq!(live_of(S::Ready, R::Starting), live(false, true));
        assert_eq!(live_of(S::Ready, R::Recording), live(false, true));
        assert_eq!(live_of(S::Ready, R::Stopping), live(false, true));
        assert_eq!(live_of(S::Running, R::Recording), live(true, true));
        assert_eq!(live_of(S::Initializing, R::Stopping), live(false, true));
    }

    fn listen_error(kind: std::io::ErrorKind, raw: Option<i32>) -> anyhow::Error {
        let source = raw.map_or_else(|| std::io::Error::from(kind), std::io::Error::from_raw_os_error);
        anyhow::Error::new(bridge_server::BindError::Listen { port: 9473, source }).context("outer")
    }

    #[test]
    fn a_busy_port_is_told_from_other_errors() {
        let busy = FailReason::PortBusy { port: 9473 };
        assert_eq!(fail_reason(&listen_error(std::io::ErrorKind::AddrInUse, None)), busy);
        assert_eq!(fail_reason(&listen_error(std::io::ErrorKind::Other, Some(10013))), busy);
        assert_eq!(
            fail_reason(&listen_error(std::io::ErrorKind::PermissionDenied, None)),
            FailReason::Other
        );
        assert_eq!(fail_reason(&anyhow::anyhow!("something else")), FailReason::Other);
    }

    #[tokio::test]
    async fn no_exit_value_without_a_tray_and_the_value_with_one() {
        let (tx, rx) = watch::channel(None);
        let waiting = tokio::spawn(wait_for_exit(Some(rx)));
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());
        tx.send_replace(Some(Exit::Restart));
        assert_eq!(waiting.await.unwrap(), Exit::Restart);
        let never = tokio::time::timeout(Duration::from_millis(50), wait_for_exit(None)).await;
        assert!(never.is_err());
    }

    #[tokio::test]
    async fn a_gone_controller_is_not_an_exit() {
        let (tx, rx) = watch::channel(None);
        drop(tx);
        let never = tokio::time::timeout(Duration::from_millis(50), wait_for_exit(Some(rx))).await;
        assert!(never.is_err());
    }

    #[test]
    fn started_without_a_tray_on_this_platform_or_with_the_flag() {
        use clap::Parser as _;
        let cli = Cli::try_parse_from(["moonbase-bridge", "--no-tray"]).unwrap();
        let slot = crate::SessionSlot::default();
        assert!(matches!(
            Desktop::start(&cli, Path::new("."), &slot),
            Started::Desktop(None)
        ));
    }
}
