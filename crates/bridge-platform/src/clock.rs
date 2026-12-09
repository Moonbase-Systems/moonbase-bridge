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
}
