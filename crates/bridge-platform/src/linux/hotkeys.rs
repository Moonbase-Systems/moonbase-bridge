//! Global hotkeys through the `GlobalShortcuts` portal.
//!
//! The system decides: it may ask the user, assign other keys than the ones Bridge prefers, or
//! refuse. Every call can wait for the user, so a task on the portal thread makes them and nothing
//! else blocks on it. [`PortalThread::set`] answers with what is known and [`OnChange`] runs when the
//! portal has said more.
//!
//! The id of a shortcut is the name of its action, not its keys, so the system recognises it
//! again. A new session, which may open the system's dialog, is made only when the list holds an
//! action the current one was not asked for. Keys changed in Studio therefore do not reach a
//! shortcut the system already knows: the user changes those in the system settings, and Studio
//! shows the keys the system assigned.
//!
//! A portal that starts again knows nothing of the shortcuts, so they are bound anew, unless the
//! user said no to them.

use std::collections::{HashMap, HashSet};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use ashpd::desktop::global_shortcuts::{BindShortcutsOptions, GlobalShortcuts, NewShortcut, Shortcut};
use ashpd::desktop::{CreateSessionOptions, Session};
use futures_util::{Stream, StreamExt as _};
use tokio::sync::mpsc;

use super::portal_dbus::{self, Bus, PROBE_TIMEOUT};
use crate::hotkeys::{Chord, Hotkey, OnChange, OnPress, Registration};

/// Quiet time before a new list is bound, so that a list edited key by key asks once.
const SETTLE: Duration = Duration::from_secs(1);
/// Longest wait for the portal to answer what needs no user.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest wait for the thread to end.
const STOP_TIMEOUT: Duration = Duration::from_secs(2);
/// Longest text of assigned keys that is passed on, in characters.
const MAX_KEYS_TEXT: usize = 80;

/// The question whether there is a portal, on its way or answered.
struct Probe {
    started: Instant,
    answer: Mutex<std_mpsc::Receiver<bool>>,
    available: OnceLock<bool>,
}

fn probe() -> &'static Probe {
    static PROBE: OnceLock<Probe> = OnceLock::new();
    PROBE.get_or_init(|| {
        let (sender, answer) = std_mpsc::channel();
        if let Some((runtime, bus)) = portal_dbus::session() {
            runtime.spawn(async move {
                let found = connect_within(&bus, PROBE_TIMEOUT)
                    .await
                    .inspect_err(
                        |error| tracing::info!(%error, "no global shortcuts portal; there are no global hotkeys"),
                    )
                    .is_ok();
                let _ = sender.send(found);
            });
        }
        Probe {
            started: Instant::now(),
            answer: Mutex::new(answer),
            available: OnceLock::new(),
        }
    })
}

/// Asks in the background, so that the start waits for this portal and for the others at the same
/// time and not one after another.
pub(crate) fn begin_probe() {
    let _ = probe();
}

/// Whether the session bus has the portal. Asked once.
pub(crate) fn available() -> bool {
    let probe = probe();
    *probe.available.get_or_init(|| {
        let answer = probe.answer.lock().unwrap_or_else(PoisonError::into_inner);
        answer
            .recv_timeout(PROBE_TIMEOUT.saturating_sub(probe.started.elapsed()))
            .unwrap_or(false)
    })
}

/// The portal on the connection of the process.
pub(super) async fn connect(bus: &Bus) -> io::Result<GlobalShortcuts> {
    connect_within(bus, ANSWER_TIMEOUT).await
}

async fn connect_within(bus: &Bus, limit: Duration) -> io::Result<GlobalShortcuts> {
    let connect = async {
        let connection = bus.connection().await.map_err(io::Error::other)?;
        // `ashpd` makes its proxy also where the portal lacks the interface; only an answer of
        // the interface itself says that it is there.
        ashpd::zbus::Proxy::new(
            &connection,
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.GlobalShortcuts",
        )
        .await
        .map_err(io::Error::other)?
        .get_property::<u32>("version")
        .await
        .map_err(io::Error::other)?;
        GlobalShortcuts::with_connection(connection)
            .await
            .map_err(io::Error::other)
    };
    tokio::time::timeout(limit, connect)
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

/// The running task.
pub(crate) struct PortalThread {
    shared: Arc<Mutex<Shared>>,
    wake: mpsc::UnboundedSender<Wake>,
    done: Mutex<std_mpsc::Receiver<()>>,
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
        let (runtime, bus) = portal_dbus::session().ok_or_else(|| io::Error::other("no portal thread"))?;
        runtime.spawn(async move {
            // The sender drops when the task ends, which is the "done" signal.
            let _done = done_sender;
            match Worker::new(bus, worker_shared, wakes, on_press).await {
                Ok(worker) => {
                    let _ = ready.send(Ok(()));
                    worker.run().await;
                }
                Err(error) => {
                    let _ = ready.send(Err(error));
                }
            }
        });
        started
            .recv_timeout(ANSWER_TIMEOUT * 2)
            .map_err(|_| io::Error::other("the hotkey thread did not report in time"))??;
        Ok(Self {
            shared,
            wake,
            done: Mutex::new(done),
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
        // Until the session is closed, or the wait is given up.
        let done = self.done.get_mut().unwrap_or_else(PoisonError::into_inner);
        let _ = done.recv_timeout(STOP_TIMEOUT);
    }
}

type Events<T> = Pin<Box<dyn Stream<Item = T> + Send>>;

/// The bound session and the signal that it was closed from outside.
struct Open {
    session: Arc<Session<GlobalShortcuts>>,
    closed: Events<()>,
}

/// The portal and what it reports. The portal sends it to the owner of the session only.
struct Link {
    portal: GlobalShortcuts,
    /// Ids pressed.
    pressed: Events<String>,
    /// New assignments.
    reassigned: Events<HashMap<String, String>>,
}

impl Link {
    async fn new(bus: &Bus) -> io::Result<Self> {
        let portal = connect(bus).await?;
        let pressed = portal.receive_activated().await.map_err(io::Error::other)?;
        let reassigned = portal.receive_shortcuts_changed().await.map_err(io::Error::other)?;
        Ok(Self {
            pressed: Box::pin(pressed.map(|event| event.shortcut_id().to_owned())),
            reassigned: Box::pin(reassigned.map(|event| assignments(event.shortcuts()))),
            portal,
        })
    }
}

struct Worker {
    bus: Arc<Bus>,
    link: Link,
    /// One item whenever a portal starts.
    starts: Events<()>,
    /// The portal started again and `link` is still the one to the old portal.
    stale: bool,
    shared: Arc<Mutex<Shared>>,
    wakes: mpsc::UnboundedReceiver<Wake>,
    on_press: OnPress,
    open: Option<Open>,
    /// The ids the system was asked for since the hotkeys were last switched off.
    asked: HashSet<String>,
    /// The user answered the last question with no.
    denied: bool,
}

fn assignments(shortcuts: &[Shortcut]) -> HashMap<String, String> {
    shortcuts
        .iter()
        .map(|shortcut| (shortcut.id().to_owned(), readable(shortcut.trigger_description())))
        .collect()
}

/// The keys as people write them. GNOME describes a shortcut as `Press <Control><Alt>1`, with the
/// first word in the user's language: this makes `Ctrl+Alt+1` of it. Any other text stays as it is.
fn readable(description: &str) -> String {
    let gtk = || {
        let mut rest = &description[description.find('<')?..];
        let mut keys = Vec::new();
        while let Some(tail) = rest.strip_prefix('<') {
            let (name, after) = tail.split_once('>')?;
            keys.push(match name {
                "Control" | "Primary" => "Ctrl",
                "Alt" | "Shift" | "Super" | "Meta" | "Hyper" => name,
                _ => return None,
            });
            rest = after;
        }
        let one_key = !rest.is_empty() && !rest.contains(|c: char| c.is_whitespace() || matches!(c, '<' | '>'));
        one_key.then(|| {
            keys.push(rest);
            keys.join("+")
        })
    };
    gtk().unwrap_or_else(|| description.to_owned())
}

impl Worker {
    async fn new(
        bus: Arc<Bus>,
        shared: Arc<Mutex<Shared>>,
        wakes: mpsc::UnboundedReceiver<Wake>,
        on_press: OnPress,
    ) -> io::Result<Self> {
        // Before the link, so that no start after it is missed.
        let starts = async {
            let connection = bus.connection().await?;
            portal_dbus::portal_starts(&connection).await
        };
        let starts = tokio::time::timeout(ANSWER_TIMEOUT, starts)
            .await
            .map_err(|_| io::Error::other("the bus did not answer in time"))?
            .map_err(io::Error::other)?;
        Ok(Self {
            link: Link::new(&bus).await?,
            bus,
            starts: Box::pin(starts),
            stale: false,
            shared,
            wakes,
            on_press,
            open: None,
            asked: HashSet::new(),
            denied: false,
        })
    }

    /// Goes on with the portal that started again.
    async fn follow(&mut self) {
        self.stale = false;
        self.open = None;
        self.assign(HashMap::new());
        match Link::new(&self.bus).await {
            Ok(link) => {
                self.link = link;
                if !self.denied {
                    self.asked.clear();
                }
            }
            Err(error) => tracing::warn!(%error, "no global shortcuts after a new start of the portal"),
        }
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
            if self.stale {
                self.follow().await;
            }
            if self.wanted().is_empty() {
                if self.open.is_some() || !self.asked.is_empty() {
                    self.close().await;
                    self.asked.clear();
                    self.denied = false;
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
                Some(()) = self.starts.next() => self.stale = true,
                Some(id) = self.link.pressed.next() => self.press(&id),
                Some(assigned) = self.link.reassigned.next() => self.assign(assigned),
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
        // No limit here either: the portal of Hyprland answers nobody while its screen dialog is open.
        let work = self.link.portal.create_session(CreateSessionOptions::default());
        let session = match unless_off(&mut self.wakes, &mut self.starts, &self.shared, work).await {
            Waited::Done(Ok(session)) => session,
            Waited::Done(Err(error)) => {
                tracing::warn!(%error, "cannot make a shortcut session");
                self.refused(&wanted);
                return true;
            }
            Waited::Off => return true,
            Waited::Restarted => {
                self.stale = true;
                return true;
            }
            Waited::Quit => return false,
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
        let work = async {
            self.link
                .portal
                .bind_shortcuts(&session, &shortcuts, None, BindShortcutsOptions::default())
                .await?
                .response()
        };
        let answer = match unless_off(&mut self.wakes, &mut self.starts, &self.shared, work).await {
            Waited::Done(answer) => Some(answer),
            // The session went with the old portal.
            Waited::Restarted => {
                self.stale = true;
                return true;
            }
            Waited::Off => Some(Err(ashpd::Error::NoResponse)),
            Waited::Quit => None,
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
                self.denied = false;
                self.open = Some(Open { session, closed });
                self.assign(assigned);
            }
            Some(Err(error)) => {
                tracing::info!(%error, "the system did not bind the shortcuts");
                close(&session).await;
                self.denied = matches!(error, ashpd::Error::Response(_));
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

enum Waited<T> {
    Done(T),
    /// The hotkeys were switched off.
    Off,
    /// The portal started again, so the old one will not answer.
    Restarted,
    Quit,
}

/// Waits for `work` as long as it takes, unless the hotkeys are switched off, the portal
/// starts again or Bridge quits.
async fn unless_off<T>(
    wakes: &mut mpsc::UnboundedReceiver<Wake>,
    starts: &mut Events<()>,
    shared: &Mutex<Shared>,
    work: impl Future<Output = T>,
) -> Waited<T> {
    tokio::pin!(work);
    loop {
        tokio::select! {
            done = &mut work => return Waited::Done(done),
            Some(()) = starts.next() => return Waited::Restarted,
            wake = wakes.recv() => {
                if !matches!(wake, Some(Wake::Changed)) {
                    return Waited::Quit;
                }
                if lock(shared).wanted.is_empty() {
                    return Waited::Off;
                }
            }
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
