//! Capture sessions shared between consumers (D6).
//!
//! A camera cannot be opened twice, and two elements showing the same display should not capture
//! it twice. [`SourceManager`] keeps one session per [`SessionKey`] and hands every consumer a
//! [`Subscription`]. A session stays open for [`LINGER`] after its last subscription is gone, so
//! switching Program to a scene without the source and back does not reopen the device.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::browser::{BrowserKey, MAX_IDLE_PAGES, admit};
use crate::camera::CameraRequest;
use crate::film::{FilmAction, FilmHold, FilmState};
use crate::frame::VideoFrame;
use crate::live::{LiveError, LiveSink, LiveSource, LiveStatus};
use crate::pick::PORTAL_ID_PREFIX;
use crate::video::VideoKey;

/// How long an unused session stays open.
pub const LINGER: Duration = Duration::from_secs(10);

/// How long to wait before opening a failed session again.
pub const RETRY: Duration = Duration::from_secs(2);

/// Waits between tries to reopen a session after its GPU device was lost (D12): the first try is
/// at once, then these, the last one repeating. A session back to `Live` returns to [`RETRY`].
pub const RECOVERY_DELAYS: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
];

/// Films whose last picture is kept after their session closed.
const KEPT_FILMS: usize = 4;

/// What a session captures. Two consumers with equal keys share one session.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SessionKey {
    /// A display, with or without the cursor (D5).
    ///
    /// Program Output and Studio Preview share this key. Preview used to open a second session;
    /// it joins this one instead, so a monitor is captured once.
    Display {
        /// The monitor device path.
        id: String,
        /// Whether the cursor is drawn into the frames.
        cursor: bool,
    },
    /// A window, found by its id and title (D4).
    Window {
        /// `window:{exe}:{class}:{hwnd}`.
        id: String,
        /// The title the operator picked.
        title: Option<String>,
        /// Whether the cursor is drawn into the frames.
        cursor: bool,
    },
    /// A camera. A device opens once, so [`SourceManager::camera_key`] gives every consumer the
    /// key of the session that is already open.
    Camera {
        /// The device id.
        id: String,
        /// The size and rate the session asks the camera for.
        request: CameraRequest,
    },
    /// A video file of the project, decoded once for every element with the same settings.
    Video(VideoKey),
    /// A web page, drawn by the browser engine. Its `Debug` prints scheme and host only.
    Browser(BrowserKey),
}

impl SessionKey {
    /// Whether the session draws through the renderer's GPU share, and so must reopen when the
    /// renderer is rebuilt on a new device. Displays, windows and web pages do on Windows; cameras
    /// and video files go through memory. So does everything on Linux: reopening a screen of the
    /// portal would spend its restore token, and a page would load again for nothing.
    pub fn shares_with_renderer(&self) -> bool {
        match self {
            Self::Display { id, .. } | Self::Window { id, .. } => !id.starts_with(PORTAL_ID_PREFIX),
            Self::Browser(_) => !cfg!(target_os = "linux"),
            Self::Camera { .. } | Self::Video(_) => false,
        }
    }
}

/// An open capture. Dropping it closes the device.
pub trait Session: Send {
    /// The number of consumers changed, or the session was just opened. A video file pauses
    /// while nobody shows it; devices keep capturing.
    ///
    /// Called with the manager locked: it must not block and must not call the manager.
    fn consumers_changed(&self, _count: usize) {}

    /// The operator acted on the film of this session. Only a video file reacts.
    ///
    /// `Pause` and `Play` say that the hold in [`LiveSink::film`] changed or must be read again: the
    /// session sets its clock from it, and never decides anything else. `Stop` and `Restart` say
    /// that the film starts over (a stopped one stays at its first frame, as the hold says). The
    /// manager has decided what an action means: an ended film that plays again gets `Restart`.
    ///
    /// Called with the manager locked, like [`Session::consumers_changed`]: it must not block and
    /// must not call the manager.
    fn film(&self, _action: FilmAction) {}
}

/// Opens sessions. Runs on the manager thread, never on the caller of `acquire`.
pub trait SessionFactory: Send + Sync {
    /// Opens `key` and publishes into `sink`. An error becomes the source's `Failed` status and
    /// the manager tries again after [`RETRY`].
    fn open(&self, key: &SessionKey, sink: LiveSink) -> Result<Box<dyn Session>, LiveError>;
}

struct Entry {
    refs: usize,
    idle_since: Option<Instant>,
    sink: LiveSink,
    source: LiveSource,
    session: Option<Box<dyn Session>>,
    /// When to open, `None` while open or while a try is running.
    next_open: Option<Instant>,
    opening: bool,
    /// Reopening after a lost GPU device: delays follow [`RECOVERY_DELAYS`] until `Live`.
    recovering: bool,
    /// Failed tries in a row while recovering.
    failures: u32,
    /// Bumped by [`SourceManager::restart`]. An open that started before is thrown away.
    generation: u64,
    /// [`SourceManager::restart`] asked to close this session and open it again at once.
    restart_now: bool,
    /// When the limits of shown pages refused this page. It does not count against them.
    refused_at: Option<Instant>,
    /// The failure the log has already. The same one again, at every retry, is only for debugging.
    logged: Option<LiveError>,
}

impl Entry {
    /// Tells the open session how many consumers it has.
    fn consumers_changed(&self) {
        if let Some(session) = &self.session {
            session.consumers_changed(self.refs);
        }
    }

    /// Whether the log does not have this failure yet since the source last worked.
    fn is_news(&mut self, error: &LiveError) -> bool {
        self.logged.replace(error.clone()).as_ref() != Some(error)
    }

    /// The source gives a picture: the next failure is news again.
    fn works(&mut self) {
        self.logged = None;
        if self.recovering {
            // Back after a lost device: later failures wait the plain retry again.
            self.recovering = false;
            self.failures = 0;
        }
    }

    /// When to try again after a failure at `now`.
    fn retry_at(&mut self, now: Instant, retry: Duration) -> Instant {
        if !self.recovering {
            return now + retry;
        }
        self.failures += 1;
        let index = usize::try_from(self.failures - 1)
            .unwrap_or(usize::MAX)
            .min(RECOVERY_DELAYS.len() - 1);
        now + RECOVERY_DELAYS[index]
    }
}

/// What the operator did to one film, and what the manager knows of its end. It outlives the
/// sessions: a hold survives the linger, a failure and a change of `sound`.
#[derive(Debug, Default, Clone, Copy)]
struct FilmRecord {
    hold: Option<FilmHold>,
    /// The film reached its end. Copied from the open sessions, kept when they are gone.
    ended: bool,
    /// The film starts at the first frame the next time a session opens.
    from_start: bool,
}

struct Inner {
    entries: Mutex<HashMap<SessionKey, Entry>>,
    /// Always locked after `entries`.
    films: Mutex<HashMap<VideoKey, FilmRecord>>,
    /// The last picture of films whose session closed, the oldest first, so that the next session of
    /// the film shows it until it has a picture of its own. Always locked after `entries`.
    kept: Mutex<Vec<(VideoKey, Arc<VideoFrame>)>>,
    /// What was last reported to `on_films_changed`.
    reported: Mutex<HashMap<VideoKey, FilmState>>,
    /// Told on the manager thread, without a lock, that the films that do not play changed.
    films_changed: OnceLock<Arc<dyn Fn() + Send + Sync>>,
    factory: Box<dyn SessionFactory>,
    linger: Duration,
    retry: Duration,
    wake: Condvar,
    stop: AtomicBool,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, HashMap<SessionKey, Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn kept_lock(&self) -> MutexGuard<'_, Vec<(VideoKey, Arc<VideoFrame>)>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The picture a new session of `film` starts with: the newest of the sessions that are open,
    /// or else the one kept from a session that closed. Takes it out of the kept ones.
    fn seed_for(&self, entries: &HashMap<SessionKey, Entry>, film: &VideoKey) -> Option<Arc<VideoFrame>> {
        let mut kept = self.kept_lock();
        let position = kept.iter().position(|(key, _)| key == film);
        let kept = position.map(|position| kept.remove(position).1);
        entries
            .iter()
            .filter(|(key, _)| matches!(key, SessionKey::Video(video) if video.film() == *film))
            .filter_map(|(_, entry)| entry.sink.frame())
            .chain(kept)
            .max_by_key(|frame| frame.seq)
    }

    /// Keeps the picture of a film whose session closed, the newest last. It is stamped 0, which no
    /// frame of a decoder has: the session that gets it as its first picture is a new one, and the
    /// picture is older than anything it will publish.
    fn keep(&self, film: VideoKey, frame: &VideoFrame) {
        let frame = Arc::new(VideoFrame {
            seq: 0,
            ..frame.clone()
        });
        let mut kept = self.kept_lock();
        kept.retain(|(key, _)| *key != film);
        if kept.len() >= KEPT_FILMS {
            kept.remove(0);
        }
        kept.push((film, frame));
    }

    fn films_lock(&self) -> MutexGuard<'_, HashMap<VideoKey, FilmRecord>> {
        self.films.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The entries that play `film`, with the keys of their sessions.
fn film_entries<'a>(
    entries: &'a mut HashMap<SessionKey, Entry>,
    film: &'a VideoKey,
) -> impl Iterator<Item = &'a mut Entry> {
    entries
        .iter_mut()
        .filter(move |(key, _)| matches!(key, SessionKey::Video(video) if video.film() == *film))
        .map(|(_, entry)| entry)
}

/// Copies the end of every open film session into the records, so it outlives the session, and
/// forgets a start from the first frame that a session has taken.
fn sync_films(entries: &HashMap<SessionKey, Entry>, films: &mut HashMap<VideoKey, FilmRecord>) {
    let mut open: HashMap<VideoKey, (bool, bool)> = HashMap::new();
    for (key, entry) in entries {
        let SessionKey::Video(video) = key else {
            continue;
        };
        // The scene preview's copy says nothing about the film.
        if video.preview || entry.session.is_none() {
            continue;
        }
        let state = open.entry(video.film()).or_default();
        state.0 |= entry.sink.film().ended();
        state.1 |= entry.sink.film().from_start();
    }
    for (film, (ended, pending)) in open {
        if let Some(record) = films.get_mut(&film) {
            record.ended = ended;
            record.from_start &= pending;
        } else if ended {
            films.insert(
                film,
                FilmRecord {
                    ended,
                    ..FilmRecord::default()
                },
            );
        }
    }
    films.retain(|_, record| record.hold.is_some() || record.ended || record.from_start);
}

/// The films that do not play.
fn film_report(films: &HashMap<VideoKey, FilmRecord>) -> HashMap<VideoKey, FilmState> {
    films
        .iter()
        .filter_map(|(film, record)| {
            let state = match record.hold {
                Some(hold) => FilmState::Held(hold),
                None if record.ended => FilmState::Ended,
                None => return None,
            };
            Some((film.clone(), state))
        })
        .collect()
}

/// One shared capture session per key.
pub struct SourceManager {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for SourceManager {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("SourceManager").finish_non_exhaustive()
    }
}

impl SourceManager {
    /// A manager with its own thread that opens, retries, and closes sessions.
    pub fn spawn(factory: Box<dyn SessionFactory>) -> std::io::Result<Self> {
        let manager = Self::manual(factory, LINGER, RETRY);
        let inner = Arc::clone(&manager.inner);
        thread::Builder::new().name("sources".to_owned()).spawn(move || {
            while !inner.stop.load(Ordering::Relaxed) {
                let entries = inner.lock();
                let (entries, _) = inner
                    .wake
                    .wait_timeout(entries, Duration::from_millis(250))
                    .unwrap_or_else(PoisonError::into_inner);
                drop(entries);
                if inner.stop.load(Ordering::Relaxed) {
                    return;
                }
                sweep(&inner, Instant::now());
            }
        })?;
        Ok(manager)
    }

    /// A manager without a thread. Tests call [`SourceManager::sweep`] with the time they choose.
    pub fn manual(factory: Box<dyn SessionFactory>, linger: Duration, retry: Duration) -> Self {
        Self {
            inner: Arc::new(Inner {
                entries: Mutex::new(HashMap::new()),
                films: Mutex::new(HashMap::new()),
                kept: Mutex::new(Vec::new()),
                reported: Mutex::new(HashMap::new()),
                films_changed: OnceLock::new(),
                factory,
                linger,
                retry,
                wake: Condvar::new(),
                stop: AtomicBool::new(false),
            }),
        }
    }

    /// Takes part in the session for `key`, opening it when nobody has. Never blocks on the
    /// device: until the session is open the source has no frame and the status is `Starting`.
    pub fn acquire(&self, key: SessionKey) -> Subscription {
        let source = {
            let mut entries = self.inner.lock();
            if let SessionKey::Camera { id, .. } = &key {
                // A camera cannot be opened twice. A session of the same device with another
                // request that nobody uses any more makes room instead of waiting out the linger.
                let linger = self.inner.linger;
                for (other, entry) in entries.iter_mut() {
                    if other != &key
                        && entry.refs == 0
                        && matches!(other, SessionKey::Camera { id: other_id, .. } if other_id == id)
                    {
                        entry.idle_since = Instant::now().checked_sub(linger);
                    }
                }
            }
            // A new session of a film shows the last picture of the film until it has its own: the
            // renderer lets go of the old session at the same moment, and the scene behind would
            // show for as long as `ffmpeg` takes to start.
            let seed = match &key {
                SessionKey::Video(video) if !video.restart_on_activate && !entries.contains_key(&key) => {
                    self.inner.seed_for(&entries, &video.film())
                }
                _ => None,
            };
            let entry = entries.entry(key.clone()).or_insert_with(|| {
                let (sink, source) = LiveSink::new();
                // The preview's copy of a film takes the hold, the end and the start of the film of
                // Program when it opens, so a film the operator stopped does not play in it.
                if let SessionKey::Video(video) = &key
                    && let Some(record) = self.inner.films_lock().get(&video.program().film())
                {
                    let film = sink.film();
                    film.set_hold(record.hold);
                    film.set_ended(record.ended);
                    film.set_from_start(record.from_start);
                }
                if let Some(frame) = seed {
                    sink.seed_frame(frame);
                }
                Entry {
                    refs: 0,
                    idle_since: None,
                    sink,
                    source,
                    session: None,
                    next_open: Some(Instant::now()),
                    opening: false,
                    recovering: false,
                    failures: 0,
                    generation: 0,
                    restart_now: false,
                    refused_at: None,
                    logged: None,
                }
            });
            entry.refs += 1;
            entry.idle_since = None;
            entry.consumers_changed();
            let source = entry.source.clone();
            if let SessionKey::Browser(page) = &key {
                // A page is opened once per address, as a camera per device: the same address with
                // other settings that nobody uses any more does not wait out the linger time.
                let linger = self.inner.linger;
                for (other, entry) in entries.iter_mut() {
                    if other != &key
                        && entry.refs == 0
                        && matches!(other, SessionKey::Browser(old) if old.url == page.url)
                    {
                        entry.idle_since = Instant::now().checked_sub(linger);
                    }
                }
                trim_idle_pages(&mut entries, linger);
            }
            source
        };
        self.inner.wake.notify_all();
        Subscription {
            inner: Arc::clone(&self.inner),
            key,
            source,
        }
    }

    /// One pass of the manager thread at time `now`: closes sessions unused for the linger
    /// time, opens the ones that are due, and reopens the ones that failed.
    pub fn sweep(&self, now: Instant) {
        sweep(&self.inner, now);
    }

    /// The display session Preview should join.
    ///
    /// An open session for `id` wins, and one whose cursor matches `cursor` wins over the other,
    /// so Preview follows Program when Program is already capturing. Otherwise the key is a new
    /// session with `cursor`. Two cursor settings still open two sessions: Windows Graphics
    /// Capture bakes the cursor into the frame.
    pub fn display_key(&self, id: &str, cursor: bool) -> SessionKey {
        self.joinable(
            |key| match key {
                SessionKey::Display {
                    id: existing,
                    cursor: key_cursor,
                } if existing == id => Some(*key_cursor == cursor),
                _ => None,
            },
            || SessionKey::Display {
                id: id.to_owned(),
                cursor,
            },
        )
    }

    /// The window session Preview should join, chosen like [`SourceManager::display_key`]. Program
    /// and Preview build the key from the same document fields, so the title is part of it.
    pub fn window_key(&self, id: &str, title: Option<&str>, cursor: bool) -> SessionKey {
        self.joinable(
            |key| match key {
                SessionKey::Window {
                    id: existing,
                    title: key_title,
                    cursor: key_cursor,
                } if existing == id && key_title.as_deref() == title => Some(*key_cursor == cursor),
                _ => None,
            },
            || SessionKey::Window {
                id: id.to_owned(),
                title: title.map(ToOwned::to_owned),
                cursor,
            },
        )
    }

    /// An open session `candidate` accepts, preferring one whose cursor matches (`Some(true)`),
    /// then the one with more consumers. `fresh` when there is none.
    fn joinable(
        &self,
        candidate: impl Fn(&SessionKey) -> Option<bool>,
        fresh: impl FnOnce() -> SessionKey,
    ) -> SessionKey {
        let entries = self.inner.lock();
        let mut chosen: Option<SessionKey> = None;
        let mut chosen_refs = 0_usize;
        let mut chosen_matches = false;
        for (key, entry) in entries.iter() {
            let Some(matches) = candidate(key) else {
                continue;
            };
            let better = chosen.is_none()
                || (matches && !chosen_matches)
                || (matches == chosen_matches && entry.refs > chosen_refs);
            if better {
                chosen = Some(key.clone());
                chosen_refs = entry.refs;
                chosen_matches = matches;
            }
        }
        chosen.unwrap_or_else(fresh)
    }

    /// The key a consumer of `id` should use: the session that is open for the camera when there
    /// is one, otherwise a new one asking for `request`. A second consumer joins the first
    /// instead of opening the device again with other settings.
    pub fn camera_key(&self, id: &str, request: CameraRequest) -> SessionKey {
        let entries = self.inner.lock();
        entries
            .iter()
            .filter(|(key, entry)| entry.refs > 0 && matches!(key, SessionKey::Camera { id: open, .. } if open == id))
            .max_by_key(|(_, entry)| entry.refs)
            .map_or_else(
                || SessionKey::Camera {
                    id: id.to_owned(),
                    request,
                },
                |(key, _)| key.clone(),
            )
    }

    /// Closes the sessions `which` selects and opens them again at once, with the same consumers
    /// (D12). Used when the renderer moved to a new GPU device: the sessions' shared textures and
    /// fences belong to the old one. Later failures wait [`RECOVERY_DELAYS`]. Each session forgets
    /// that the renderer could not use its GPU frames, so the new renderer gets to try.
    pub fn restart(&self, which: impl Fn(&SessionKey) -> bool, why: &LiveError) {
        let now = Instant::now();
        {
            let mut entries = self.inner.lock();
            for (key, entry) in entries.iter_mut().filter(|(key, _)| which(key)) {
                tracing::debug!(?key, "session restarts for a new GPU device");
                entry.sink.clear_gpu_failure();
                entry.generation += 1;
                entry.recovering = true;
                entry.failures = 0;
                if entry.session.is_some() {
                    // The manager thread closes it: dropping a session here could block the caller.
                    entry.restart_now = true;
                    entry.sink.clear_frame();
                    entry.sink.set_status(LiveStatus::Failed(why.clone()));
                } else if !entry.opening {
                    entry.next_open = Some(now);
                }
            }
        }
        self.inner.wake.notify_all();
    }

    /// Does what the operator asked to the film `film` (a key; its `sound` does not matter).
    ///
    /// A film nobody has open takes the action too: a hold is stored and applied when it opens, and
    /// a stop or a restart makes the next session start at the first frame. Every action is
    /// idempotent, except that each `Restart` starts the film again.
    ///
    /// | Action | Effect |
    /// | --- | --- |
    /// | `Pause` | Hold `Paused`. A stopped or ended film stays as it is. |
    /// | `Play` | Clears the hold. An ended film starts again. |
    /// | `Stop` | Hold `Stopped`, at the first frame. Nothing when it is stopped already. |
    /// | `Restart` | From `Stopped` the film just goes on; otherwise it starts again. |
    pub fn film(&self, film: &VideoKey, action: FilmAction) {
        let film = film.film();
        {
            let mut entries = self.inner.lock();
            let mut films = self.inner.films_lock();
            sync_films(&entries, &mut films);
            let record = films.entry(film.clone()).or_default();
            let (hold, restart) = match (action, record.hold) {
                (FilmAction::Pause, None) if !record.ended => (Some(FilmHold::Paused), false),
                (FilmAction::Pause, hold) => (hold, false),
                (FilmAction::Play, Some(_)) | (FilmAction::Restart, Some(FilmHold::Stopped)) => (None, false),
                (FilmAction::Play, None) => (None, record.ended),
                (FilmAction::Stop, Some(FilmHold::Stopped)) => (Some(FilmHold::Stopped), false),
                (FilmAction::Stop, _) => (Some(FilmHold::Stopped), true),
                (FilmAction::Restart, _) => (None, true),
            };
            record.hold = hold;
            let mut open = false;
            let shares_frames = !film.restart_on_activate;
            if restart && shares_frames {
                // The film starts over: its old picture must not come back as the first one of a
                // session that opens while nobody shows the film.
                self.inner.kept_lock().retain(|(key, _)| *key != film);
            }
            for entry in film_entries(&mut entries, &film) {
                let cell = entry.sink.film();
                cell.set_hold(hold);
                if restart {
                    cell.set_ended(false);
                    if entry.refs == 0 && shares_frames {
                        entry.sink.clear_frame();
                    }
                }
                match (&entry.session, restart) {
                    (Some(session), true) => {
                        open = true;
                        session.film(if hold.is_some() {
                            FilmAction::Stop
                        } else {
                            FilmAction::Restart
                        });
                    }
                    (Some(session), false) => {
                        open = true;
                        session.film(if hold.is_some() {
                            FilmAction::Pause
                        } else {
                            FilmAction::Play
                        });
                    }
                    (None, true) => cell.set_from_start(true),
                    (None, false) => {}
                }
            }
            if restart {
                record.ended = false;
                record.from_start = !open;
            }
            films.retain(|_, record| record.hold.is_some() || record.ended || record.from_start);
        }
        // The manager thread reports the change, so a caller that holds a lock of its own is safe.
        self.inner.wake.notify_all();
    }

    /// Forgets the holds of the films `keep` refuses: a new document no longer names them. A session
    /// that is open for one goes on playing. An end stays, because the decoder still holds it.
    pub fn retain_films(&self, keep: impl Fn(&VideoKey) -> bool) {
        {
            let mut entries = self.inner.lock();
            let mut films = self.inner.films_lock();
            sync_films(&entries, &mut films);
            for (film, record) in films.iter_mut().filter(|(film, _)| !keep(film)) {
                // The end is a fact about the decoder, so it stays: the film may come back.
                record.hold = None;
                record.from_start = false;
                for entry in film_entries(&mut entries, film) {
                    entry.sink.film().set_hold(None);
                    entry.sink.film().set_from_start(false);
                    if let Some(session) = &entry.session {
                        session.film(FilmAction::Play);
                    }
                }
            }
            films.retain(|_, record| record.hold.is_some() || record.ended || record.from_start);
        }
        self.inner.wake.notify_all();
    }

    /// The films that do not play: held by the operator, or ended. Any other film plays.
    pub fn film_states(&self) -> Vec<(VideoKey, FilmState)> {
        let entries = self.inner.lock();
        let mut films = self.inner.films_lock();
        sync_films(&entries, &mut films);
        film_report(&films).into_iter().collect()
    }

    /// Calls `notify` on the manager thread when [`SourceManager::film_states`] changed since the
    /// last call, within a quarter of a second of the change. Set it once. The call holds no lock.
    pub fn on_films_changed(&self, notify: Arc<dyn Fn() + Send + Sync>) {
        let _ = self.inner.films_changed.set(notify);
    }

    /// Keys and sources of every open or opening session, for `runtime.stats`.
    pub fn sessions(&self) -> Vec<(SessionKey, LiveSource)> {
        self.inner
            .lock()
            .iter()
            .map(|(key, entry)| (key.clone(), entry.source.clone()))
            .collect()
    }
}

impl Drop for SourceManager {
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::Relaxed);
        self.inner.wake.notify_all();
        // Sessions close when `Inner` drops, after the thread and the subscriptions let go.
        self.inner.lock().clear();
    }
}

/// Lets all but the newest [`MAX_IDLE_PAGES`] idle pages expire at once.
fn trim_idle_pages(entries: &mut HashMap<SessionKey, Entry>, linger: Duration) {
    let mut idle: Vec<(Instant, SessionKey)> = entries
        .iter()
        .filter(|(key, entry)| matches!(key, SessionKey::Browser(_)) && entry.refs == 0)
        .filter_map(|(key, entry)| Some((entry.idle_since?, key.clone())))
        .collect();
    if idle.len() <= MAX_IDLE_PAGES {
        return;
    }
    idle.sort_by_key(|(since, _)| std::cmp::Reverse(*since));
    for (_, key) in idle.into_iter().skip(MAX_IDLE_PAGES) {
        if let Some(entry) = entries.get_mut(&key) {
            // Already due, or the linger time before now.
            entry.idle_since = Instant::now().checked_sub(linger);
        }
    }
}

/// Removes the sessions nobody uses: the ones idle for the linger, and the ones whose film another
/// session shows. Their sessions go to `closing`, to be dropped without the lock, and the last
/// picture of a film that closes after the linger to `to_keep`.
fn close_unused(
    inner: &Inner,
    entries: &mut HashMap<SessionKey, Entry>,
    now: Instant,
    closing: &mut Vec<Box<dyn Session>>,
    to_keep: &mut Vec<(VideoKey, Arc<VideoFrame>)>,
) {
    // A film that is shown through another session (the other sound of it) has no use for an idle
    // one: that one would only wait out the linger.
    let shown: HashSet<VideoKey> = entries
        .iter()
        .filter(|(_, entry)| entry.refs > 0)
        .filter_map(|(key, _)| match key {
            SessionKey::Video(video) if !video.restart_on_activate => Some(video.film()),
            _ => None,
        })
        .collect();
    entries.retain(|key, entry| {
        let idle = entry.refs == 0 && !entry.opening;
        let video = match key {
            SessionKey::Video(video) if !video.restart_on_activate => Some(video),
            _ => None,
        };
        let replaced = idle && video.is_some_and(|video| shown.contains(&video.film()));
        let idle_too_long = idle
            && entry
                .idle_since
                .is_some_and(|since| now.saturating_duration_since(since) >= inner.linger);
        // The preview's copy keeps no picture: it would push out one a film of Program needs.
        if idle_too_long && let Some(video) = video.filter(|video| !video.preview) {
            // What the film showed last comes back with its next session. A failed session has
            // cleared its picture, so nothing stale is kept.
            if let Some(frame) = entry.sink.frame() {
                to_keep.push((video.film(), frame));
            }
        }
        if idle_too_long || replaced {
            closing.extend(entry.session.take());
        }
        !(idle_too_long || replaced)
    });
}

/// The pages that consumers show now, with their sizes, for the limits. Idle pages do not count.
fn shown_pages(entries: &HashMap<SessionKey, Entry>) -> HashMap<SessionKey, (u32, u32)> {
    entries
        .iter()
        .filter(|(_, entry)| entry.refs > 0 && entry.refused_at.is_none())
        .filter_map(|(key, _)| match key {
            SessionKey::Browser(page) => Some((key.clone(), (page.width, page.height))),
            _ => None,
        })
        .collect()
}

/// Whether a page that is due to open fits beside the pages `shown`. When it does not, it says
/// `unsupported` and tries again after `retry`.
fn admit_page(
    key: &SessionKey,
    entry: &mut Entry,
    shown: &mut HashMap<SessionKey, (u32, u32)>,
    now: Instant,
    retry: Duration,
) -> bool {
    let SessionKey::Browser(page) = key else {
        return true;
    };
    let size = (page.width, page.height);
    let others = shown.iter().filter(|(other, _)| *other != key).map(|(_, size)| *size);
    match admit(others, size) {
        Ok(()) => {
            if entry.refused_at.take().is_some() {
                entry.sink.set_status(LiveStatus::Starting);
            }
            shown.insert(key.clone(), size);
            true
        }
        Err(error) => {
            tracing::warn!(code = error.code, "{}", error.message);
            entry.refused_at = Some(now);
            shown.remove(key);
            entry.sink.clear_frame();
            entry.sink.set_status(LiveStatus::Failed(error));
            entry.next_open = Some(now + retry);
            false
        }
    }
}

fn sweep(inner: &Inner, now: Instant) {
    let mut closing: Vec<Box<dyn Session>> = Vec::new();
    let mut to_keep: Vec<(VideoKey, Arc<VideoFrame>)> = Vec::new();
    let mut opening: Vec<(SessionKey, LiveSink, u64)> = Vec::new();
    {
        let mut entries = inner.lock();
        // The end of a film is copied before its session can close.
        sync_films(&entries, &mut inner.films_lock());
        close_unused(inner, &mut entries, now, &mut closing, &mut to_keep);
        let mut shown = shown_pages(&entries);
        for (key, entry) in entries.iter_mut() {
            if entry.refs == 0 || entry.opening {
                continue;
            }
            let status = entry.sink.status();
            if entry.session.is_some() && status == LiveStatus::Live {
                entry.works();
            }
            // A session that reported a failure is closed and opened again after the delay.
            if entry.session.is_some() && matches!(status, LiveStatus::Failed(_)) {
                closing.extend(entry.session.take());
                if matches!(key, SessionKey::Browser(_)) {
                    // A dead page must not stay on the air. Its session blocks its own frames before
                    // it fails; this catches one that failed without clearing.
                    entry.sink.clear_frame();
                }
                let reset = entry.sink.take_device_reset() || std::mem::take(&mut entry.restart_now);
                entry.next_open = Some(if reset {
                    // The GPU device went away: the first try is at once (D12).
                    entry.recovering = true;
                    entry.failures = 0;
                    now
                } else {
                    entry.retry_at(now, inner.retry)
                });
            }
            if entry.session.is_none()
                && entry.next_open.is_some_and(|at| at <= now)
                && !admit_page(key, entry, &mut shown, now, inner.retry)
            {
                continue;
            }
            if entry.session.is_none() && entry.next_open.is_some_and(|at| at <= now) {
                entry.opening = true;
                entry.next_open = None;
                opening.push((key.clone(), entry.sink.clone(), entry.generation));
            }
        }
    }
    drop(closing);
    // Copied outside the lock: a picture is megabytes.
    for (film, frame) in to_keep {
        inner.keep(film, &frame);
    }
    for (key, sink, generation) in opening {
        let result = inner.factory.open(&key, sink.clone());
        let mut stale = None;
        {
            let mut entries = inner.lock();
            let Some(entry) = entries.get_mut(&key) else {
                continue;
            };
            entry.opening = false;
            if entry.generation == generation {
                match result {
                    Ok(session) => {
                        // The hold first: the clock must not run for a moment, and the consumers
                        // below must not resume a held film. A film started while this opened is
                        // read again, and a stop or restart that came in the meantime is applied.
                        let film = sink.film();
                        session.film(if film.hold().is_some() {
                            FilmAction::Pause
                        } else {
                            FilmAction::Play
                        });
                        if film.take_from_start() {
                            session.film(if film.hold().is_some() {
                                FilmAction::Stop
                            } else {
                                FilmAction::Restart
                            });
                        }
                        entry.session = Some(session);
                        // The consumers may have left while it was opening.
                        entry.consumers_changed();
                    }
                    Err(error) => {
                        if entry.is_news(&error) {
                            tracing::warn!(?key, code = error.code, "{}", error.message);
                        } else {
                            tracing::debug!(?key, code = error.code, "{}", error.message);
                        }
                        sink.clear_frame();
                        sink.set_status(LiveStatus::Failed(error));
                        if sink.take_device_reset() {
                            entry.recovering = true;
                        }
                        entry.next_open = Some(entry.retry_at(now, inner.retry));
                    }
                }
            } else {
                // A restart came while this was opening, maybe on the old GPU share: open again.
                stale = result.ok();
                entry.next_open = Some(now);
            }
        }
        drop(stale);
    }
    report_films(inner);
}

/// Tells the listener when the films that do not play changed.
fn report_films(inner: &Inner) {
    let Some(notify) = inner.films_changed.get() else {
        return;
    };
    let now = {
        let entries = inner.lock();
        let mut films = inner.films_lock();
        sync_films(&entries, &mut films);
        film_report(&films)
    };
    {
        let mut reported = inner.reported.lock().unwrap_or_else(PoisonError::into_inner);
        if *reported == now {
            return;
        }
        *reported = now;
    }
    notify();
}

/// A consumer's hold on a session. Dropping it starts the linger countdown when it was the last.
#[derive(Debug)]
pub struct Subscription {
    inner: Arc<Inner>,
    key: SessionKey,
    source: LiveSource,
}

impl Subscription {
    /// Where the frames come from.
    pub fn source(&self) -> &LiveSource {
        &self.source
    }

    /// What the subscription captures.
    pub fn key(&self) -> &SessionKey {
        &self.key
    }
}

impl std::fmt::Debug for Inner {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Inner").finish_non_exhaustive()
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let mut entries = self.inner.lock();
        if let Some(entry) = entries.get_mut(&self.key) {
            entry.refs = entry.refs.saturating_sub(1);
            if entry.refs == 0 {
                entry.idle_since = Some(Instant::now());
            }
            entry.consumers_changed();
        }
        if matches!(self.key, SessionKey::Browser(_)) {
            trim_idle_pages(&mut entries, self.inner.linger);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;
    use crate::frame::FramePixels;

    /// Runs inside `open`, as if something happened while the device was opening.
    type OnOpen = Box<dyn FnMut() + Send>;

    #[derive(Default)]
    struct Counts {
        opened: AtomicUsize,
        closed: AtomicUsize,
        /// Every call of `open`, failed or not.
        calls: AtomicUsize,
        fail: AtomicBool,
        /// The next failed opens report a removed GPU device.
        fail_reset: AtomicBool,
        sinks: Mutex<Vec<LiveSink>>,
        on_open: Mutex<Option<OnOpen>>,
    }

    struct Mock(Arc<Counts>);

    struct MockSession(Arc<Counts>);

    impl Session for MockSession {}

    impl Drop for MockSession {
        fn drop(&mut self) {
            self.0.closed.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl SessionFactory for Mock {
        fn open(&self, _: &SessionKey, sink: LiveSink) -> Result<Box<dyn Session>, LiveError> {
            self.0.calls.fetch_add(1, Ordering::SeqCst);
            if let Some(hook) = self.0.on_open.lock().expect("hook").as_mut() {
                hook();
            }
            if self.0.fail.load(Ordering::SeqCst) {
                if self.0.fail_reset.load(Ordering::SeqCst) {
                    sink.mark_device_reset();
                }
                return Err(LiveError {
                    code: "device_lost",
                    message: "gone".to_owned(),
                });
            }
            self.0.opened.fetch_add(1, Ordering::SeqCst);
            self.0.sinks.lock().expect("sinks").push(sink);
            Ok(Box::new(MockSession(Arc::clone(&self.0))))
        }
    }

    fn display() -> SessionKey {
        SessionKey::Display {
            id: "display-1".to_owned(),
            cursor: true,
        }
    }

    fn manager() -> (SourceManager, Arc<Counts>) {
        let counts = Arc::new(Counts::default());
        let manager = SourceManager::manual(
            Box::new(Mock(Arc::clone(&counts))),
            Duration::from_secs(10),
            Duration::from_secs(2),
        );
        (manager, counts)
    }

    fn opened(counts: &Counts) -> usize {
        counts.opened.load(Ordering::SeqCst)
    }

    fn closed(counts: &Counts) -> usize {
        counts.closed.load(Ordering::SeqCst)
    }

    fn camera(width: u32) -> SessionKey {
        SessionKey::Camera {
            id: "cam".to_owned(),
            request: CameraRequest {
                width,
                height: width * 9 / 16,
                frame_rate: 30,
            },
        }
    }

    #[test]
    fn a_second_consumer_of_a_camera_joins_the_open_session() {
        let (manager, counts) = manager();
        let request = CameraRequest {
            width: 1920,
            height: 1080,
            frame_rate: 30,
        };
        let first = manager.acquire(manager.camera_key("cam", request));
        manager.sweep(Instant::now());
        // The preview asks for less and still gets the key that is open.
        let smaller = CameraRequest { width: 640, ..request };
        let key = manager.camera_key("cam", smaller);
        assert_eq!(&key, first.key());
        let _second = manager.acquire(key);
        manager.sweep(Instant::now());
        assert_eq!(opened(&counts), 1);
    }

    #[test]
    fn a_camera_session_nobody_uses_makes_room_for_one_with_another_request() {
        let (manager, counts) = manager();
        let old = manager.acquire(camera(1280));
        manager.sweep(Instant::now());
        drop(old);
        // The operator changed the resolution: the device must be free before it opens again.
        let _new = manager.acquire(camera(1920));
        manager.sweep(Instant::now());
        manager.sweep(Instant::now());
        assert_eq!(
            closed(&counts),
            1,
            "the old session closed without waiting out the linger time"
        );
        assert_eq!(opened(&counts), 2);
    }

    #[test]
    fn two_consumers_share_one_session() {
        let (manager, counts) = manager();
        let first = manager.acquire(display());
        let second = manager.acquire(display());
        manager.sweep(Instant::now());
        assert_eq!(opened(&counts), 1);
        // Both see the frames the one session publishes.
        counts.sinks.lock().expect("sinks")[0].publish(VideoFrame::bgra(1, 0, 1, 1, 4, vec![0; 4]));
        assert_eq!(first.source().frames.borrow().as_ref().map(|frame| frame.seq), Some(1));
        assert_eq!(second.source().frames.borrow().as_ref().map(|frame| frame.seq), Some(1));
    }

    #[test]
    fn the_session_stays_until_the_last_consumer_has_been_gone_for_the_linger_time() {
        let (manager, counts) = manager();
        let first = manager.acquire(display());
        let second = manager.acquire(display());
        manager.sweep(Instant::now());
        drop(first);
        manager.sweep(Instant::now() + Duration::from_secs(60));
        assert_eq!(closed(&counts), 0, "one consumer is still here");
        drop(second);
        manager.sweep(Instant::now() + Duration::from_secs(9));
        assert_eq!(closed(&counts), 0, "inside the linger time");
        manager.sweep(Instant::now() + Duration::from_secs(11));
        assert_eq!(closed(&counts), 1);
        assert_eq!(opened(&counts), 1);
    }

    #[test]
    fn going_to_program_and_back_within_the_linger_time_reuses_the_session() {
        let (manager, counts) = manager();
        drop(manager.acquire(display()));
        manager.sweep(Instant::now());
        let again = manager.acquire(display());
        manager.sweep(Instant::now() + Duration::from_secs(30));
        assert_eq!(opened(&counts), 1, "no second open");
        assert_eq!(closed(&counts), 0, "a new consumer cancelled the countdown");
        drop(again);
    }

    #[test]
    fn a_preview_joins_the_display_session_program_already_opened() {
        let (manager, counts) = manager();
        let program = manager.acquire(SessionKey::Display {
            id: "display-1".to_owned(),
            cursor: false,
        });
        manager.sweep(Instant::now());
        let preview = manager.acquire(manager.display_key("display-1", true));
        manager.sweep(Instant::now());
        assert_eq!(opened(&counts), 1, "preview must not open a second capture");
        assert_eq!(preview.key(), program.key());
    }

    #[test]
    fn a_preview_opens_one_display_session_when_program_is_absent() {
        let (manager, counts) = manager();
        let preview = manager.acquire(manager.display_key("display-1", true));
        manager.sweep(Instant::now());
        assert_eq!(opened(&counts), 1);
        assert_eq!(
            preview.key(),
            &SessionKey::Display {
                id: "display-1".to_owned(),
                cursor: true,
            }
        );
    }

    fn window(title: &str, cursor: bool) -> SessionKey {
        SessionKey::Window {
            id: "window:chrome.exe:Chrome_WidgetWin_1:0x10".to_owned(),
            title: Some(title.to_owned()),
            cursor,
        }
    }

    #[test]
    fn a_preview_joins_the_window_session_program_already_opened() {
        let (manager, counts) = manager();
        let program = manager.acquire(window("Docs", false));
        manager.sweep(Instant::now());
        let preview =
            manager.acquire(manager.window_key("window:chrome.exe:Chrome_WidgetWin_1:0x10", Some("Docs"), true));
        manager.sweep(Instant::now());
        assert_eq!(opened(&counts), 1, "preview must not open a second capture");
        assert_eq!(preview.key(), program.key());
    }

    #[test]
    fn a_preview_opens_one_window_session_when_program_is_absent() {
        let (manager, counts) = manager();
        let preview =
            manager.acquire(manager.window_key("window:chrome.exe:Chrome_WidgetWin_1:0x10", Some("Docs"), true));
        manager.sweep(Instant::now());
        assert_eq!(opened(&counts), 1);
        assert_eq!(preview.key(), &window("Docs", true));
    }

    #[test]
    fn another_window_title_is_another_session() {
        let (manager, _) = manager();
        let _program = manager.acquire(window("Docs", true));
        manager.sweep(Instant::now());
        assert_eq!(
            manager.window_key("window:chrome.exe:Chrome_WidgetWin_1:0x10", Some("Mail"), true),
            window("Mail", true)
        );
    }

    #[test]
    fn different_cursor_settings_are_different_sessions() {
        let (manager, counts) = manager();
        let _with = manager.acquire(display());
        let _without = manager.acquire(SessionKey::Display {
            id: "display-1".to_owned(),
            cursor: false,
        });
        manager.sweep(Instant::now());
        assert_eq!(opened(&counts), 2);
    }

    #[test]
    fn a_failed_open_is_reported_and_tried_again_later() {
        let (manager, counts) = manager();
        counts.fail.store(true, Ordering::SeqCst);
        let subscription = manager.acquire(display());
        manager.sweep(Instant::now());
        match &*subscription.source().status.borrow() {
            LiveStatus::Failed(error) => assert_eq!(error.code, "device_lost"),
            other => panic!("expected a failure, got {other:?}"),
        }
        counts.fail.store(false, Ordering::SeqCst);
        manager.sweep(Instant::now());
        assert_eq!(opened(&counts), 0, "the retry delay has not passed");
        manager.sweep(Instant::now() + Duration::from_secs(3));
        assert_eq!(opened(&counts), 1);
    }

    #[test]
    fn the_same_failure_is_news_once_until_the_source_works_again() {
        let (manager, counts) = manager();
        let is_news = |message: &str| {
            let error = LiveError {
                code: "device_lost",
                message: message.to_owned(),
            };
            manager.inner.lock().get_mut(&display()).expect("entry").is_news(&error)
        };
        let _subscription = manager.acquire(display());
        let start = Instant::now();
        manager.sweep(start);
        assert!(is_news("unplugged"));
        assert!(!is_news("unplugged"));
        manager.sweep(start + Duration::from_secs(1));
        assert!(!is_news("unplugged"), "open, but no picture yet");
        assert!(is_news("busy"), "another reason");
        counts.sinks.lock().expect("sinks")[0].publish(VideoFrame::bgra(1, 0, 1, 1, 4, vec![0; 4]));
        manager.sweep(start + Duration::from_secs(2));
        assert!(is_news("busy"), "it worked in between");
    }

    #[test]
    fn a_session_that_reports_a_failure_is_closed_and_reopened() {
        let (manager, counts) = manager();
        let _subscription = manager.acquire(display());
        manager.sweep(Instant::now());
        counts.sinks.lock().expect("sinks")[0].set_status(LiveStatus::Failed(LiveError {
            code: "device_lost",
            message: "unplugged".to_owned(),
        }));
        manager.sweep(Instant::now());
        assert_eq!(closed(&counts), 1);
        manager.sweep(Instant::now() + Duration::from_secs(3));
        assert_eq!(opened(&counts), 2);
    }

    fn fail_live(counts: &Counts, index: usize, reset: bool) {
        let sink = counts.sinks.lock().expect("sinks")[index].clone();
        if reset {
            sink.mark_device_reset();
        }
        sink.set_status(LiveStatus::Failed(LiveError {
            code: "device_lost",
            message: "gone".to_owned(),
        }));
    }

    /// Sweeps once a second from `start` for `seconds` and returns the seconds at which it tried to open.
    fn opens_over(manager: &SourceManager, counts: &Counts, start: Instant, seconds: u64) -> Vec<u64> {
        let mut at = Vec::new();
        for second in 0..=seconds {
            let before = counts.calls.load(Ordering::SeqCst);
            manager.sweep(start + Duration::from_secs(second));
            if counts.calls.load(Ordering::SeqCst) > before {
                at.push(second);
            }
        }
        at
    }

    #[test]
    fn after_a_device_reset_failed_opens_wait_one_two_five_then_ten_seconds() {
        let (manager, counts) = manager();
        let _subscription = manager.acquire(display());
        let start = Instant::now();
        manager.sweep(start);
        assert_eq!(opened(&counts), 1);
        // The GPU was reset, and the new device is not there yet: every open fails.
        counts.fail.store(true, Ordering::SeqCst);
        counts.fail_reset.store(true, Ordering::SeqCst);
        fail_live(&counts, 0, true);
        let at = opens_over(&manager, &counts, start, 30);
        assert_eq!(at, vec![0, 1, 3, 8, 18, 28], "at once, then +1, +2, +5, +10, +10 s");
    }

    #[test]
    fn a_session_back_live_after_a_reset_retries_every_two_seconds_again() {
        let (manager, counts) = manager();
        let _subscription = manager.acquire(display());
        let start = Instant::now();
        manager.sweep(start);
        fail_live(&counts, 0, true);
        manager.sweep(start);
        assert_eq!(opened(&counts), 2, "reopened at once");
        counts.sinks.lock().expect("sinks")[1].publish(VideoFrame::bgra(1, 0, 1, 1, 4, vec![0; 4]));
        manager.sweep(start + Duration::from_secs(1));
        // An ordinary failure now: the plain retry delay.
        counts.fail.store(true, Ordering::SeqCst);
        fail_live(&counts, 1, false);
        let at = opens_over(&manager, &counts, start + Duration::from_secs(1), 6);
        assert_eq!(at, vec![2, 4, 6], "every 2 s, as before the reset");
    }

    #[test]
    fn an_ordinary_failure_keeps_the_flat_retry() {
        let (manager, counts) = manager();
        counts.fail.store(true, Ordering::SeqCst);
        let _subscription = manager.acquire(display());
        let at = opens_over(&manager, &counts, Instant::now(), 9);
        assert_eq!(
            at,
            vec![0, 2, 4, 6, 8],
            "a missing display is looked for every 2 s (D4)"
        );
    }

    #[test]
    fn restart_closes_and_reopens_at_once_with_a_fresh_gpu_flag() {
        let (manager, counts) = manager();
        let subscription = manager.acquire(display());
        let start = Instant::now();
        manager.sweep(start);
        subscription.source().report_gpu_failure();
        assert!(counts.sinks.lock().expect("sinks")[0].gpu_failed());
        manager.restart(
            SessionKey::shares_with_renderer,
            &LiveError {
                code: "device_lost",
                message: "the renderer's GPU was reset".to_owned(),
            },
        );
        assert!(
            matches!(&*subscription.source().status.borrow(), LiveStatus::Failed(error) if error.code == "device_lost")
        );
        manager.sweep(start);
        assert_eq!(closed(&counts), 1);
        assert_eq!(opened(&counts), 2, "opened again in the same pass");
        assert!(
            !counts.sinks.lock().expect("sinks")[1].gpu_failed(),
            "the new renderer gets to try the GPU path"
        );
    }

    #[test]
    fn a_portal_screen_or_window_does_not_share_with_the_renderer() {
        let display = |id: &str| SessionKey::Display {
            id: id.to_owned(),
            cursor: true,
        };
        let window = |id: &str| SessionKey::Window {
            id: id.to_owned(),
            title: None,
            cursor: true,
        };
        assert!(!display("portal:0123").shares_with_renderer());
        assert!(!window("portal:0123").shares_with_renderer());
        assert!(display(r"\\?\DISPLAY#1").shares_with_renderer());
        assert!(window("window:a.exe:b:0x1").shares_with_renderer());
    }

    #[test]
    fn restart_leaves_cameras_alone() {
        let (manager, counts) = manager();
        let _camera = manager.acquire(camera(1280));
        let _display = manager.acquire(display());
        let start = Instant::now();
        manager.sweep(start);
        assert_eq!(opened(&counts), 2);
        manager.restart(
            SessionKey::shares_with_renderer,
            &LiveError {
                code: "device_lost",
                message: "reset".to_owned(),
            },
        );
        manager.sweep(start);
        assert_eq!(closed(&counts), 1, "only the display closed");
        assert_eq!(opened(&counts), 3);
    }

    #[test]
    fn an_open_finishing_after_a_restart_is_opened_again() {
        let counts = Arc::new(Counts::default());
        let manager = Arc::new(SourceManager::manual(
            Box::new(Mock(Arc::clone(&counts))),
            Duration::from_secs(10),
            Duration::from_secs(2),
        ));
        let weak = Arc::downgrade(&manager);
        let mut first = true;
        *counts.on_open.lock().expect("hook") = Some(Box::new(move || {
            // The renderer is rebuilt while the first open runs, maybe on the old share.
            if std::mem::take(&mut first)
                && let Some(manager) = weak.upgrade()
            {
                manager.restart(
                    SessionKey::shares_with_renderer,
                    &LiveError {
                        code: "device_lost",
                        message: "reset".to_owned(),
                    },
                );
            }
        }));
        let _subscription = manager.acquire(display());
        let start = Instant::now();
        manager.sweep(start);
        assert_eq!(opened(&counts), 1);
        assert_eq!(closed(&counts), 1, "the stale session was dropped");
        manager.sweep(start);
        assert_eq!(opened(&counts), 2, "and opened again on the new share");
        assert_eq!(closed(&counts), 1);
    }

    #[test]
    fn displays_and_windows_share_with_the_renderer_and_cameras_do_not() {
        assert!(display().shares_with_renderer());
        assert!(window("Docs", true).shares_with_renderer());
        assert!(!camera(1280).shares_with_renderer());
    }

    #[test]
    fn a_browser_shares_with_the_renderer_on_windows() {
        let address = crate::check_address("https://example.com/overlay", 9473).expect("address");
        let key = SessionKey::Browser(BrowserKey {
            url: address,
            width: 1920,
            height: 1080,
            refresh_on_activate: false,
            interval_ms: None,
            bypass_cache: false,
        });
        // Windows captures a page on the renderer's device. On Linux it comes through memory.
        assert_eq!(key.shares_with_renderer(), !cfg!(target_os = "linux"));
    }

    #[test]
    fn a_failed_browser_page_leaves_the_air() {
        let address = crate::check_address("https://example.com/overlay", 9473).expect("address");
        let key = SessionKey::Browser(BrowserKey {
            url: address,
            width: 64,
            height: 64,
            refresh_on_activate: false,
            interval_ms: None,
            bypass_cache: false,
        });
        let (manager, counts) = manager();
        let subscription = manager.acquire(key);
        manager.sweep(Instant::now());
        let sink = counts.sinks.lock().expect("sinks")[0].clone();
        sink.publish(VideoFrame::bgra(1, 0, 1, 1, 4, vec![255; 4]));
        // A page that fails says so and leaves its last picture where it was.
        sink.set_status(LiveStatus::Failed(LiveError {
            code: "browser_crashed",
            message: "gone".to_owned(),
        }));
        manager.sweep(Instant::now());
        assert_eq!(closed(&counts), 1, "the failed session was closed");
        assert!(
            subscription.source().frames.borrow().is_none(),
            "the dead page is still on the air"
        );
    }

    fn page(name: &str, width: u32, height: u32, refresh: bool) -> SessionKey {
        let address = crate::check_address(&format!("https://{name}.example/overlay"), 9473).expect("address");
        SessionKey::Browser(BrowserKey {
            url: address,
            width,
            height,
            refresh_on_activate: refresh,
            interval_ms: None,
            bypass_cache: false,
        })
    }

    fn fresh() -> (SourceManager, Arc<Counts>) {
        manager()
    }

    fn failed_code(subscription: &Subscription) -> Option<&'static str> {
        match subscription.source().status.borrow().clone() {
            LiveStatus::Failed(error) => Some(error.code),
            _ => None,
        }
    }

    #[test]
    fn the_ninth_shown_page_is_refused() {
        let (manager, counts) = manager();
        let mut shown: Vec<Subscription> = (0..8)
            .map(|index| manager.acquire(page(&format!("p{index}"), 64, 64, false)))
            .collect();
        manager.sweep(Instant::now());
        assert_eq!(opened(&counts), 8);
        let ninth = manager.acquire(page("p8", 64, 64, false));
        manager.sweep(Instant::now());
        assert_eq!(opened(&counts), 8, "the ninth page opened");
        assert_eq!(failed_code(&ninth), Some("unsupported"));
        let LiveStatus::Failed(error) = ninth.source().status.borrow().clone() else {
            unreachable!()
        };
        assert!(!error.message.contains("p8.example"), "{}", error.message);
        // A page that leaves makes room: the ninth opens at its next try.
        drop(shown.pop());
        manager.sweep(Instant::now() + Duration::from_secs(3));
        assert_eq!(opened(&counts), 9);
        assert_eq!(failed_code(&ninth), None);
        // Pages together may hold at most four 4K pages; a small one more is too much.
        let (manager, counts) = fresh();
        let big: Vec<Subscription> = (0..4)
            .map(|index| manager.acquire(page(&format!("big{index}"), 3840, 2160, false)))
            .collect();
        manager.sweep(Instant::now());
        assert_eq!(opened(&counts), 4, "four 4K pages fit");
        let small = manager.acquire(page("small", 64, 64, false));
        manager.sweep(Instant::now());
        assert_eq!(opened(&counts), 4);
        assert_eq!(failed_code(&small), Some("unsupported"));
        drop(big);
    }

    #[test]
    fn idle_pages_do_not_count() {
        let (manager, counts) = fresh();
        // Four 4K pages that nobody shows any more still wait out their linger time.
        let idle: Vec<Subscription> = (0..4)
            .map(|index| manager.acquire(page(&format!("idle{index}"), 3840, 2160, false)))
            .collect();
        manager.sweep(Instant::now());
        drop(idle);
        let shown: Vec<Subscription> = (0..4)
            .map(|index| manager.acquire(page(&format!("shown{index}"), 3840, 2160, false)))
            .collect();
        manager.sweep(Instant::now());
        assert_eq!(opened(&counts), 8, "idle pages took the room of shown ones");
        assert!(shown.iter().all(|page| failed_code(page).is_none()));
        // Only the eight newest idle pages stay: a ninth idle page closes the oldest at once.
        let (manager, counts) = fresh();
        let eight: Vec<Subscription> = (0..8)
            .map(|index| manager.acquire(page(&format!("old{index}"), 64, 64, false)))
            .collect();
        manager.sweep(Instant::now());
        drop(eight);
        let ninth = manager.acquire(page("old8", 64, 64, false));
        manager.sweep(Instant::now());
        assert_eq!((opened(&counts), closed(&counts)), (9, 0));
        drop(ninth);
        manager.sweep(Instant::now());
        assert_eq!(closed(&counts), 1, "nine idle pages stay open");
    }

    #[test]
    fn idle_pages_with_the_same_address_and_other_settings_expire_at_once() {
        let (manager, counts) = manager();
        let first = manager.acquire(page("same", 64, 64, false));
        manager.sweep(Instant::now());
        drop(first);
        let _second = manager.acquire(page("same", 64, 64, true));
        manager.sweep(Instant::now());
        manager.sweep(Instant::now());
        assert_eq!(closed(&counts), 1, "the old page waited out the linger time");
        assert_eq!(opened(&counts), 2);
    }

    /// The scene preview's copy of a film is another session, and it changes nothing about the
    /// film: not its hold, its picture, its end or its sessions.
    #[test]
    fn the_preview_copy_of_a_film_is_its_own_session() {
        let (manager, log) = films();
        let copy = film_key(false).for_preview();
        assert!(copy.preview && !copy.sound);
        assert_eq!(film_key(true).for_preview(), copy);
        assert!(copy.film().preview, "another film for the manager");
        assert_eq!(copy.program(), film_key(false));

        let program = manager.acquire(SessionKey::Video(film_key(false)));
        manager.sweep(Instant::now());
        calls(&log);
        let preview = manager.acquire(SessionKey::Video(copy.clone()));
        manager.sweep(Instant::now());
        assert_eq!(manager.sessions().len(), 2);
        assert_eq!(calls(&log), ["Play", "consumers 1"]);
        manager.film(&film_key(false), FilmAction::Pause);
        assert_eq!(calls(&log), ["Pause"], "the copy is not told");
        assert_eq!(manager.film_states().len(), 1);
        // An end of the copy is nobody's news.
        log.sinks.lock().expect("sinks")[1].film().set_ended(true);
        assert_eq!(
            manager.film_states(),
            [(film_key(false), FilmState::Held(FilmHold::Paused))]
        );

        // A new session of the film does not start with the picture of the copy.
        log.sinks.lock().expect("sinks")[1].publish(picture(7));
        drop(program);
        manager.sweep(Instant::now() + Duration::from_secs(60));
        assert_eq!(manager.sessions().len(), 1, "the copy does not stand in for the film");
        let again = manager.acquire(SessionKey::Video(film_key(true)));
        assert_eq!(shown(&again), None);

        // A copy that opens takes the hold of the film.
        drop(preview);
        manager.sweep(Instant::now() + Duration::from_secs(120));
        calls(&log);
        let _preview = manager.acquire(SessionKey::Video(copy));
        manager.sweep(Instant::now() + Duration::from_secs(121));
        assert_eq!(calls(&log), ["Pause", "consumers 1"]);
    }

    /// The pictures kept for films of Program are not pushed out by copies of the preview.
    #[test]
    fn a_closed_preview_copy_keeps_no_picture() {
        let (manager, log) = films();
        show_and_close(&manager, &log, film_key(false), 7);
        for number in 0..=u8::try_from(KEPT_FILMS).expect("small") {
            let copy = VideoKey {
                sha256: format!("{number:064}"),
                ..film_key(false)
            };
            show_and_close(&manager, &log, copy.for_preview(), number);
        }
        let again = manager.acquire(SessionKey::Video(film_key(false)));
        assert_eq!(shown(&again), Some(7));
    }

    /// Sessions that write every call they get into one log.
    #[derive(Default)]
    struct FilmLog {
        calls: Mutex<Vec<String>>,
        sinks: Mutex<Vec<LiveSink>>,
    }

    struct FilmFactory(Arc<FilmLog>);

    struct FilmSession(Arc<FilmLog>);

    impl Session for FilmSession {
        fn consumers_changed(&self, count: usize) {
            self.0.calls.lock().expect("log").push(format!("consumers {count}"));
        }

        fn film(&self, action: FilmAction) {
            self.0.calls.lock().expect("log").push(format!("{action:?}"));
        }
    }

    impl SessionFactory for FilmFactory {
        fn open(&self, _: &SessionKey, sink: LiveSink) -> Result<Box<dyn Session>, LiveError> {
            self.0.sinks.lock().expect("sinks").push(sink);
            Ok(Box::new(FilmSession(Arc::clone(&self.0))))
        }
    }

    fn film_key(sound: bool) -> VideoKey {
        VideoKey {
            sha256: "ab".repeat(32),
            start_ms: 0,
            end_ms: None,
            looping: false,
            rate_milli: 1000,
            fps: bridge_project::Rate::from_fps(30.0),
            restart_on_activate: false,
            autoplay: true,
            sound,
            preview: false,
        }
    }

    fn films() -> (SourceManager, Arc<FilmLog>) {
        let log = Arc::new(FilmLog::default());
        let manager = SourceManager::manual(
            Box::new(FilmFactory(Arc::clone(&log))),
            Duration::from_secs(10),
            Duration::from_secs(2),
        );
        (manager, log)
    }

    fn calls(log: &FilmLog) -> Vec<String> {
        std::mem::take(&mut *log.calls.lock().expect("log"))
    }

    #[test]
    fn a_hold_is_applied_right_after_open_and_before_the_consumers() {
        let (manager, log) = films();
        manager.film(&film_key(false), FilmAction::Pause);
        let _subscription = manager.acquire(SessionKey::Video(film_key(true)));
        manager.sweep(Instant::now());
        assert_eq!(calls(&log), ["Pause", "consumers 1"]);
        assert_eq!(
            manager.film_states(),
            [(film_key(false), FilmState::Held(FilmHold::Paused))]
        );
    }

    #[test]
    fn a_hold_survives_the_linger_and_a_change_of_sound() {
        let (manager, log) = films();
        let first = manager.acquire(SessionKey::Video(film_key(false)));
        manager.sweep(Instant::now());
        manager.film(&film_key(false), FilmAction::Pause);
        assert_eq!(calls(&log), ["Play", "consumers 1", "Pause"]);
        drop(first);
        manager.sweep(Instant::now() + Duration::from_secs(60));
        assert!(manager.sessions().is_empty(), "the session closed");
        // The film comes back with sound: another key, the same film.
        let _second = manager.acquire(SessionKey::Video(film_key(true)));
        manager.sweep(Instant::now() + Duration::from_secs(61));
        assert_eq!(calls(&log), ["consumers 0", "Pause", "consumers 1"]);
        assert_eq!(
            manager.film_states(),
            [(film_key(false), FilmState::Held(FilmHold::Paused))]
        );
    }

    #[test]
    fn a_film_that_ended_plays_again_with_play_and_restart_and_the_hold_ends_with_them() {
        let (manager, log) = films();
        let _subscription = manager.acquire(SessionKey::Video(film_key(false)));
        manager.sweep(Instant::now());
        calls(&log);
        let sink = log.sinks.lock().expect("sinks")[0].clone();
        sink.film().set_ended(true);
        assert_eq!(manager.film_states(), [(film_key(false), FilmState::Ended)]);
        manager.film(&film_key(false), FilmAction::Pause);
        assert_eq!(calls(&log), ["Play"], "nothing to freeze, the film is still ended");
        assert_eq!(sink.film().hold(), None);
        manager.film(&film_key(false), FilmAction::Play);
        assert_eq!(calls(&log), ["Restart"], "play on an ended film starts it again");
        assert!(!sink.film().ended());
        assert!(manager.film_states().is_empty());
        // Restart always starts again.
        manager.film(&film_key(false), FilmAction::Restart);
        assert_eq!(calls(&log), ["Restart"]);
    }

    #[test]
    fn stop_holds_the_first_frame_and_restart_from_stop_only_resumes() {
        let (manager, log) = films();
        let _subscription = manager.acquire(SessionKey::Video(film_key(false)));
        manager.sweep(Instant::now());
        calls(&log);
        manager.film(&film_key(false), FilmAction::Stop);
        manager.film(&film_key(false), FilmAction::Stop);
        // The second stop changes nothing, but tells the session to read the hold again.
        assert_eq!(calls(&log), ["Stop", "Pause"]);
        manager.film(&film_key(false), FilmAction::Pause);
        assert_eq!(
            manager.film_states(),
            [(film_key(false), FilmState::Held(FilmHold::Stopped))],
            "a stopped film stays stopped"
        );
        calls(&log);
        manager.film(&film_key(false), FilmAction::Restart);
        assert_eq!(
            calls(&log),
            ["Play"],
            "from stop it goes on at once, with the same decoder"
        );
        assert!(manager.film_states().is_empty());
    }

    #[test]
    fn a_stop_or_restart_of_a_closed_film_makes_the_next_session_start_at_the_first_frame() {
        let (manager, log) = films();
        manager.film(&film_key(false), FilmAction::Restart);
        let _subscription = manager.acquire(SessionKey::Video(film_key(false)));
        assert!(log.sinks.lock().expect("sinks").is_empty());
        manager.sweep(Instant::now());
        // The session does not take the flag in this test, so the manager restarts it itself.
        assert_eq!(calls(&log), ["Play", "Restart", "consumers 1"]);
        // Once taken, a later session continues where the film was.
        let (manager, log) = films();
        manager.film(&film_key(false), FilmAction::Restart);
        let first = manager.acquire(SessionKey::Video(film_key(false)));
        manager.sweep(Instant::now());
        calls(&log);
        drop(first);
        manager.sweep(Instant::now() + Duration::from_secs(60));
        let _again = manager.acquire(SessionKey::Video(film_key(false)));
        manager.sweep(Instant::now() + Duration::from_secs(61));
        assert_eq!(calls(&log), ["consumers 0", "Play", "consumers 1"]);
    }

    #[test]
    fn the_listener_hears_a_change_once_and_the_new_document_drops_the_holds() {
        let (manager, log) = films();
        let heard = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&heard);
        manager.on_films_changed(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        let _subscription = manager.acquire(SessionKey::Video(film_key(false)));
        manager.sweep(Instant::now());
        assert_eq!(heard.load(Ordering::SeqCst), 0, "nothing changed yet");
        manager.film(&film_key(false), FilmAction::Pause);
        manager.sweep(Instant::now());
        manager.sweep(Instant::now());
        assert_eq!(heard.load(Ordering::SeqCst), 1);
        // The film ends by itself: the session says so in its cell.
        manager.film(&film_key(false), FilmAction::Play);
        manager.sweep(Instant::now());
        assert_eq!(heard.load(Ordering::SeqCst), 2, "it plays again");
        log.sinks.lock().expect("sinks")[0].film().set_ended(true);
        manager.sweep(Instant::now());
        assert_eq!(heard.load(Ordering::SeqCst), 3, "played again, then ended");
        log.sinks.lock().expect("sinks")[0].film().set_ended(false);
        manager.film(&film_key(false), FilmAction::Pause);
        manager.retain_films(|_| false);
        manager.sweep(Instant::now());
        assert!(
            manager.film_states().is_empty(),
            "the document no longer names the film"
        );
        assert_eq!(log.sinks.lock().expect("sinks")[0].film().hold(), None);
    }
    /// A 1x1 picture with this number, which is also its `seq`.
    fn picture(number: u8) -> VideoFrame {
        VideoFrame::bgra(u64::from(number), 0, 1, 1, 4, vec![number, 0, 0, 255])
    }

    /// The number of the picture a source shows, if any.
    fn shown(subscription: &Subscription) -> Option<u8> {
        let frame = subscription.source().frames.borrow().clone()?;
        let FramePixels::Cpu { data, .. } = &frame.pixels else {
            panic!("a frame in memory");
        };
        Some(data[0])
    }

    /// Opens a film, lets it show `seq`, and lets go of it after the linger time, so that its
    /// session closes.
    fn show_and_close(manager: &SourceManager, log: &FilmLog, key: VideoKey, number: u8) {
        let subscription = manager.acquire(SessionKey::Video(key));
        manager.sweep(Instant::now());
        log.sinks
            .lock()
            .expect("sinks")
            .last()
            .expect("a sink")
            .publish(picture(number));
        drop(subscription);
        manager.sweep(Instant::now() + Duration::from_secs(60));
    }

    #[test]
    fn a_film_that_comes_back_after_the_linger_starts_with_its_last_frame() {
        let (manager, log) = films();
        show_and_close(&manager, &log, film_key(false), 7);
        assert!(manager.sessions().is_empty(), "the session closed");

        // The other sound of the same film: a new session, which shows the old picture until its own.
        let again = manager.acquire(SessionKey::Video(film_key(true)));
        assert_eq!(shown(&again), Some(7));
        // Older than anything the new session publishes.
        assert_eq!(again.source().frames.borrow().as_ref().map(|frame| frame.seq), Some(0));
        assert_eq!(*again.source().status.borrow(), LiveStatus::Starting);
    }

    #[test]
    fn a_new_session_starts_with_the_newest_frame_of_the_film_that_is_open() {
        let (manager, log) = films();
        let first = manager.acquire(SessionKey::Video(film_key(false)));
        manager.sweep(Instant::now());
        log.sinks.lock().expect("sinks")[0].publish(picture(4));
        log.sinks.lock().expect("sinks")[0].publish(picture(9));
        let second = manager.acquire(SessionKey::Video(film_key(true)));
        assert_eq!(shown(&second), Some(9));
        assert_eq!(shown(&first), Some(9));
        // Another film gets nothing.
        let other = manager.acquire(SessionKey::Video(VideoKey {
            sha256: "cd".repeat(32),
            ..film_key(false)
        }));
        assert_eq!(shown(&other), None);
    }

    #[test]
    fn a_session_replaced_by_the_other_sound_closes_at_once() {
        let (manager, log) = films();
        let silent = manager.acquire(SessionKey::Video(film_key(false)));
        manager.sweep(Instant::now());
        let loud = manager.acquire(SessionKey::Video(film_key(true)));
        manager.sweep(Instant::now());
        assert_eq!(manager.sessions().len(), 2, "both are in use");
        calls(&log);

        drop(silent);
        manager.sweep(Instant::now());
        let sessions = manager.sessions();
        assert_eq!(sessions.len(), 1, "the idle one closed without the linger");
        assert_eq!(sessions[0].0, SessionKey::Video(film_key(true)));

        // With nobody using either, the linger applies as ever.
        drop(loud);
        manager.sweep(Instant::now());
        assert_eq!(manager.sessions().len(), 1);
        let silent_again = manager.acquire(SessionKey::Video(film_key(false)));
        let loud_again = manager.acquire(SessionKey::Video(film_key(true)));
        manager.sweep(Instant::now());
        drop(silent_again);
        drop(loud_again);
        manager.sweep(Instant::now());
        assert_eq!(manager.sessions().len(), 2, "both idle: both linger");
    }

    #[test]
    fn a_failed_film_hands_over_no_frame() {
        let (manager, log) = films();
        let subscription = manager.acquire(SessionKey::Video(film_key(false)));
        manager.sweep(Instant::now());
        let sink = log.sinks.lock().expect("sinks")[0].clone();
        sink.publish(picture(3));
        // What the decoder does when ffmpeg fails.
        sink.clear_frame();
        sink.set_status(LiveStatus::Failed(LiveError {
            code: "decode_failed",
            message: "no".to_owned(),
        }));
        let sibling = manager.acquire(SessionKey::Video(film_key(true)));
        assert_eq!(shown(&sibling), None, "not from a failed film that is open");
        drop(sibling);
        drop(subscription);
        manager.sweep(Instant::now() + Duration::from_secs(60));
        assert!(manager.sessions().is_empty());
        let later = manager.acquire(SessionKey::Video(film_key(true)));
        assert_eq!(shown(&later), None, "nor from one that closed");
    }

    #[test]
    fn a_stop_off_air_forgets_the_old_frame() {
        // The session still lingers.
        let (manager, log) = films();
        let subscription = manager.acquire(SessionKey::Video(film_key(false)));
        manager.sweep(Instant::now());
        log.sinks.lock().expect("sinks")[0].publish(picture(5));
        drop(subscription);
        manager.film(&film_key(false), FilmAction::Stop);
        let lingering = manager.acquire(SessionKey::Video(film_key(true)));
        assert_eq!(shown(&lingering), None, "a lingering session forgot its picture");

        // The session closed.
        let (manager, log) = films();
        show_and_close(&manager, &log, film_key(false), 5);
        manager.film(&film_key(false), FilmAction::Stop);
        let closed = manager.acquire(SessionKey::Video(film_key(true)));
        assert_eq!(shown(&closed), None, "a closed session kept nothing");

        // A restart is the same.
        let (manager, log) = films();
        show_and_close(&manager, &log, film_key(false), 5);
        manager.film(&film_key(false), FilmAction::Restart);
        let restarted = manager.acquire(SessionKey::Video(film_key(true)));
        assert_eq!(shown(&restarted), None);

        // A pause keeps the picture, because the film stands where it is.
        let (manager, log) = films();
        show_and_close(&manager, &log, film_key(false), 5);
        manager.film(&film_key(false), FilmAction::Pause);
        let paused = manager.acquire(SessionKey::Video(film_key(true)));
        assert_eq!(shown(&paused), Some(5));
    }

    #[test]
    fn only_four_films_keep_a_frame() {
        let (manager, log) = films();
        let film = |number: usize| VideoKey {
            sha256: format!("{number:02}").repeat(32),
            ..film_key(false)
        };
        for number in 0..5 {
            show_and_close(&manager, &log, film(number), 10 + u8::try_from(number).expect("small"));
        }
        let shows = |number: usize| {
            shown(&manager.acquire(SessionKey::Video(VideoKey {
                sound: true,
                ..film(number)
            })))
        };
        assert_eq!(shows(0), None, "the oldest was forgotten");
        for number in 1..5 {
            assert_eq!(shows(number), Some(10 + u8::try_from(number).expect("small")));
        }
    }
}
