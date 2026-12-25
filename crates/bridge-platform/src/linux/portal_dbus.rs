//! The real screen cast portal, over the session D-Bus with `ashpd`.
//!
//! One thread named `portal` runs a small runtime with one bus connection. The callers block on
//! a channel, so they may be any thread, also one inside another runtime.

use std::future::Future;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::Duration;

use ashpd::desktop::screencast::{
    CursorMode, OpenPipeWireRemoteOptions, Screencast, SelectSourcesOptions, SourceType, StartCastOptions,
};
use ashpd::desktop::{CreateSessionOptions, PersistMode, ResponseError, Session};
use ashpd::{Error, PortalError, zbus};
use futures_util::StreamExt as _;
use tokio::runtime::Handle;
use tokio::sync::{OnceCell, oneshot};
use tokio::task::AbortHandle;

use super::portal::{Closed, Portal, PortalFailure, PortalInfo, PortalStream, StartRequest, Started};
use super::tokens::Token;
use crate::PickTarget;

/// How long the question whether there is a portal may take.
const PROBE_TIMEOUT: Duration = Duration::from_secs(1);

/// Whether the missing cursor was logged.
static CURSOR_SAID: AtomicBool = AtomicBool::new(false);

/// The portal of this session.
#[derive(Debug, Default)]
pub(super) struct DbusPortal {
    runtime: OnceLock<Option<Handle>>,
    bus: Arc<OnceCell<zbus::Connection>>,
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
    fn handle(&self) -> Result<Handle, PortalFailure> {
        self.runtime
            .get_or_init(|| {
                start_runtime()
                    .inspect_err(|error| tracing::error!(%error, "cannot start the portal thread"))
                    .ok()
            })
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

async fn screencast(bus: &OnceCell<zbus::Connection>) -> Result<(zbus::Connection, Screencast), PortalFailure> {
    let connection = bus.get_or_try_init(zbus::Connection::session).await.map_err(|error| {
        tracing::debug!(%error, "no session bus");
        PortalFailure::Unsupported
    })?;
    let proxy = Screencast::with_connection(connection.clone())
        .await
        .map_err(|error| failure(&error))?;
    Ok((connection.clone(), proxy))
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

async fn probe(bus: Arc<OnceCell<zbus::Connection>>) -> Result<PortalInfo, PortalFailure> {
    let (_, proxy) = screencast(&bus).await?;
    // Also the answer to "is the service there": whatever fails here, there is no portal to use.
    let types = proxy.available_source_types().await.map_err(|error| {
        failure(&error);
        PortalFailure::Unsupported
    })?;
    Ok(PortalInfo {
        screen: types.contains(SourceType::MONITOR),
        window: types.contains(SourceType::WINDOW),
    })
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

async fn start(bus: Arc<OnceCell<zbus::Connection>>, request: StartRequest) -> Result<Started, PortalFailure> {
    let (_, proxy) = screencast(&bus).await?;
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
            proxy
                .open_pipe_wire_remote(&session, OpenPipeWireRemoteOptions::default())
                .await
                .map(|remote| PortalStream {
                    node: stream.pipe_wire_node_id(),
                    size,
                    remote: Some(remote),
                })
                .map_err(|error| failure(&error))
        }
    };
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
        match answer.recv_timeout(PROBE_TIMEOUT) {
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
