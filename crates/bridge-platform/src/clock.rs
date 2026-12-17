//! The clock `captured_ns` is on (D1a).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

static START: OnceLock<Instant> = OnceLock::new();

/// One monotonic clock for the whole process. On Windows `Instant` is the performance counter
/// (QPC), the same clock WGC stamps its frames with, so a capture time converts without drift.
#[derive(Debug, Clone, Copy)]
pub struct MediaClock;

impl MediaClock {
    /// Nanoseconds since the first use of the clock.
    pub fn now_ns() -> u64 {
        Self::ns_at(Instant::now())
    }

    /// `instant` in nanoseconds on this clock. An instant before the clock started is `0`.
    pub fn ns_at(instant: Instant) -> u64 {
        let start = *START.get_or_init(Instant::now);
        u64::try_from(instant.saturating_duration_since(start).as_nanos()).unwrap_or(u64::MAX)
    }

    /// The clock time `age_ns` ago, `0` when the clock is younger than that.
    pub fn before_now(age_ns: u64) -> u64 {
        Self::now_ns().saturating_sub(age_ns)
    }
}

/// The newest Program tick, as the renderer plans it. Video decoders read it to publish their frames
/// half a period after a tick.
///
/// The time is when the tick was due, not when its draw began: a slow draw must not move the phase
/// the decoders align to. The period is the Program's, so a decoder knows whether its own frames
/// sit on the grid of the ticks at all.
#[derive(Debug, Default)]
pub struct TickHint {
    planned_ns: AtomicU64,
    period_ns: AtomicU64,
}

/// What [`TickHint::get`] reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tick {
    /// When the tick was due, on the [`MediaClock`].
    pub planned_ns: u64,
    /// Time between ticks. `0` when the writer does not know it.
    pub period_ns: u64,
}

impl TickHint {
    /// A hint with no tick yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a tick. `planned_ns` `0` means none.
    pub fn publish(&self, planned_ns: u64, period_ns: u64) {
        // The period first: a reader that sees the new time sees its period too.
        self.period_ns.store(period_ns, Ordering::Release);
        self.planned_ns.store(planned_ns, Ordering::Release);
    }

    /// The newest tick, `None` before the first.
    pub fn get(&self) -> Option<Tick> {
        let planned_ns = self.planned_ns.load(Ordering::Acquire);
        let period_ns = self.period_ns.load(Ordering::Acquire);
        (planned_ns != 0).then_some(Tick { planned_ns, period_ns })
    }
}

/// How long ago `stamp_ns` was, `now_ns` minus it, clamped to `0..=u64::MAX`. A stamp from the
/// future is 0 old.
#[cfg_attr(
    not(windows),
    allow(dead_code, reason = "used by the Windows capture code; tested on every system")
)]
pub(crate) fn stamp_age_ns(now_ns: i128, stamp_ns: i128) -> u64 {
    u64::try_from((now_ns - stamp_ns).max(0)).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_tick_hint_is_empty_until_a_tick_is_published() {
        let hint = TickHint::new();
        assert_eq!(hint.get(), None);
        hint.publish(5, 0);
        assert_eq!(
            hint.get(),
            Some(Tick {
                planned_ns: 5,
                period_ns: 0
            })
        );
        hint.publish(40_000_000, 33_333_333);
        assert_eq!(hint.get().map(|tick| tick.period_ns), Some(33_333_333));
        hint.publish(0, 33_333_333);
        assert_eq!(hint.get(), None);
    }

    #[test]
    fn the_clock_only_moves_forward() {
        let first = MediaClock::now_ns();
        std::thread::sleep(Duration::from_millis(5));
        let second = MediaClock::now_ns();
        assert!(second >= first + 4_000_000, "{first} then {second}");
    }

    #[test]
    fn a_stamp_age_is_now_minus_the_stamp() {
        assert_eq!(stamp_age_ns(1_030_000_000, 1_000_000_000), 30_000_000);
        assert_eq!(stamp_age_ns(1_000_000_000, 1_030_000_000), 0);
        assert_eq!(stamp_age_ns(i128::MAX, 0), u64::MAX);
    }
}
