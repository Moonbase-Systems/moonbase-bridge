//! Global hotkeys through the `GlobalShortcuts` portal.
//!
//! The system decides: it may ask the user, assign other keys than the ones Bridge prefers, or
//! refuse. Every call can wait for the user, so a thread of its own makes them and nothing else
//! blocks on it. [`PortalThread::set`] answers with what is known and [`OnChange`] runs when the
//! portal has said more.
//!
//! The id of a shortcut is the name of its action, not its keys, so the system recognises it
//! again. A new session, which may open the system's dialog, is made only when the list holds an
//! action the current one was not asked for. Keys changed in Studio therefore do not reach a
//! shortcut the system already knows: the user changes those in the system settings, and Studio
//! shows the keys the system assigned.

use std::collections::{HashMap, HashSet};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::str::FromStr as _;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use ashpd::AppID;
use ashpd::desktop::global_shortcuts::{BindShortcutsOptions, GlobalShortcuts, NewShortcut, Shortcut};
use ashpd::desktop::{CreateSessionOptions, Session};
use futures_util::{Stream, StreamExt as _};
use tokio::sync::mpsc;

use crate::hotkeys::{Chord, Hotkey, OnChange, OnPress, Registration};

/// App id Bridge registers with the portal; the menu entry of the package has the same name.
const APP_ID: &str = "pl.moonbasestudio.Bridge";
/// Quiet time before a new list is bound, so that a list edited key by key asks once.
const SETTLE: Duration = Duration::from_secs(1);
/// Longest wait for the portal to answer what needs no user.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest wait for the thread to end.
const STOP_TIMEOUT: Duration = Duration::from_secs(2);
/// Longest text of assigned keys that is passed on, in characters.
const MAX_KEYS_TEXT: usize = 80;

/// Whether the session bus has the portal. Asked once.
pub(crate) fn available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        let asked = std::thread::Builder::new()
            .name("hotkeys-probe".to_owned())
            .spawn(|| runtime()?.block_on(connect()).map(drop));
        match asked.map(std::thread::JoinHandle::join) {
            Ok(Ok(Ok(()))) => true,
            Ok(Ok(Err(error))) => {
                tracing::info!(%error, "no global shortcuts portal; there are no global hotkeys");
                false
            }
            _ => false,
        }
    })
}

fn runtime() -> io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread().enable_all().build()
}

/// The portal on a connection of its own, registered under [`APP_ID`].
async fn connect() -> io::Result<GlobalShortcuts> {
    let connect = async {
        let connection = ashpd::zbus::Connection::session().await.map_err(io::Error::other)?;
        // Newer portals want to know the app; older ones do not have the call.
        if let Ok(app) = AppID::from_str(APP_ID)
            && let Err(error) = ashpd::register_host_app_with_connection(connection.clone(), app).await
        {
            tracing::debug!(%error, "the portal did not take the app id");
        }
        GlobalShortcuts::with_connection(connection)
            .await
            .map_err(io::Error::other)
    };
    tokio::time::timeout(ANSWER_TIMEOUT, connect)
        .await
        .map_err(|_| io::Error::other("the portal did not answer in time"))?
}

#[derive(Default)]
struct Shared {
    /// The list of the last [`PortalThread::set`].
    wanted: Vec<Hotkey>,
    /// Action id to the text of the keys the system assigned.
    assigned: HashMap<String, String>,
    on_change: Option<Arc<OnChange>>,
}

impl Shared {
    fn registrations(&self) -> Vec<Registration> {
        self.wanted
            .iter()
            .map(|hotkey| {
                let keys = self.assigned.get(&hotkey.id).map(|text| clean(text));
                let keys = keys.filter(|text| !text.is_empty());
                Registration {
                    registered: keys.is_some(),
                    system_keys: keys,
                }
            })
            .collect()
    }
}

/// The system's text of the keys, for display: no control characters and not too long.
fn clean(text: &str) -> String {
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    text.trim().chars().take(MAX_KEYS_TEXT).collect()
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

enum Wake {
    Changed,
    Quit,
}

/// The running thread.
pub(crate) struct PortalThread {
    shared: Arc<Mutex<Shared>>,
    wake: mpsc::UnboundedSender<Wake>,
    done: Mutex<std_mpsc::Receiver<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl std::fmt::Debug for PortalThread {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("PortalThread").finish_non_exhaustive()
    }
}

impl PortalThread {
    pub(crate) fn start(on_press: OnPress) -> io::Result<Self> {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let (wake, wakes) = mpsc::unbounded_channel();
        let (ready, started) = std_mpsc::channel::<io::Result<()>>();
        let (done_sender, done) = std_mpsc::channel::<()>();
        let worker_shared = Arc::clone(&shared);
        let thread = std::thread::Builder::new().name("hotkeys".to_owned()).spawn(move || {
            // The sender drops when the thread ends, which is the "done" signal.
            let _done = done_sender;
            let runtime = match runtime() {
                Ok(runtime) => runtime,
                Err(error) => {
                    let _ = ready.send(Err(error));
                    return;
                }
            };
            runtime.block_on(async {
                let worker = Worker::new(worker_shared, wakes, on_press).await;
                match worker {
                    Ok(worker) => {
                        let _ = ready.send(Ok(()));
                        worker.run().await;
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error));
                    }
                }
            });
        })?;
        started
            .recv_timeout(ANSWER_TIMEOUT * 2)
            .map_err(|_| io::Error::other("the hotkey thread did not report in time"))??;
        Ok(Self {
            shared,
            wake,
            done: Mutex::new(done),
            thread: Some(thread),
        })
    }

    pub(crate) fn set(&self, hotkeys: &[Hotkey]) -> Vec<Registration> {
        let mut shared = lock(&self.shared);
        shared.wanted = hotkeys.to_vec();
        let _ = self.wake.send(Wake::Changed);
        shared.registrations()
    }

    pub(crate) fn current(&self) -> Vec<Registration> {
        lock(&self.shared).registrations()
    }

    pub(crate) fn watch(&self, on_change: OnChange) {
        let on_change = Arc::new(on_change);
        lock(&self.shared).on_change = Some(Arc::clone(&on_change));
        // The portal may have answered before anybody listened.
        on_change();
    }
}

impl Drop for PortalThread {
    fn drop(&mut self) {
        let _ = self.wake.send(Wake::Quit);
        let done = self.done.get_mut().unwrap_or_else(PoisonError::into_inner);
        if matches!(
            done.recv_timeout(STOP_TIMEOUT),
            Err(std_mpsc::RecvTimeoutError::Disconnected)
        ) && let Some(thread) = self.thread.take()
        {
            let _ = thread.join();
        }
    }
}

type Events<T> = Pin<Box<dyn Stream<Item = T>>>;

/// The bound session and the signal that it was closed from outside.
struct Open {
    session: Arc<Session<GlobalShortcuts>>,
    closed: Events<()>,
}

struct Worker {
    portal: GlobalShortcuts,
    shared: Arc<Mutex<Shared>>,
    wakes: mpsc::UnboundedReceiver<Wake>,
    on_press: OnPress,
    /// Ids pressed, and new assignments. The portal sends them to the owner of the session only.
    pressed: Events<String>,
    reassigned: Events<HashMap<String, String>>,
    open: Option<Open>,
    /// The ids the system was asked for since the hotkeys were last switched off.
    asked: HashSet<String>,
}

fn assignments(shortcuts: &[Shortcut]) -> HashMap<String, String> {
    shortcuts
        .iter()
        .map(|shortcut| (shortcut.id().to_owned(), shortcut.trigger_description().to_owned()))
        .collect()
}

impl Worker {
    async fn new(
        shared: Arc<Mutex<Shared>>,
        wakes: mpsc::UnboundedReceiver<Wake>,
        on_press: OnPress,
    ) -> io::Result<Self> {
        let portal = connect().await?;
        let pressed = portal.receive_activated().await.map_err(io::Error::other)?;
        let reassigned = portal.receive_shortcuts_changed().await.map_err(io::Error::other)?;
        Ok(Self {
            pressed: Box::pin(pressed.map(|event| event.shortcut_id().to_owned())),
            reassigned: Box::pin(reassigned.map(|event| assignments(event.shortcuts()))),
            portal,
            shared,
            wakes,
            on_press,
            open: None,
            asked: HashSet::new(),
        })
    }

    fn wanted(&self) -> Vec<Hotkey> {
        lock(&self.shared).wanted.clone()
    }

    fn needs_binding(&self) -> bool {
        lock(&self.shared)
            .wanted
            .iter()
            .any(|hotkey| !self.asked.contains(&hotkey.id))
    }

    fn assign(&self, assigned: HashMap<String, String>) {
        let on_change = {
            let mut shared = lock(&self.shared);
            shared.assigned = assigned;
            shared.on_change.clone()
        };
        if let Some(on_change) = on_change {
            on_change();
        }
    }

    async fn close(&mut self) {
        if let Some(open) = self.open.take() {
            close(&open.session).await;
        }
    }

    async fn run(mut self) {
        loop {
            if self.wanted().is_empty() {
                if self.open.is_some() || !self.asked.is_empty() {
                    self.close().await;
                    self.asked.clear();
                    self.assign(HashMap::new());
                }
            } else if self.needs_binding() {
                if !self.settle().await || !self.bind().await {
                    break;
                }
                continue;
            }
            let closed = async {
                match self.open.as_mut() {
                    Some(open) => drop(open.closed.next().await),
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                wake = self.wakes.recv() => if !matches!(wake, Some(Wake::Changed)) {
                    break;
                },
                Some(id) = self.pressed.next() => self.press(&id),
                Some(assigned) = self.reassigned.next() => self.assign(assigned),
                () = closed => {
                    tracing::info!("the system closed the shortcuts");
                    self.open = None;
                    self.assign(HashMap::new());
                }
            }
        }
        self.close().await;
    }

    /// Waits until the list stops changing. `false` on quit.
    async fn settle(&mut self) -> bool {
        loop {
            tokio::select! {
                wake = self.wakes.recv() => if !matches!(wake, Some(Wake::Changed)) {
                    return false;
                },
                () = tokio::time::sleep(SETTLE) => return true,
            }
        }
    }

    /// Makes a new session for the wanted list. Waits for the user as long as it takes, but gives
    /// up when the hotkeys are switched off. `false` on quit.
    async fn bind(&mut self) -> bool {
        let wanted = self.wanted();
        if wanted.is_empty() || !self.needs_binding() {
            return true;
        }
        self.close().await;
        let session = match tokio::time::timeout(
            ANSWER_TIMEOUT,
            self.portal.create_session(CreateSessionOptions::default()),
        )
        .await
        {
            Ok(Ok(session)) => session,
            other => {
                let error = other.map(|result| result.map(drop));
                tracing::warn!(?error, "cannot make a shortcut session");
                self.refused(&wanted);
                return true;
            }
        };
        let session = Arc::new(session);
        let closed = closed_of(Arc::clone(&session));
        let shortcuts: Vec<NewShortcut> = wanted
            .iter()
            .map(|hotkey| {
                NewShortcut::new(hotkey.id.clone(), hotkey.description.clone())
                    .preferred_trigger(trigger(hotkey.chord).as_deref())
            })
            .collect();
        let answer = {
            let binding = async {
                self.portal
                    .bind_shortcuts(&session, &shortcuts, None, BindShortcutsOptions::default())
                    .await?
                    .response()
            };
            tokio::pin!(binding);
            loop {
                tokio::select! {
                    answer = &mut binding => break Some(answer),
                    wake = self.wakes.recv() => {
                        if !matches!(wake, Some(Wake::Changed)) {
                            break None;
                        }
                        if lock(&self.shared).wanted.is_empty() {
                            break Some(Err(ashpd::Error::NoResponse));
                        }
                    }
                }
            }
        };
        match answer {
            None => {
                close(&session).await;
                return false;
            }
            Some(Ok(bound)) => {
                let assigned = assignments(bound.shortcuts());
                for (id, keys) in &assigned {
                    tracing::debug!(id, keys = clean(keys), "shortcut bound");
                }
                tracing::info!(asked = wanted.len(), bound = assigned.len(), "global shortcuts bound");
                self.asked = wanted.iter().map(|hotkey| hotkey.id.clone()).collect();
                self.open = Some(Open { session, closed });
                self.assign(assigned);
            }
            Some(Err(error)) => {
                tracing::info!(%error, "the system did not bind the shortcuts");
                close(&session).await;
                self.refused(&wanted);
            }
        }
        true
    }

    /// Remembers that the system was asked, so that it is not asked again until the list gets a
    /// new action or the hotkeys are switched off and on.
    fn refused(&mut self, wanted: &[Hotkey]) {
        self.asked = wanted.iter().map(|hotkey| hotkey.id.clone()).collect();
        self.assign(HashMap::new());
    }

    fn press(&self, id: &str) {
        let index = {
            let shared = lock(&self.shared);
            shared.wanted.iter().position(|hotkey| hotkey.id == id)
        };
        if let Some(index) = index
            && catch_unwind(AssertUnwindSafe(|| (self.on_press)(index))).is_err()
        {
            tracing::error!("handling a global hotkey failed");
        }
    }
}

/// One item when the system closes `session`.
fn closed_of(session: Arc<Session<GlobalShortcuts>>) -> Events<()> {
    Box::pin(futures_util::stream::once(async move {
        match session.receive_closed().await {
            Ok(events) => drop(std::pin::pin!(events).next().await),
            Err(_) => std::future::pending().await,
        }
    }))
}

async fn close(session: &Session<GlobalShortcuts>) {
    if let Ok(Err(error)) = tokio::time::timeout(Duration::from_secs(1), session.close()).await {
        tracing::debug!(%error, "cannot close the shortcut session");
    }
}

/// The chord as the shortcuts specification writes it, for example `CTRL+ALT+1`. `None` for a
/// key without a name there.
fn trigger(chord: Chord) -> Option<String> {
    let digit = |base: u16| (chord.vk >= base && chord.vk < base + 10).then(|| chord.vk - base);
    let key = if let Some(n) = digit(0x30) {
        n.to_string()
    } else if let Some(n) = digit(0x60) {
        format!("KP_{n}")
    } else if (0x41..=0x5A).contains(&chord.vk) {
        char::from(u8::try_from(chord.vk).ok()?)
            .to_ascii_lowercase()
            .to_string()
    } else if (0x70..=0x87).contains(&chord.vk) {
        format!("F{}", chord.vk - 0x6F)
    } else {
        return None;
    };
    let mut text = String::new();
    for (held, name) in [
        (chord.ctrl, "CTRL+"),
        (chord.alt, "ALT+"),
        (chord.shift, "SHIFT+"),
        (chord.win, "LOGO+"),
    ] {
        if held {
            text.push_str(name);
        }
    }
    text.push_str(&key);
    Some(text)
}

#[cfg(test)]
#[path = "hotkeys_tests.rs"]
mod tests;
