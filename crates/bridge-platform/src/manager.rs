//! Capture sessions shared between consumers (D6).
//!
//! A camera cannot be opened twice, and two elements showing the same display should not capture
//! it twice. [`SourceManager`] keeps one session per [`SessionKey`] and hands every consumer a
//! [`Subscription`]. A session stays open for [`LINGER`] after its last subscription is gone, so
//! switching Program to a scene without the source and back does not reopen the device.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::camera::CameraRequest;
use crate::live::{LiveError, LiveSink, LiveSource, LiveStatus};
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
}

impl SessionKey {
    /// Whether the session draws through the renderer's GPU share, and so must reopen when the
    /// renderer is rebuilt on a new device. Displays and windows do; cameras and video files go
    /// through memory.
    pub fn shares_with_renderer(&self) -> bool {
        matches!(self, Self::Display { .. } | Self::Window { .. })
    }
}

/// An open capture. Dropping it closes the device.
pub trait Session: Send {
    /// The number of consumers changed, or the session was just opened. A video file pauses
    /// while nobody shows it; devices keep capturing.
    ///
    /// Called with the manager locked: it must not block and must not call the manager.
    fn consumers_changed(&self, _count: usize) {}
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
}

impl Entry {
    /// Tells the open session how many consumers it has.
    fn consumers_changed(&self) {
        if let Some(session) = &self.session {
            session.consumers_changed(self.refs);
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

struct Inner {
    entries: Mutex<HashMap<SessionKey, Entry>>,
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
            let entry = entries.entry(key.clone()).or_insert_with(|| {
                let (sink, source) = LiveSink::new();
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
                }
            });
            entry.refs += 1;
            entry.idle_since = None;
            entry.consumers_changed();
            entry.source.clone()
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

fn sweep(inner: &Inner, now: Instant) {
    let mut closing: Vec<Box<dyn Session>> = Vec::new();
    let mut opening: Vec<(SessionKey, LiveSink, u64)> = Vec::new();
    {
        let mut entries = inner.lock();
        entries.retain(|_, entry| {
            let idle_too_long = entry.refs == 0
                && !entry.opening
                && entry
                    .idle_since
                    .is_some_and(|since| now.saturating_duration_since(since) >= inner.linger);
            if idle_too_long {
                closing.extend(entry.session.take());
            }
            !idle_too_long
        });
        for (key, entry) in entries.iter_mut() {
            if entry.refs == 0 || entry.opening {
                continue;
            }
            let status = entry.sink.status();
            if entry.recovering && entry.session.is_some() && status == LiveStatus::Live {
                // Back after a lost device: later failures wait the plain retry again.
                entry.recovering = false;
                entry.failures = 0;
            }
            // A session that reported a failure is closed and opened again after the delay.
            if entry.session.is_some() && matches!(status, LiveStatus::Failed(_)) {
                closing.extend(entry.session.take());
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
            if entry.session.is_none() && entry.next_open.is_some_and(|at| at <= now) {
                entry.opening = true;
                entry.next_open = None;
                opening.push((key.clone(), entry.sink.clone(), entry.generation));
            }
        }
    }
    drop(closing);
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
                        entry.session = Some(session);
                        // The consumers may have left while it was opening.
                        entry.consumers_changed();
                    }
                    Err(error) => {
                        tracing::warn!(?key, code = error.code, "{}", error.message);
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
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;
    use crate::frame::VideoFrame;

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
}
