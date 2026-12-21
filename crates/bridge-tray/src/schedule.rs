//! When to check for updates.

use std::time::{Duration, SystemTime};

/// First automatic check after start.
pub const FIRST_CHECK_SECS: u64 = 120;
/// Interval between automatic checks.
pub const DAY_SECS: u64 = 24 * 60 * 60;
/// First wait after a failed check; it doubles up to [`DAY_SECS`].
pub const RETRY_SECS: u64 = 60 * 60;
/// How often the controller looks at the clock, so a sleeping PC is handled.
pub const TICK_SECS: u64 = 10 * 60;

/// When the next automatic check is due: `None` when automatic checks are off.
///
/// `last_attempt` is the wall-clock time of the last try (`None` before the first one, which is
/// due [`FIRST_CHECK_SECS`] after `now`, so the caller keeps the start time). `failures` counts
/// failed tries in a row: 0 waits a day, then 1 h, 2 h, 4 h ... at most a day. A last attempt in
/// the future (the clock went back) counts as `now`. The result may be in the past: due now.
pub fn next_check(now: SystemTime, last_attempt: Option<SystemTime>, failures: u32, auto: bool) -> Option<SystemTime> {
    if !auto {
        return None;
    }
    let Some(last) = last_attempt else {
        return Some(now + Duration::from_secs(FIRST_CHECK_SECS));
    };
    let last = last.min(now);
    let wait = if failures == 0 {
        DAY_SECS
    } else {
        RETRY_SECS.saturating_mul(1_u64 << (failures - 1).min(16)).min(DAY_SECS)
    };
    Some(last + Duration::from_secs(wait))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    #[test]
    fn off_means_never() {
        assert_eq!(next_check(at(100), None, 0, false), None);
        assert_eq!(next_check(at(100), Some(at(50)), 3, false), None);
    }

    #[test]
    fn first_check_two_minutes_after_start() {
        assert_eq!(next_check(at(1000), None, 0, true), Some(at(1120)));
    }

    #[test]
    fn then_every_day_from_the_last_attempt() {
        assert_eq!(next_check(at(5000), Some(at(1000)), 0, true), Some(at(1000 + DAY_SECS)));
    }

    #[test]
    fn failures_double_from_an_hour_up_to_a_day() {
        let waits: Vec<u64> = (1..=8)
            .map(|n| {
                let due = next_check(at(10_000_000), Some(at(1000)), n, true).expect("due");
                due.duration_since(at(1000)).expect("later").as_secs()
            })
            .collect();
        assert_eq!(
            waits,
            [3600, 7200, 14_400, 28_800, 57_600, DAY_SECS, DAY_SECS, DAY_SECS]
        );
        // Far ahead but within the range of the Windows clock.
        let huge = next_check(at(4_000_000_000), Some(at(1000)), u32::MAX, true).expect("due");
        assert_eq!(huge.duration_since(at(1000)).expect("later").as_secs(), DAY_SECS);
    }

    #[test]
    fn a_clock_that_went_back_does_not_postpone_forever() {
        let due = next_check(at(1000), Some(at(1_000_000)), 0, true).expect("due");
        assert_eq!(due, at(1000 + DAY_SECS));
    }

    #[test]
    fn past_due_after_sleep() {
        let due = next_check(at(10 * DAY_SECS), Some(at(1000)), 0, true).expect("due");
        assert!(due <= at(10 * DAY_SECS));
    }
}
