//! Audio capture sessions shared between consumers (D5).
//!
//! Two sources with the same device read one session. [`AudioManager`] keeps one session per
//! [`AudioKey`] and hands every consumer an [`AudioSubscription`]. The rules are those of the
//! video [`SourceManager`](crate::SourceManager): a session stays open for [`LINGER`] after its
//! last subscription is gone, and a failed one is opened again every [`RETRY`]. Audio has no GPU,
//! so `RECOVERY_DELAYS` does not apply.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::audio_live::{AudioKey, AudioLive, AudioSink};
use crate::live::{LiveError, LiveStatus};
use crate::manager::{LINGER, RETRY};

/// An open capture. Dropping it closes the device.
pub trait AudioSession: Send {
    /// The number of consumers changed, or the session was just opened. The session of a video
    /// decoder holds the picture of its film while someone reads the sound.
    ///
    /// Called with the manager locked: it must not block and must not call this manager.
    fn consumers_changed(&self, _count: usize) {}
}

/// Opens sessions. Runs on the manager thread, never on the caller of `acquire`.
pub trait AudioSessionFactory: Send + Sync {
    /// Opens `key` and publishes into `sink`. An error becomes the source's `Failed` status and
    /// the manager tries again after [`RETRY`].
    fn open(&self, key: &AudioKey, sink: AudioSink) -> Result<Box<dyn AudioSession>, LiveError>;
}

struct Entry {
    refs: usize,
    idle_since: Option<Instant>,
    sink: AudioSink,
    live: AudioLive,
    session: Option<Box<dyn AudioSession>>,
    /// When to open, `None` while open or while a try is running.
    next_open: Option<Instant>,
    opening: bool,
    /// The session is open but its reader went to a consumer that is gone, so a consumer that
    /// comes back would get none. The next sweep closes it and opens it again.
    reopen: bool,
}

struct Inner {
    entries: Mutex<HashMap<AudioKey, Entry>>,
    factory: Box<dyn AudioSessionFactory>,
    linger: Duration,
    retry: Duration,
    /// Where `acquire` and a dropped subscription take "now" from: the system clock, or the clock
    /// a test passes to [`AudioManager::with_clock`].
    clock: Box<dyn Fn() -> Instant + Send + Sync>,
    wake: Condvar,
    stop: AtomicBool,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, HashMap<AudioKey, Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl std::fmt::Debug for Inner {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Inner").finish_non_exhaustive()
    }
}

/// One shared audio session per key.
pub struct AudioManager {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for AudioManager {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("AudioManager").finish_non_exhaustive()
    }
}

impl AudioManager {
    /// A manager with its own thread, `audio-sessions`, that opens, retries, and closes sessions.
    pub fn spawn(factory: Box<dyn AudioSessionFactory>) -> std::io::Result<Self> {
        let manager = Self::manual(factory, LINGER, RETRY);
        let inner = Arc::clone(&manager.inner);
        thread::Builder::new()
            .name("audio-sessions".to_owned())
            .spawn(move || {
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

    /// A manager without a thread. Tests call [`AudioManager::sweep`] with the time they choose.
    pub fn manual(factory: Box<dyn AudioSessionFactory>, linger: Duration, retry: Duration) -> Self {
        Self::with_clock(factory, linger, retry, Box::new(Instant::now))
    }

    /// Like [`AudioManager::manual`], but `clock` is the time `acquire` and dropped subscriptions
    /// stamp. A test that sweeps on a virtual clock passes the same clock here.
    pub fn with_clock(
        factory: Box<dyn AudioSessionFactory>,
        linger: Duration,
        retry: Duration,
        clock: Box<dyn Fn() -> Instant + Send + Sync>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                entries: Mutex::new(HashMap::new()),
                factory,
                linger,
                retry,
                clock,
                wake: Condvar::new(),
                stop: AtomicBool::new(false),
            }),
        }
    }

    /// Takes part in the session for `key`, opening it when nobody has. Never blocks on the
    /// device: until the session is open there is no reader and the status is `Starting`.
    pub fn acquire(&self, key: AudioKey) -> AudioSubscription {
        let live = {
            let mut entries = self.inner.lock();
            let entry = entries.entry(key.clone()).or_insert_with(|| {
                let (sink, live) = AudioSink::new();
                Entry {
                    refs: 0,
                    idle_since: None,
                    sink,
                    live,
                    session: None,
                    next_open: Some((self.inner.clock)()),
                    opening: false,
                    reopen: false,
                }
            });
            // `take_reader` hands a ring out once. A key that comes back during the linger time
            // would find the session open and nothing to read, so the session starts again.
            if entry.refs == 0
                && entry.session.is_some()
                && entry.live.format.borrow().is_some()
                && !entry.live.has_reader()
            {
                entry.reopen = true;
            }
            entry.refs += 1;
            entry.idle_since = None;
            if let Some(session) = &entry.session {
                session.consumers_changed(entry.refs);
            }
            entry.live.clone()
        };
        self.inner.wake.notify_all();
        AudioSubscription {
            inner: Arc::clone(&self.inner),
            key,
            live,
        }
    }

    /// One pass of the manager thread at time `now`: closes sessions unused for the linger
    /// time, opens the ones that are due, and reopens the ones that failed.
    pub fn sweep(&self, now: Instant) {
        sweep(&self.inner, now);
    }

    /// Keys and live sources of every open or opening session.
    pub fn sessions(&self) -> Vec<(AudioKey, AudioLive)> {
        self.inner
            .lock()
            .iter()
            .map(|(key, entry)| (key.clone(), entry.live.clone()))
            .collect()
    }
}

impl Drop for AudioManager {
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::Relaxed);
        self.inner.wake.notify_all();
        // Sessions close when `Inner` drops, after the thread and the subscriptions let go.
        self.inner.lock().clear();
    }
}

fn sweep(inner: &Inner, now: Instant) {
    let mut closing: Vec<Box<dyn AudioSession>> = Vec::new();
    let mut opening: Vec<(AudioKey, AudioSink)> = Vec::new();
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
            if entry.reopen {
                entry.reopen = false;
                if entry.session.is_some() {
                    closing.extend(entry.session.take());
                    entry.next_open = Some(now);
                }
            }
            // A session that reported a failure is closed and opened again after the delay.
            if entry.session.is_some() && matches!(entry.sink.status(), LiveStatus::Failed(_)) {
                closing.extend(entry.session.take());
                entry.next_open = Some(now + inner.retry);
            }
            if entry.session.is_none() && entry.next_open.is_some_and(|at| at <= now) {
                entry.opening = true;
                entry.next_open = None;
                opening.push((key.clone(), entry.sink.clone()));
            }
        }
    }
    drop(closing);
    for (key, sink) in opening {
        let result = inner.factory.open(&key, sink.clone());
        let mut entries = inner.lock();
        let Some(entry) = entries.get_mut(&key) else {
            continue;
        };
        entry.opening = false;
        match result {
            Ok(session) => {
                session.consumers_changed(entry.refs);
                entry.session = Some(session);
            }
            Err(error) => {
                // A device that stays away fails every `retry`: one warning says it.
                let repeated = matches!(sink.status(), LiveStatus::Failed(last) if last.code == error.code);
                if repeated {
                    tracing::debug!(?key, code = error.code, "still cannot open: {}", error.message);
                } else {
                    tracing::warn!(?key, code = error.code, "{}", error.message);
                }
                sink.set_status(LiveStatus::Failed(error));
                entry.next_open = Some(now + inner.retry);
            }
        }
    }
}

/// A consumer's hold on a session. Dropping it starts the linger countdown when it was the last.
#[derive(Debug)]
pub struct AudioSubscription {
    inner: Arc<Inner>,
    key: AudioKey,
    live: AudioLive,
}

impl AudioSubscription {
    /// Where the samples come from.
    pub fn live(&self) -> &AudioLive {
        &self.live
    }

    /// What the subscription captures.
    pub fn key(&self) -> &AudioKey {
        &self.key
    }
}

impl Drop for AudioSubscription {
    fn drop(&mut self) {
        let mut entries = self.inner.lock();
        if let Some(entry) = entries.get_mut(&self.key) {
            entry.refs = entry.refs.saturating_sub(1);
            if entry.refs == 0 {
                entry.idle_since = Some((self.inner.clock)());
            }
            if let Some(session) = &entry.session {
                session.consumers_changed(entry.refs);
            }
        }
    }
}

/// A system that cannot capture audio: every open fails as unsupported.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoAudioSessions;

impl AudioSessionFactory for NoAudioSessions {
    fn open(&self, _: &AudioKey, _: AudioSink) -> Result<Box<dyn AudioSession>, LiveError> {
        Err(LiveError {
            code: bridge_contract::source_error_code::UNSUPPORTED,
            message: "this Bridge cannot capture audio yet".to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;
    use crate::audio_live::AudioFormat;

    #[derive(Default)]
    struct Counts {
        opened: AtomicUsize,
        closed: AtomicUsize,
        /// Every call of `open`, failed or not.
        calls: AtomicUsize,
        fail: AtomicBool,
        /// Format of each successful open, in order. The last one repeats.
        formats: Mutex<Vec<AudioFormat>>,
        sinks: Mutex<Vec<AudioSink>>,
    }

    struct Mock(Arc<Counts>);

    struct MockSession(
        Arc<Counts>,
        #[expect(dead_code, reason = "keeps the ring open")] crate::audio_live::AudioWriter,
    );

    impl AudioSession for MockSession {}

    impl Drop for MockSession {
        fn drop(&mut self) {
            self.0.closed.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl AudioSessionFactory for Mock {
        fn open(&self, _: &AudioKey, sink: AudioSink) -> Result<Box<dyn AudioSession>, LiveError> {
            self.0.calls.fetch_add(1, Ordering::SeqCst);
            if self.0.fail.load(Ordering::SeqCst) {
                return Err(LiveError {
                    code: "device_lost",
                    message: "gone".to_owned(),
                });
            }
            let index = self.0.opened.fetch_add(1, Ordering::SeqCst);
            let format = {
                let formats = self.0.formats.lock().expect("formats");
                formats
                    .get(index)
                    .or(formats.last())
                    .copied()
                    .unwrap_or(AudioFormat::new(48_000, 2).expect("format"))
            };
            let writer = sink.start(format);
            self.0.sinks.lock().expect("sinks").push(sink);
            Ok(Box::new(MockSession(Arc::clone(&self.0), writer)))
        }
    }

    fn mic() -> AudioKey {
        AudioKey::Input {
            endpoint: "mic-1".to_owned(),
        }
    }

    fn manager() -> (AudioManager, Arc<Counts>) {
        let counts = Arc::new(Counts::default());
        let manager = AudioManager::manual(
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

    #[test]
    fn two_consumers_share_one_session() {
        let (manager, counts) = manager();
        let first = manager.acquire(mic());
        let second = manager.acquire(mic());
        manager.sweep(Instant::now());
        assert_eq!(opened(&counts), 1);
        assert_eq!(first.live().format.borrow().map(|format| format.channels), Some(2));
        assert_eq!(*second.live().format.borrow(), *first.live().format.borrow());
    }

    #[test]
    fn the_session_stays_until_the_last_consumer_has_been_gone_for_the_linger_time() {
        let (manager, counts) = manager();
        let first = manager.acquire(mic());
        let second = manager.acquire(mic());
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
    fn coming_back_within_the_linger_time_reuses_the_session() {
        let (manager, counts) = manager();
        drop(manager.acquire(mic()));
        manager.sweep(Instant::now());
        let again = manager.acquire(mic());
        manager.sweep(Instant::now() + Duration::from_secs(30));
        assert_eq!(opened(&counts), 1, "no second open");
        assert_eq!(closed(&counts), 0, "a new consumer cancelled the countdown");
        drop(again);
    }

    /// Sweeps once a second from `start` for `seconds` and returns the seconds at which it tried to open.
    fn opens_over(manager: &AudioManager, counts: &Counts, start: Instant, seconds: u64) -> Vec<u64> {
        let mut at = Vec::new();
        for second in 0..seconds {
            let before = counts.calls.load(Ordering::SeqCst);
            manager.sweep(start + Duration::from_secs(second));
            if counts.calls.load(Ordering::SeqCst) > before {
                at.push(second);
            }
        }
        at
    }

    #[test]
    fn a_failed_open_is_reported_and_tried_again_every_two_seconds() {
        let (manager, counts) = manager();
        counts.fail.store(true, Ordering::SeqCst);
        let subscription = manager.acquire(mic());
        let start = Instant::now();
        assert_eq!(opens_over(&manager, &counts, start, 9), vec![0, 2, 4, 6, 8]);
        match &*subscription.live().status.borrow() {
            LiveStatus::Failed(error) => assert_eq!(error.code, "device_lost"),
            other => panic!("expected a failure, got {other:?}"),
        }
        counts.fail.store(false, Ordering::SeqCst);
        manager.sweep(start + Duration::from_secs(9));
        manager.sweep(start + Duration::from_secs(10));
        assert_eq!(opened(&counts), 1);
        assert_eq!(*subscription.live().status.borrow(), LiveStatus::Starting);
    }

    #[test]
    fn a_session_that_reports_a_failure_is_closed_and_reopened() {
        let (manager, counts) = manager();
        let _subscription = manager.acquire(mic());
        manager.sweep(Instant::now());
        counts.sinks.lock().expect("sinks")[0].set_status(LiveStatus::Failed(LiveError {
            code: "device_lost",
            message: "unplugged".to_owned(),
        }));
        manager.sweep(Instant::now());
        assert_eq!(closed(&counts), 1);
        manager.sweep(Instant::now() + Duration::from_secs(1));
        assert_eq!(opened(&counts), 1, "the retry delay has not passed");
        manager.sweep(Instant::now() + Duration::from_secs(3));
        assert_eq!(opened(&counts), 2);
        // The new open is not failed any more, so the next sweep leaves it alone.
        manager.sweep(Instant::now() + Duration::from_secs(4));
        assert_eq!(closed(&counts), 1);
    }

    #[test]
    fn a_reopened_session_gives_a_new_reader_in_its_format() {
        let (manager, counts) = manager();
        *counts.formats.lock().expect("formats") = vec![
            AudioFormat::new(44_100, 1).expect("format"),
            AudioFormat::new(48_000, 2).expect("format"),
        ];
        let subscription = manager.acquire(mic());
        manager.sweep(Instant::now());
        let first = subscription.live().take_reader().expect("first reader");
        assert_eq!((first.format().sample_rate, first.format().channels), (44_100, 1));
        assert!(subscription.live().take_reader().is_none(), "handed out once");
        counts.sinks.lock().expect("sinks")[0].set_status(LiveStatus::Failed(LiveError {
            code: "device_lost",
            message: "unplugged".to_owned(),
        }));
        manager.sweep(Instant::now());
        manager.sweep(Instant::now() + Duration::from_secs(3));
        assert!(first.is_abandoned(), "the old writer is gone");
        let second = subscription.live().take_reader().expect("second reader");
        assert_eq!((second.format().sample_rate, second.format().channels), (48_000, 2));
        assert_eq!(*subscription.live().format.borrow(), AudioFormat::new(48_000, 2));
    }

    #[test]
    fn a_key_that_comes_back_after_its_reader_was_taken_is_opened_again() {
        let (manager, counts) = manager();
        let first = manager.acquire(mic());
        let start = Instant::now();
        manager.sweep(start);
        let reader = first.live().take_reader().expect("first reader");
        drop(first);
        drop(reader);
        let second = manager.acquire(mic());
        manager.sweep(start + Duration::from_secs(1));
        manager.sweep(start + Duration::from_secs(1));
        assert_eq!(opened(&counts), 2, "the session was opened again");
        assert_eq!(closed(&counts), 1, "and the first one was closed");
        assert!(second.live().take_reader().is_some(), "the new session has a reader");
        // Nothing else is reopened afterwards.
        manager.sweep(start + Duration::from_secs(2));
        assert_eq!((opened(&counts), closed(&counts)), (2, 1));
    }

    #[test]
    fn a_key_that_comes_back_with_its_reader_still_there_is_not_reopened() {
        let (manager, counts) = manager();
        drop(manager.acquire(mic()));
        manager.sweep(Instant::now());
        let again = manager.acquire(mic());
        manager.sweep(Instant::now() + Duration::from_secs(1));
        assert_eq!((opened(&counts), closed(&counts)), (1, 0));
        assert!(again.live().take_reader().is_some());
    }

    #[test]
    fn a_second_consumer_does_not_reopen_a_session_in_use() {
        let (manager, counts) = manager();
        let first = manager.acquire(mic());
        manager.sweep(Instant::now());
        let _reader = first.live().take_reader().expect("reader");
        let _second = manager.acquire(mic());
        manager.sweep(Instant::now() + Duration::from_secs(1));
        assert_eq!((opened(&counts), closed(&counts)), (1, 0));
    }

    #[test]
    fn nobody_can_capture_audio_without_a_backend() {
        let manager = AudioManager::manual(Box::new(NoAudioSessions), LINGER, RETRY);
        let subscription = manager.acquire(AudioKey::System);
        manager.sweep(Instant::now());
        match &*subscription.live().status.borrow() {
            LiveStatus::Failed(error) => assert_eq!(error.code, "unsupported"),
            other => panic!("expected a failure, got {other:?}"),
        }
    }
}
