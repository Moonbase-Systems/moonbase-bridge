//! The clock `captured_ns` is on (D1a).

use std::sync::OnceLock;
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
