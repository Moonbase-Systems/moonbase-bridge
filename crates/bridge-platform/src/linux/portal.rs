//! The screen cast portal as Bridge uses it: the port ([`Portal`]) and the rules around it
//! ([`Broker`]). The real portal is in `portal_dbus.rs`; tests use a fake.
//!
//! The rules:
//!
//! - A screen is restored only with its token. Without one the portal is not asked, so a source
//!   that is tried again every few seconds cannot show a dialog again and again.
//! - Every `Start` returns a new token, stored before the next `Start` of that id can read it.
//! - A cancelled dialog or a stopped share deletes the token.
//! - A portal that ignores the cursor setting of a restore ([`PortalInfo::keeps_cursor`]) gets a
//!   second token for the picture without the cursor. Its dialog is shown once per screen and run.
//! - One pick at a time. The session of a pick waits [`PARK`] for the source that uses it.

use std::collections::{HashMap, HashSet};
use std::fmt::{self, Write as _};
use std::fs::File;
use std::io::{self, Read as _};
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::Duration;

use bridge_contract::source_error_code;

use super::tokens::{Entry, Token, TokenStore};
use crate::{LiveError, PORTAL_ID_PREFIX, PickError, PickTarget, PickedScreen, ScreenPicker};

/// How long the open session of a pick waits to be used.
pub(super) const PARK: Duration = Duration::from_secs(30);

/// What the portal of this desktop can do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct PortalInfo {
    pub(super) screen: bool,
    pub(super) window: bool,
    /// A restored session has the cursor setting of its pick, whatever the request says. So does
    /// xdg-desktop-portal-hyprland (seen in 1.5.0).
    pub(super) keeps_cursor: bool,
}

/// Why the portal did not do it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PortalFailure {
    /// The operator closed the dialog.
    Cancelled,
    /// The system refused.
    Denied,
    /// There is no portal, or it is too old.
    Unsupported,
    /// The session started without a picture to capture.
    NoStream,
    /// Anything else.
    Failed,
}

impl PortalFailure {
    /// What the source or the pick reports.
    pub(super) fn error(self) -> LiveError {
        let (code, message) = match self {
            Self::Cancelled | Self::Denied => (
                source_error_code::PERMISSION_DENIED,
                "the system did not allow the screen capture; pick it again in Studio",
            ),
            Self::Unsupported => (source_error_code::UNSUPPORTED, "this system has no screen cast portal"),
            Self::NoStream => (
                source_error_code::DEVICE_LOST,
                "the system's screen capture returned no picture",
            ),
            Self::Failed => (source_error_code::DEVICE_LOST, "the system's screen capture failed"),
        };
        LiveError {
            code,
            message: message.to_owned(),
        }
    }
}

/// What one `Start` is asked for.
#[derive(Debug)]
pub(super) struct StartRequest {
    pub(super) target: PickTarget,
    pub(super) cursor: bool,
    /// Restores what was picked before. Without it the system shows its dialog.
    pub(super) token: Option<Token>,
}

/// The `PipeWire` stream of a started session.
#[derive(Debug)]
pub(super) struct PortalStream {
    pub(super) node: u32,
    pub(super) size: Option<(u32, u32)>,
    /// What the operator picked, when the portal says it. It can differ from what was asked for:
    /// the dialog of Hyprland offers screens and windows whatever the request says.
    pub(super) target: Option<PickTarget>,
    /// The connection the portal opened. `None` connects to the daemon of this session, as the
    /// tests do.
    pub(super) remote: Option<OwnedFd>,
}

/// A session the portal started.
pub(super) struct Started {
    /// The token for the next time. `None` from a portal without tokens.
    pub(super) token: Option<Token>,
    pub(super) stream: Result<PortalStream, PortalFailure>,
    /// Fires when the system closes the session ("stop sharing").
    pub(super) closed: Arc<Closed>,
    /// Dropping it closes the session.
    pub(super) guard: Box<dyn Send>,
}

/// The portal. Both calls block, `start` for as long as a dialog is open.
pub(super) trait Portal: Send + Sync {
    /// Asked once. Returns within a second.
    fn probe(&self) -> Result<PortalInfo, PortalFailure>;
    /// `CreateSession`, `SelectSources` and `Start`.
    fn start(&self, request: StartRequest) -> Result<Started, PortalFailure>;
}

type Listener = Box<dyn FnOnce() + Send>;

/// Whether the system closed a session, and who wants to know.
#[derive(Default)]
pub(super) struct Closed {
    state: Mutex<(bool, Vec<Listener>)>,
    changed: Condvar,
}

impl fmt::Debug for Closed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Closed")
            .field("fired", &self.is_fired())
            .finish()
    }
}

impl Closed {
    fn lock(&self) -> MutexGuard<'_, (bool, Vec<Listener>)> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The system closed the session.
    pub(super) fn fire(&self) {
        let listeners = {
            let mut state = self.lock();
            state.0 = true;
            std::mem::take(&mut state.1)
        };
        for listener in listeners {
            listener();
        }
        self.changed.notify_all();
    }

    pub(super) fn is_fired(&self) -> bool {
        self.lock().0
    }

    /// Runs `listener` when the session is closed, at once when it already is.
    pub(super) fn on_fire(&self, listener: impl FnOnce() + Send + 'static) {
        let mut state = self.lock();
        if state.0 {
            drop(state);
            listener();
        } else {
            state.1.push(Box::new(listener));
        }
    }

    /// Waits up to `timeout` for the system to close the session.
    pub(super) fn wait(&self, timeout: Duration) -> bool {
        self.changed
            .wait_timeout_while(self.lock(), timeout, |state| !state.0)
            .unwrap_or_else(PoisonError::into_inner)
            .0
            .0
    }
}

/// An open session a capture can read.
pub(super) struct Connection {
    pub(super) stream: PortalStream,
    pub(super) closed: Arc<Closed>,
    pub(super) guard: Box<dyn Send>,
}

struct Parked {
    cursor: bool,
    serial: u64,
    connection: Connection,
}

/// One per process: the portal, the tokens and the sessions waiting to be used.
pub(super) struct Broker {
    portal: Box<dyn Portal>,
    tokens: Arc<TokenStore>,
    park: Duration,
    parked: Mutex<HashMap<String, Parked>>,
    serial: AtomicU64,
    picking: AtomicBool,
    /// One lock for each id, held from reading its token to storing the next one.
    restoring: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// The ids whose picture without the cursor was asked for in a dialog.
    asked_hidden: Mutex<HashSet<String>>,
    info: OnceLock<PortalInfo>,
}

impl fmt::Debug for Broker {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Broker").finish_non_exhaustive()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Where the token of the picture without the cursor is, for a portal that keeps the setting.
fn hidden_key(id: &str) -> String {
    format!("{id}:no-cursor")
}

/// Deletes every token of `id`.
fn forget(tokens: &TokenStore, id: &str) {
    tokens.forget(id);
    tokens.forget(&hidden_key(id));
}

/// Clears the flag of the running pick, also when the pick panics.
struct Picking<'a>(&'a AtomicBool);

impl Drop for Picking<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Broker {
    pub(super) fn new(portal: Box<dyn Portal>, tokens: TokenStore, park: Duration) -> Arc<Self> {
        Arc::new(Self {
            portal,
            tokens: Arc::new(tokens),
            park,
            parked: Mutex::new(HashMap::new()),
            serial: AtomicU64::new(0),
            picking: AtomicBool::new(false),
            restoring: Mutex::new(HashMap::new()),
            asked_hidden: Mutex::new(HashSet::new()),
            info: OnceLock::new(),
        })
    }

    /// The tokens, for tests.
    #[cfg(test)]
    pub(super) fn tokens(&self) -> Arc<TokenStore> {
        Arc::clone(&self.tokens)
    }

    /// What the portal can do. Asked once; a portal that did not answer can do nothing.
    pub(super) fn info(&self) -> PortalInfo {
        *self.info.get_or_init(|| {
            self.portal.probe().unwrap_or_else(|failure| {
                tracing::info!(?failure, "no screen cast portal; screens and windows are not captured");
                PortalInfo::default()
            })
        })
    }

    /// Whether [`Broker::connect`] has something to go on: a waiting session or a token. Neither
    /// blocks nor asks the portal.
    pub(super) fn can_connect(&self, id: &str, cursor: bool) -> bool {
        let parked = lock(&self.parked)
            .get(id)
            .is_some_and(|parked| parked.cursor == cursor && !parked.connection.closed.is_fired());
        parked || self.tokens.get(id).is_some()
    }

    /// An open session for `id`: the one waiting from its pick, or one restored with its token.
    /// Blocks while the portal works. `cancelled` says that nobody waits for the answer any more.
    pub(super) fn connect(
        &self,
        id: &str,
        cursor: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Connection, LiveError> {
        if let Some(connection) = self.take_parked(id, cursor) {
            return Ok(connection);
        }
        if !cursor
            && self.info().keeps_cursor
            && let Some(connection) = self.connect_hidden(id, cancelled)
        {
            return Ok(connection);
        }
        let one_at_a_time = Arc::clone(lock(&self.restoring).entry(id.to_owned()).or_default());
        let _restoring = lock(&one_at_a_time);
        if cancelled() {
            return Err(PortalFailure::Failed.error());
        }
        let Some(entry) = self.tokens.get(id) else {
            return Err(not_picked());
        };
        let target = entry.target();
        let request = StartRequest {
            target,
            cursor,
            token: Some(entry.token),
        };
        match self.portal.start(request) {
            Ok(started) => {
                // The old token is spent. Without a new one the screen has to be picked again.
                if started.token.is_none() {
                    forget(&self.tokens, id);
                }
                self.settle(id, id, target, started).map_err(PortalFailure::error)
            }
            Err(failure) => {
                if matches!(failure, PortalFailure::Cancelled | PortalFailure::Denied) {
                    forget(&self.tokens, id);
                }
                Err(failure.error())
            }
        }
    }

    /// `id` without the cursor, from a portal that keeps the setting of the pick: restored with a
    /// token of its own, or picked in the dialog. `None` when that did not work; the screen with
    /// the cursor is better than none.
    fn connect_hidden(&self, id: &str, cancelled: &dyn Fn() -> bool) -> Option<Connection> {
        let key = hidden_key(id);
        let one_at_a_time = Arc::clone(lock(&self.restoring).entry(key.clone()).or_default());
        let _restoring = lock(&one_at_a_time);
        // Without the pick itself there is nothing to ask about.
        let pick = self.tokens.get(id)?;
        if cancelled() {
            return None;
        }
        let stored = self.tokens.get(&key);
        if stored.is_none() && !lock(&self.asked_hidden).insert(id.to_owned()) {
            return None;
        }
        let target = stored.as_ref().map_or_else(|| pick.target(), Entry::target);
        let request = StartRequest {
            target,
            cursor: false,
            token: stored.map(|entry| entry.token),
        };
        match self.portal.start(request) {
            Ok(started) => {
                if started.token.is_none() {
                    self.tokens.forget(&key);
                }
                self.settle(id, &key, target, started).ok()
            }
            Err(failure) => {
                tracing::info!(
                    source = id,
                    ?failure,
                    "no picture without the cursor; it is captured with one"
                );
                if matches!(failure, PortalFailure::Cancelled | PortalFailure::Denied) {
                    self.tokens.forget(&key);
                    lock(&self.asked_hidden).insert(id.to_owned());
                }
                None
            }
        }
    }

    /// Stores the token of a started session of `id` under `key`, then looks at its stream.
    fn settle(&self, id: &str, key: &str, target: PickTarget, started: Started) -> Result<Connection, PortalFailure> {
        let stream = started.stream.as_ref().ok();
        let size = stream.and_then(|stream| stream.size);
        let picked = stream.and_then(|stream| stream.target).unwrap_or(target);
        if let Some(token) = started.token {
            self.tokens.put(key, token, picked, size);
        }
        // Registered after the token is stored: a share stopped already deletes it at once.
        let tokens = Arc::clone(&self.tokens);
        let owned = id.to_owned();
        started.closed.on_fire(move || {
            tracing::info!(source = %owned, "screen sharing was stopped in the system");
            forget(&tokens, &owned);
        });
        Ok(Connection {
            stream: started.stream?,
            closed: started.closed,
            guard: started.guard,
        })
    }

    fn take_parked(&self, id: &str, cursor: bool) -> Option<Connection> {
        let parked = {
            let mut parked = lock(&self.parked);
            if parked.get(id)?.cursor != cursor {
                return None;
            }
            parked.remove(id)?
        };
        (!parked.connection.closed.is_fired()).then_some(parked.connection)
    }

    /// Keeps `connection` for the source that uses the pick, and closes it after [`Broker::park`].
    fn park(self: &Arc<Self>, id: String, cursor: bool, connection: Connection) {
        let serial = self.serial.fetch_add(1, Ordering::Relaxed);
        lock(&self.parked).insert(
            id.clone(),
            Parked {
                cursor,
                serial,
                connection,
            },
        );
        let broker = Arc::downgrade(self);
        let after = self.park;
        let timer = thread::Builder::new().name("portal-park".to_owned()).spawn(move || {
            thread::sleep(after);
            let Some(broker) = broker.upgrade() else {
                return;
            };
            let unused = {
                let mut parked = lock(&broker.parked);
                if parked.get(&id).is_some_and(|parked| parked.serial == serial) {
                    parked.remove(&id)
                } else {
                    None
                }
            };
            drop(unused);
        });
        if let Err(error) = timer {
            tracing::warn!(%error, "cannot time the picked screen; it stays shared until used");
        }
    }

    /// Shows the dialog. See [`ScreenPicker::pick`].
    pub(super) fn pick(self: &Arc<Self>, target: PickTarget) -> Result<PickedScreen, PickError> {
        if self.picking.swap(true, Ordering::AcqRel) {
            return Err(PickError::Busy);
        }
        let _picking = Picking(&self.picking);
        let id = new_id().map_err(|error| {
            tracing::error!(%error, "cannot make an id for the picked screen");
            PickError::Failed(PortalFailure::Failed.error())
        })?;
        // The dialog's cursor setting: embedded. The other one restores from the token.
        let cursor = true;
        let started = self.portal.start(StartRequest {
            target,
            cursor,
            token: None,
        });
        let connection = started.and_then(|started| self.settle(&id, &id, target, started));
        let connection = connection.map_err(|failure| {
            self.tokens.forget(&id);
            match failure {
                PortalFailure::Cancelled => PickError::Cancelled,
                other => PickError::Failed(other.error()),
            }
        })?;
        let size = connection.stream.size;
        let picked = connection.stream.target.unwrap_or(target);
        self.park(id.clone(), cursor, connection);
        tracing::info!(source = %id, asked = ?target, ?picked, "picked in the system's dialog");
        Ok(PickedScreen {
            id,
            target: picked,
            width: size.map(|size| size.0),
            height: size.map(|size| size.1),
        })
    }
}

/// The picker the session driver gets.
#[derive(Debug, Clone)]
pub(super) struct Picker(pub(super) Arc<Broker>);

impl ScreenPicker for Picker {
    fn pick(&self, target: PickTarget) -> Result<PickedScreen, PickError> {
        self.0.pick(target)
    }
}

/// An id Bridge holds nothing for.
pub(super) fn not_picked() -> LiveError {
    LiveError {
        code: source_error_code::PERMISSION_DENIED,
        message: "pick the screen or window again in Studio".to_owned(),
    }
}

/// `portal:` and 32 random hex digits.
fn new_id() -> io::Result<String> {
    let mut random = [0_u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    let mut id = String::from(PORTAL_ID_PREFIX);
    for byte in random {
        // Writing to a `String` cannot fail.
        let _ = write!(id, "{byte:02x}");
    }
    Ok(id)
}

#[cfg(test)]
pub(super) mod fake;

#[cfg(test)]
mod tests;
