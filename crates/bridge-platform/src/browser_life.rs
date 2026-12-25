//! The life of a browser page as pure rules with a clock that the caller passes in: when it
//! reloads, how long a failed page waits before it opens again, which environment an event
//! belongs to, and whether a page still answers. The Windows engine acts on what these say.
#![cfg_attr(
    not(any(windows, target_os = "linux")),
    allow(dead_code, reason = "used by the browser engines; tested everywhere")
)]

use std::collections::HashMap;
use std::hash::Hash;
use std::time::{Duration, Instant};

use crate::browser::BrowserKey;

/// Why a page reloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reload {
    /// The page came back on screen (`refreshOnActivate`). The old picture must not show.
    OnReturn,
    /// The period of `intervalMs` is over. The old picture stays until the new document is ready.
    Interval,
}

/// What the page's document is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Document {
    /// The first one is loading.
    Loading,
    /// A document is ready.
    Ready,
    /// A reload is under way.
    Reloading,
}

/// When a page reloads.
#[derive(Debug)]
pub(crate) struct PageLife {
    refresh_on_activate: bool,
    interval: Option<Duration>,
    /// `None` until the first report.
    consumers: Option<usize>,
    /// Somebody has seen the page.
    shown: bool,
    document: Document,
    due: Option<Instant>,
    /// What is left of the period while nobody shows the page.
    paused_left: Option<Duration>,
}

impl PageLife {
    pub(crate) fn new(key: &BrowserKey) -> Self {
        Self {
            refresh_on_activate: key.refresh_on_activate,
            interval: key.interval_ms.map(|ms| Duration::from_millis(u64::from(ms))),
            consumers: None,
            shown: false,
            document: Document::Loading,
            due: None,
            paused_left: None,
        }
    }

    /// The document of a navigation is ready (`DOMContentLoaded`).
    pub(crate) fn document_ready(&mut self, now: Instant) {
        self.document = Document::Ready;
        self.due = None;
        self.paused_left = None;
        if let Some(interval) = self.interval {
            if self.consumers.is_some_and(|count| count > 0) {
                self.due = Some(now + interval);
            } else {
                self.paused_left = Some(interval);
            }
        }
    }

    /// The caller started the reload this asked for, or one of its own.
    pub(crate) fn reload_started(&mut self) {
        self.document = Document::Reloading;
        self.due = None;
        self.paused_left = None;
    }

    /// The number of consumers changed, or was told for the first time.
    pub(crate) fn consumers(&mut self, count: usize, now: Instant) -> Option<Reload> {
        let before = self.consumers.replace(count);
        let was_shown = self.shown;
        self.shown |= count > 0;
        if count == 0 {
            if let Some(due) = self.due.take() {
                self.paused_left = Some(due.saturating_duration_since(now));
            }
        } else if let Some(left) = self.paused_left.take() {
            self.due = Some(now + left);
        }
        let comes_back = before == Some(0) && count > 0 && was_shown;
        (self.refresh_on_activate && comes_back && self.document == Document::Ready).then_some(Reload::OnReturn)
    }

    /// Nobody shows the page now, somebody did, and its old picture must not come back: whatever it
    /// draws stays off the air until it returns.
    pub(crate) fn hidden(&self) -> bool {
        self.refresh_on_activate && self.shown && self.consumers == Some(0)
    }

    /// Time passes.
    pub(crate) fn tick(&mut self, now: Instant) -> Option<Reload> {
        let idle = self.consumers.is_none_or(|count| count == 0);
        if idle || self.document != Document::Ready {
            return None;
        }
        self.due.is_some_and(|due| due <= now).then_some(Reload::Interval)
    }
}

/// The first wait after a failure, and the longest.
pub(crate) const FIRST_WAIT: Duration = Duration::from_secs(2);
pub(crate) const LONGEST_WAIT: Duration = Duration::from_secs(60);
/// A page that ran this long without a failure starts again at [`FIRST_WAIT`].
pub(crate) const GOOD_RUN: Duration = Duration::from_secs(60);
/// A record nobody touched this long after its wait is forgotten.
const FORGET_AFTER: Duration = Duration::from_secs(180);

#[derive(Debug)]
struct Wait {
    next: Duration,
    due: Instant,
    live_since: Option<Instant>,
}

/// How long a failed page waits before it opens again, per key.
#[derive(Debug)]
pub(crate) struct Waits<K> {
    records: HashMap<K, Wait>,
}

impl<K: Hash + Eq> Default for Waits<K> {
    fn default() -> Self {
        Self {
            records: HashMap::new(),
        }
    }
}

impl<K: Hash + Eq> Waits<K> {
    /// When `key` may open, `None` when it may open now.
    pub(crate) fn due(&self, key: &K, now: Instant) -> Option<Instant> {
        self.records.get(key).map(|wait| wait.due).filter(|due| *due > now)
    }

    /// The page of `key` is delivering.
    pub(crate) fn live(&mut self, key: K, now: Instant) {
        if let Some(wait) = self.records.get_mut(&key) {
            wait.live_since.get_or_insert(now);
        } else {
            self.records.insert(
                key,
                Wait {
                    next: FIRST_WAIT,
                    due: now,
                    live_since: Some(now),
                },
            );
        }
    }

    /// The page of `key` failed. Returns how long it waits now.
    pub(crate) fn failed(&mut self, key: K, now: Instant) -> Duration {
        self.records.retain(|_, wait| now < wait.due + FORGET_AFTER);
        let wait = self.records.entry(key).or_insert(Wait {
            next: FIRST_WAIT,
            due: now,
            live_since: None,
        });
        if wait
            .live_since
            .is_some_and(|since| now.saturating_duration_since(since) >= GOOD_RUN)
        {
            wait.next = FIRST_WAIT;
        }
        wait.live_since = None;
        let now_wait = wait.next;
        wait.next = (wait.next * 2).min(LONGEST_WAIT);
        wait.due = now + now_wait;
        now_wait
    }
}

/// Which browser environment an event belongs to. A late event of a lost environment must not drop
/// the one that was made after it.
#[cfg_attr(not(windows), allow(dead_code, reason = "the Linux engine numbers its helpers"))]
#[derive(Debug, Default)]
pub(crate) struct Epoch {
    current: u64,
    alive: bool,
}

#[cfg_attr(not(windows), allow(dead_code, reason = "the Linux engine numbers its helpers"))]
impl Epoch {
    /// A new environment is being made. Its pages carry the number returned.
    pub(crate) fn created(&mut self) -> u64 {
        self.current += 1;
        self.alive = true;
        self.current
    }

    /// The environment `seen` lost its browser process. `true` when that is the one in use and
    /// it was not known to be lost: the caller drops it.
    pub(crate) fn lost(&mut self, seen: u64) -> bool {
        let first = self.alive && seen == self.current;
        if first {
            self.alive = false;
        }
        first
    }
}

/// What the check of a page's script asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ping {
    /// Run a script that does nothing.
    Send,
    /// No answer for too long while the page had consumers.
    Fail,
}

/// A light check for a page whose script never returns: no process fails, but nothing answers.
#[derive(Debug)]
pub(crate) struct ScriptPing {
    every: Duration,
    limit: Duration,
    next: Instant,
    outstanding: bool,
    /// Time with consumers since the script was sent.
    waited: Duration,
    last: Instant,
}

impl ScriptPing {
    pub(crate) fn new(now: Instant, every: Duration, limit: Duration) -> Self {
        Self {
            every,
            limit,
            next: now + every,
            outstanding: false,
            waited: Duration::ZERO,
            last: now,
        }
    }

    pub(crate) fn tick(&mut self, now: Instant, consumers: usize) -> Option<Ping> {
        // A stalled thread must not count as a silent page.
        let passed = now.saturating_duration_since(self.last).min(Duration::from_secs(1));
        self.last = now;
        if consumers == 0 {
            return None;
        }
        if self.outstanding {
            self.waited += passed;
            return (self.waited >= self.limit).then_some(Ping::Fail);
        }
        if now >= self.next {
            self.outstanding = true;
            self.waited = Duration::ZERO;
            return Some(Ping::Send);
        }
        None
    }

    /// The script came back.
    pub(crate) fn answered(&mut self, now: Instant) {
        self.outstanding = false;
        self.waited = Duration::ZERO;
        self.next = now + self.every;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::{BrowserKey, check_address};

    fn key(refresh: bool, interval: Option<u32>) -> BrowserKey {
        BrowserKey {
            url: check_address("https://example.com/", 9473).expect("address"),
            width: 64,
            height: 64,
            refresh_on_activate: refresh,
            interval_ms: interval,
            bypass_cache: false,
        }
    }

    fn after(start: Instant, ms: u64) -> Instant {
        start + Duration::from_millis(ms)
    }

    #[test]
    fn a_page_reloads_only_when_it_comes_back() {
        let t = Instant::now();
        let mut life = PageLife::new(&key(true, None));
        life.document_ready(t);
        // The first open is not a return.
        assert_eq!(life.consumers(1, t), None);
        assert_eq!(life.consumers(0, t), None);
        assert_eq!(life.consumers(1, after(t, 5000)), Some(Reload::OnReturn));
        // A page that does not ask for it never reloads.
        let mut plain = PageLife::new(&key(false, None));
        plain.document_ready(t);
        assert_eq!(plain.consumers(1, t), None);
        assert_eq!(plain.consumers(0, t), None);
        assert_eq!(plain.consumers(1, t), None);
        // Nobody saw a page that opened without consumers: nothing to refresh.
        let mut unseen = PageLife::new(&key(true, None));
        unseen.document_ready(t);
        assert_eq!(unseen.consumers(0, t), None);
        assert_eq!(unseen.consumers(1, t), None);
        // A page that is still loading its first document loads it anyway.
        let mut loading = PageLife::new(&key(true, None));
        assert_eq!(loading.consumers(1, t), None);
        assert_eq!(loading.consumers(0, t), None);
        assert_eq!(loading.consumers(1, t), None);
        // A reload under way is not started twice.
        let mut busy = PageLife::new(&key(true, None));
        busy.document_ready(t);
        busy.consumers(1, t);
        busy.consumers(0, t);
        assert_eq!(busy.consumers(1, t), Some(Reload::OnReturn));
        busy.reload_started();
        busy.consumers(0, t);
        assert_eq!(busy.consumers(1, t), None);
    }

    /// Also when it was hidden before its first document came: that one is old when it returns.
    #[test]
    fn a_page_that_reloads_on_return_is_hidden_after_somebody_saw_it() {
        let t = Instant::now();
        let mut life = PageLife::new(&key(true, None));
        // A page made ahead of time shows its first document at once.
        life.consumers(0, t);
        assert!(!life.hidden());
        life.consumers(1, t);
        assert!(!life.hidden());
        life.consumers(0, t);
        assert!(life.hidden());
        life.document_ready(t);
        assert!(life.hidden());
        assert_eq!(life.consumers(1, t), Some(Reload::OnReturn));
        assert!(!life.hidden());

        let mut plain = PageLife::new(&key(false, None));
        plain.consumers(1, t);
        plain.consumers(0, t);
        assert!(!plain.hidden());
    }

    #[test]
    fn the_interval_waits_without_consumers() {
        let t = Instant::now();
        let mut life = PageLife::new(&key(false, Some(5000)));
        life.consumers(1, t);
        life.document_ready(t);
        assert_eq!(life.tick(after(t, 4999)), None);
        assert_eq!(life.tick(after(t, 5000)), Some(Reload::Interval));
        life.reload_started();
        // While the reload runs the period does not run.
        assert_eq!(life.tick(after(t, 60_000)), None);
        life.document_ready(after(t, 6000));
        // Away for a minute: no reload, and the period stops where it was.
        assert_eq!(life.tick(after(t, 8000)), None);
        life.consumers(0, after(t, 8000));
        assert_eq!(life.tick(after(t, 68_000)), None);
        life.consumers(1, after(t, 68_000));
        assert_eq!(life.tick(after(t, 68_000)), None);
        // 6000 + 5000 = 11000 was due; 3000 were left at 8000.
        assert_eq!(life.tick(after(t, 70_999)), None);
        assert_eq!(life.tick(after(t, 71_000)), Some(Reload::Interval));
        // A page that opens without consumers waits for the first.
        let mut idle = PageLife::new(&key(false, Some(1000)));
        idle.consumers(0, t);
        idle.document_ready(t);
        assert_eq!(idle.tick(after(t, 10_000)), None);
        idle.consumers(1, after(t, 10_000));
        assert_eq!(idle.tick(after(t, 10_500)), None);
        assert_eq!(idle.tick(after(t, 11_000)), Some(Reload::Interval));
        // No period, no reload.
        let mut none = PageLife::new(&key(false, None));
        none.consumers(1, t);
        none.document_ready(t);
        assert_eq!(none.tick(after(t, 1_000_000)), None);
    }

    #[test]
    fn waits_grow_per_key_and_start_again_after_good_running() {
        let t = Instant::now();
        let mut waits: Waits<&str> = Waits::default();
        assert_eq!(waits.due(&"a", t), None);
        let mut now = t;
        let mut seen = Vec::new();
        for _ in 0..8 {
            let wait = waits.failed("a", now);
            seen.push(wait.as_secs());
            assert_eq!(waits.due(&"a", now), Some(now + wait));
            now += wait;
            assert_eq!(waits.due(&"a", now), None);
        }
        assert_eq!(seen, [2, 4, 8, 16, 32, 60, 60, 60]);
        // Another key does not wait.
        assert_eq!(waits.due(&"b", now), None);
        assert_eq!(waits.failed("b", now).as_secs(), 2);
        // A page that ran for a minute starts again at two seconds; a shorter run does not.
        waits.live("a", now);
        assert_eq!(waits.failed("a", now + Duration::from_secs(59)).as_secs(), 60);
        waits.live("a", now + Duration::from_secs(200));
        assert_eq!(waits.failed("a", now + Duration::from_secs(260)).as_secs(), 2);
        assert_eq!(waits.failed("a", now + Duration::from_secs(263)).as_secs(), 4);
    }

    #[test]
    fn a_late_event_of_an_old_environment_is_ignored() {
        let mut epoch = Epoch::default();
        let first = epoch.created();
        assert!(epoch.lost(first));
        // The second page of the lost environment says so too: nothing more to drop.
        assert!(!epoch.lost(first));
        let second = epoch.created();
        // A late event of the first one must not drop the new one.
        assert!(!epoch.lost(first));
        assert!(epoch.lost(second));
    }

    #[test]
    fn a_slow_page_is_not_failed_and_a_stuck_one_is() {
        let t = Instant::now();
        let at = |ms| after(t, ms);
        let mut ping = ScriptPing::new(t, Duration::from_secs(2), Duration::from_secs(10));
        assert_eq!(ping.tick(at(1000), 1), None);
        assert_eq!(ping.tick(at(2000), 1), Some(Ping::Send));
        // Slow: answers after nine seconds.
        for second in 3..=11 {
            assert_eq!(ping.tick(at(second * 1000), 1), None, "second {second}");
        }
        ping.answered(at(11_000));
        assert_eq!(ping.tick(at(12_000), 1), None);
        assert_eq!(ping.tick(at(13_000), 1), Some(Ping::Send));
        // Stuck: ten seconds with consumers and no answer. Time without consumers does not count.
        for second in 14..=15 {
            assert_eq!(ping.tick(at(second * 1000), 1), None);
        }
        for second in 16..=40 {
            assert_eq!(ping.tick(at(second * 1000), 0), None);
        }
        let mut failed_at = None;
        for second in 41..=60 {
            if ping.tick(at(second * 1000), 1) == Some(Ping::Fail) {
                failed_at = Some(second);
                break;
            }
        }
        // 2 s counted before, 8 more.
        assert_eq!(failed_at, Some(48));
    }
}
