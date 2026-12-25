//! The real screen cast portal, over the session D-Bus with `ashpd`.
//!
//! One thread named `portal` runs a small runtime with one bus connection at a time, for the screen cast
//! and for the global shortcuts ([`session`]). The callers block on a channel, so they may be any
//! thread, also one inside another runtime.

use std::future::Future;
use std::io;
use std::str::FromStr as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

use ashpd::desktop::screencast::{
    CursorMode, OpenPipeWireRemoteOptions, Screencast, SelectSourcesOptions, SourceType, StartCastOptions,
};
use ashpd::desktop::{CreateSessionOptions, PersistMode, ResponseError, Session};
use ashpd::zbus::names::{BusName, OwnedUniqueName};
use ashpd::{AppID, Error, PortalError, zbus};
use futures_util::{Stream, StreamExt as _};
use tokio::runtime::Handle;
use tokio::sync::{Mutex, oneshot};
use tokio::task::AbortHandle;

use super::portal::{Closed, Portal, PortalFailure, PortalInfo, PortalStream, StartRequest, Started};
use super::tokens::Token;
use crate::PickTarget;

/// How long the question whether there is a portal may take. Only a slow start takes long: the
/// portal may have to be activated just after login, and on a cold disk that took more than 5 s.
/// It is asked once, so giving up early costs the capture of screens until Bridge starts again.
/// A desktop without a bus or without the service answers with an error at once.
pub(super) const PROBE_TIMEOUT: Duration = Duration::from_secs(25);

/// App id Bridge registers with the portal; the menu entry of the package has the same name.
const APP_ID: &str = "pl.moonbasestudio.Bridge";

/// The bus name of the portal service.
const PORTAL: &str = "org.freedesktop.portal.Desktop";

/// The bus name of the portal that restores a session with the cursor setting of its pick.
const HYPRLAND_PORTAL: &str = "org.freedesktop.impl.portal.desktop.hyprland";

/// Whether the missing cursor was logged.
static CURSOR_SAID: AtomicBool = AtomicBool::new(false);

/// Held while a source gets its picture from the portal. `xdg-desktop-portal` 1.21.1 can block
/// itself for half a minute when two do so at once: the thread that opens `PipeWire` asks the
/// service itself for a real time priority while the service waits for that thread. A source that
/// is opened again holds this from its first call; a pick, which waits for the user, only at the end.
static ONE_AT_A_TIME: Mutex<()> = Mutex::const_new(());

/// The portal of this session.
#[derive(Debug)]
pub(super) struct DbusPortal {
    runtime: OnceLock<Option<Handle>>,
    bus: Arc<Bus>,
    probe_timeout: Duration,
}

impl Default for DbusPortal {
    fn default() -> Self {
        Self {
            runtime: OnceLock::new(),
            bus: session_bus(),
            probe_timeout: PROBE_TIMEOUT,
        }
    }
}

/// The connection to the bus.
///
/// The portal knows the app of a connection only as long as the portal runs. One that started again
/// takes the old connection for a nameless program: KDE then refuses the shortcuts and asks again
/// for a screen it remembers. So a portal that started again gets a new connection.
#[derive(Debug)]
pub(super) struct Bus {
    /// `None` is the session bus of the user.
    address: Option<String>,
    link: Mutex<Option<Link>>,
}

#[derive(Debug)]
struct Link {
    connection: zbus::Connection,
    /// The portal that was told the app id.
    portal: Option<OwnedUniqueName>,
}

/// The running portal service.
async fn portal_owner(connection: &zbus::Connection) -> Option<OwnedUniqueName> {
    let proxy = zbus::fdo::DBusProxy::new(connection).await.ok()?;
    proxy.get_name_owner(BusName::try_from(PORTAL).ok()?).await.ok()
}

/// One item whenever a portal service starts.
pub(super) async fn portal_starts(
    connection: &zbus::Connection,
) -> Result<impl Stream<Item = ()> + Send + use<>, zbus::Error> {
    let proxy = zbus::fdo::DBusProxy::new(connection).await?;
    let changes = proxy.receive_name_owner_changed_with_args(&[(0, PORTAL)]).await?;
    Ok(changes.filter_map(|change| {
        let started = change.args().is_ok_and(|args| args.new_owner().is_some());
        std::future::ready(started.then_some(()))
    }))
}

impl Bus {
    pub(super) fn new(address: Option<String>) -> Arc<Self> {
        Arc::new(Self {
            address,
            link: Mutex::new(None),
        })
    }

    /// The connection, made on the first call and after a new start of the portal.
    pub(super) async fn connection(&self) -> Result<zbus::Connection, zbus::Error> {
        let mut link = self.link.lock().await;
        if let Some(held) = &*link {
            if held.portal == portal_owner(&held.connection).await {
                return Ok(held.connection.clone());
            }
            tracing::info!("the portal started again; Bridge introduces itself anew");
        }
        let made = self.connect().await?;
        let connection = made.connection.clone();
        *link = Some(made);
        Ok(connection)
    }

    async fn connect(&self) -> Result<Link, zbus::Error> {
        let connection = match &self.address {
            Some(address) => zbus::connection::Builder::address(address.as_str()).build().await?,
            None => zbus::Connection::session().await?,
        };
        let before = portal_owner(&connection).await;
        // Newer portals want to know the app, before anything else is asked of them; older ones
        // do not have the call.
        if let Ok(app) = AppID::from_str(APP_ID)
            && let Err(error) = ashpd::register_host_app_with_connection(connection.clone(), app).await
        {
            tracing::debug!(%error, "the portal did not take the app id");
        }
        // The call may have started the portal.
        let portal = match before {
            Some(portal) => Some(portal),
            None => portal_owner(&connection).await,
        };
        Ok(Link { connection, portal })
    }
}

/// The connection of the process to the session bus of the user.
fn session_bus() -> Arc<Bus> {
    static BUS: OnceLock<Arc<Bus>> = OnceLock::new();
    Arc::clone(BUS.get_or_init(|| Bus::new(None)))
}

/// The runtime of the portal thread of the process, started on the first call.
fn shared_runtime() -> Option<Handle> {
    static RUNTIME: OnceLock<Option<Handle>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            start_runtime()
                .inspect_err(|error| tracing::error!(%error, "cannot start the portal thread"))
                .ok()
        })
        .clone()
}

/// The portal runtime and the session bus connection, for every user of a portal.
pub(super) fn session() -> Option<(Handle, Arc<Bus>)> {
    shared_runtime().map(|runtime| (runtime, session_bus()))
}

/// Runs a runtime on a thread of its own for the life of the process.
fn start_runtime() -> io::Result<Handle> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let handle = runtime.handle().clone();
    thread::Builder::new()
        .name("portal".to_owned())
        .spawn(move || runtime.block_on(std::future::pending::<()>()))?;
    Ok(handle)
}

impl DbusPortal {
    /// A portal on another bus, for the tests.
    #[cfg(test)]
    fn new(address: Option<String>, probe_timeout: Duration) -> Self {
        Self {
            runtime: OnceLock::new(),
            bus: Bus::new(address),
            probe_timeout,
        }
    }

    fn handle(&self) -> Result<Handle, PortalFailure> {
        self.runtime
            .get_or_init(shared_runtime)
            .clone()
            .ok_or(PortalFailure::Failed)
    }

    fn spawn<T: Send + 'static>(
        &self,
        work: impl Future<Output = Result<T, PortalFailure>> + Send + 'static,
    ) -> Result<mpsc::Receiver<Result<T, PortalFailure>>, PortalFailure> {
        let (sender, receiver) = mpsc::channel();
        self.handle()?.spawn(async move {
            // Nobody waits any more when this fails; what `work` made is dropped, which closes it.
            let _ = sender.send(work.await);
        });
        Ok(receiver)
    }
}

async fn screencast(bus: &Bus) -> Result<Screencast, PortalFailure> {
    let connection = bus.connection().await.map_err(|error| {
        tracing::debug!(%error, "no session bus");
        PortalFailure::Unsupported
    })?;
    Screencast::with_connection(connection)
        .await
        .map_err(|error| failure(&error))
}

/// Logs the error and says what it means. No error of `ashpd` carries a token.
fn failure(error: &Error) -> PortalFailure {
    tracing::debug!(%error, "screen cast portal");
    match error {
        Error::Response(ResponseError::Cancelled) | Error::Portal(PortalError::Cancelled(_)) => {
            PortalFailure::Cancelled
        }
        Error::Response(ResponseError::Other) | Error::Portal(PortalError::NotAllowed(_)) => PortalFailure::Denied,
        Error::PortalNotFound(_) | Error::RequiresVersion(..) => PortalFailure::Unsupported,
        _ => PortalFailure::Failed,
    }
}

async fn probe(bus: Arc<Bus>) -> Result<PortalInfo, PortalFailure> {
    let proxy = screencast(&bus).await?;
    // Also the answer to "is the service there": whatever fails here, there is no portal to use.
    let types = proxy.available_source_types().await.map_err(|error| {
        failure(&error);
        PortalFailure::Unsupported
    })?;
    Ok(PortalInfo {
        screen: types.contains(SourceType::MONITOR),
        window: types.contains(SourceType::WINDOW),
        keeps_cursor: is_hyprland(&bus).await,
    })
}

/// Whether the portal of Hyprland runs. The portal service starts it before it answers.
async fn is_hyprland(bus: &Bus) -> bool {
    let Ok(connection) = bus.connection().await else {
        return false;
    };
    let Ok(proxy) = zbus::fdo::DBusProxy::new(&connection).await else {
        return false;
    };
    let Ok(name) = BusName::try_from(HYPRLAND_PORTAL) else {
        return false;
    };
    proxy.name_has_owner(name).await.unwrap_or(false)
}

/// An open portal session and the task that waits for the system to close it.
struct OpenSession {
    session: Option<Arc<Session<Screencast>>>,
    watcher: AbortHandle,
    runtime: Handle,
}

impl Drop for OpenSession {
    fn drop(&mut self) {
        self.watcher.abort();
        if let Some(session) = self.session.take() {
            self.runtime.spawn(async move {
                if let Err(error) = session.close().await {
                    tracing::debug!(%error, "cannot close a screen cast session");
                }
            });
        }
    }
}

/// Listens for `Closed`, and returns when it does.
async fn watch(session: Arc<Session<Screencast>>, closed: Arc<Closed>) -> AbortHandle {
    let (listening, ready) = oneshot::channel();
    let task = tokio::spawn(async move {
        match session.receive_closed().await {
            Ok(signals) => {
                let _ = listening.send(());
                // A stream that ends without a signal means the bus is gone, not a stopped share.
                if std::pin::pin!(signals).next().await.is_some() {
                    closed.fire();
                }
            }
            Err(error) => tracing::warn!(%error, "cannot learn when the screen sharing stops"),
        }
    });
    let _ = ready.await;
    task.abort_handle()
}

/// The cursor setting the portal can give.
async fn cursor_mode(proxy: &Screencast, cursor: bool) -> Option<CursorMode> {
    let available = proxy.available_cursor_modes().await.ok()?;
    let wanted = if cursor {
        CursorMode::EMBEDDED
    } else {
        CursorMode::HIDDEN
    };
    if available.contains(wanted) {
        return Some(wanted);
    }
    if cursor && !CURSOR_SAID.swap(true, Ordering::Relaxed) {
        tracing::warn!("this portal cannot draw the cursor into the picture; it is captured without one");
    }
    None
}

async fn start(bus: Arc<Bus>, request: StartRequest) -> Result<Started, PortalFailure> {
    let mut turn = match &request.token {
        Some(_) => Some(ONE_AT_A_TIME.lock().await),
        None => None,
    };
    let proxy = screencast(&bus).await?;
    let session = Arc::new(
        proxy
            .create_session(CreateSessionOptions::default())
            .await
            .map_err(|error| failure(&error))?,
    );
    let closed = Arc::new(Closed::default());
    let watcher = watch(Arc::clone(&session), Arc::clone(&closed)).await;
    // Closes the session on every way out from here.
    let guard = OpenSession {
        session: Some(Arc::clone(&session)),
        watcher,
        runtime: Handle::current(),
    };
    let types = match request.target {
        PickTarget::Display => SourceType::MONITOR,
        PickTarget::Window => SourceType::WINDOW,
    };
    let options = SelectSourcesOptions::default()
        .set_sources(types)
        .set_multiple(false)
        .set_cursor_mode(cursor_mode(&proxy, request.cursor).await)
        .set_persist_mode(PersistMode::ExplicitlyRevoked)
        .set_restore_token(request.token.as_ref().map(Token::reveal));
    proxy
        .select_sources(&session, options)
        .await
        .and_then(|request| request.response())
        .map_err(|error| failure(&error))?;
    let streams = proxy
        .start(&session, None, StartCastOptions::default())
        .await
        .and_then(|request| request.response())
        .map_err(|error| failure(&error))?;
    // Never `Debug` print `streams`: it holds the token.
    let token = streams.restore_token().map(Token::new);
    // From here on every outcome carries the token: the old one is spent.
    let stream = match streams.streams().first() {
        None => Err(PortalFailure::NoStream),
        Some(stream) => {
            let size = stream
                .size()
                .and_then(|(width, height)| Some((u32::try_from(width).ok()?, u32::try_from(height).ok()?)))
                .filter(|(width, height)| *width > 0 && *height > 0);
            let target = match stream.source_type() {
                Some(SourceType::MONITOR) => Some(PickTarget::Display),
                Some(SourceType::WINDOW) => Some(PickTarget::Window),
                _ => None,
            };
            if turn.is_none() {
                turn = Some(ONE_AT_A_TIME.lock().await);
            }
            proxy
                .open_pipe_wire_remote(&session, OpenPipeWireRemoteOptions::default())
                .await
                .map(|remote| PortalStream {
                    node: stream.pipe_wire_node_id(),
                    size,
                    target,
                    remote: Some(remote),
                })
                .map_err(|error| failure(&error))
        }
    };
    drop(turn);
    Ok(Started {
        token,
        stream,
        closed,
        guard: Box::new(guard),
    })
}

impl Portal for DbusPortal {
    fn probe(&self) -> Result<PortalInfo, PortalFailure> {
        let answer = self.spawn(probe(Arc::clone(&self.bus)))?;
        match answer.recv_timeout(self.probe_timeout) {
            Ok(info) => info,
            Err(RecvTimeoutError::Timeout) => {
                tracing::warn!("the screen cast portal did not answer in time");
                Err(PortalFailure::Unsupported)
            }
            Err(RecvTimeoutError::Disconnected) => Err(PortalFailure::Failed),
        }
    }

    fn start(&self, request: StartRequest) -> Result<Started, PortalFailure> {
        self.spawn(start(Arc::clone(&self.bus), request))?
            .recv()
            .unwrap_or(Err(PortalFailure::Failed))
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader};
    use std::os::unix::net::UnixListener;
    use std::process::{Child, Command, Stdio};
    use std::time::Instant;

    use super::*;

    /// Far under [`PROBE_TIMEOUT`], far over what a refusal takes on a busy machine.
    const AT_ONCE: Duration = Duration::from_secs(2);

    fn refused(address: String, limit: Duration) -> Duration {
        let start = Instant::now();
        let answer = DbusPortal::new(Some(address), limit).probe();
        assert_eq!(answer, Err(PortalFailure::Unsupported));
        start.elapsed()
    }

    #[test]
    fn without_a_bus_the_probe_answers_at_once() {
        let folder = tempfile::tempdir().unwrap();
        let address = format!("unix:path={}", folder.path().join("no-bus").display());
        assert!(refused(address, PROBE_TIMEOUT) < AT_ONCE);
    }

    /// A bus of the test's own, without any service to activate.
    struct PrivateBus(Child);

    impl Drop for PrivateBus {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn on_a_bus_without_the_portal_the_probe_answers_at_once() {
        let folder = tempfile::tempdir().unwrap();
        let config = folder.path().join("bus.conf");
        let socket = folder.path().join("bus");
        std::fs::write(
            &config,
            format!(
                r#"<busconfig><type>session</type><listen>unix:path={}</listen>
                <policy context="default"><allow send_destination="*" eavesdrop="true"/>
                <allow eavesdrop="true"/><allow own="*"/></policy></busconfig>"#,
                socket.display()
            ),
        )
        .unwrap();
        let daemon = Command::new("dbus-daemon")
            .arg(format!("--config-file={}", config.display()))
            .args(["--nofork", "--print-address=1"])
            .stdout(Stdio::piped())
            .spawn();
        let Ok(mut daemon) = daemon else {
            // Without `dbus-daemon` there is nothing to ask.
            return;
        };
        let mut address = String::new();
        let printed = BufReader::new(daemon.stdout.take().unwrap()).read_line(&mut address);
        let _bus = PrivateBus(daemon);
        assert!(printed.unwrap() > 0, "dbus-daemon did not start");
        assert!(refused(address.trim().to_owned(), PROBE_TIMEOUT) < AT_ONCE);
        let bus = Bus::new(Some(address.trim().to_owned()));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        assert!(runtime.block_on(crate::linux::hotkeys::connect(&bus)).is_err());
    }

    #[test]
    fn a_bus_that_never_answers_is_given_up_after_the_limit() {
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join("silent");
        // Connecting succeeds, and nothing ever answers.
        let _listener = UnixListener::bind(&socket).unwrap();
        let limit = Duration::from_millis(200);
        let waited = refused(format!("unix:path={}", socket.display()), limit);
        assert!(waited >= limit && waited < AT_ONCE, "{waited:?}");
    }
}
