//! When to check for updates.

use std::time::SystemTime;

/// First automatic check after start.
pub const FIRST_CHECK_SECS: u64 = 120;
/// Interval between automatic checks.
pub const DAY_SECS: u64 = 24 * 60 * 60;

/// When the next automatic check is due: `None` when automatic checks are off. `last_attempt`
/// is the wall-clock time of the last try; `failures` counts failed tries in a row.
pub fn next_check(now: SystemTime, last_attempt: Option<SystemTime>, failures: u32, auto: bool) -> Option<SystemTime> {
    let _ = (last_attempt, failures);
    auto.then_some(now)
}
