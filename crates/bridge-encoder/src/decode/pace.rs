//! When each frame of a video is due.

use std::time::Duration;

use bridge_project::Rate;

/// The times of the frames of one run, on the media clock. All in nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayClock {
    origin_ns: u64,
    paused_at: Option<u64>,
    rate: Rate,
}

impl PlayClock {
    /// A running clock whose frame 0 is due at `origin_ns`.
    pub fn new(origin_ns: u64, rate: Rate) -> Self {
        Self {
            origin_ns,
            paused_at: None,
            rate,
        }
    }

    /// When frame `n` is due. Moves on while the clock is paused, by the length of the pause,
    /// once [`resume`](Self::resume) is called.
    pub fn due(&self, n: u64) -> u64 {
        self.origin_ns.saturating_add(nanos(self.rate.frame_time(n)))
    }

    /// Stops the clock at `now_ns`. A paused clock stays paused from the first call.
    pub fn pause(&mut self, now_ns: u64) {
        self.paused_at.get_or_insert(now_ns);
    }

    /// Runs the clock again at `now_ns`: what was left until each frame still is.
    pub fn resume(&mut self, now_ns: u64) {
        if let Some(paused) = self.paused_at.take() {
            self.origin_ns = self.origin_ns.saturating_add(now_ns.saturating_sub(paused));
        }
    }

    /// Whether the clock is paused.
    pub fn paused(&self) -> bool {
        self.paused_at.is_some()
    }

    /// Moves every frame `late_ns` later. A decoder that fell behind goes on from where it is
    /// instead of rushing.
    pub fn delay(&mut self, late_ns: u64) {
        self.origin_ns = self.origin_ns.saturating_add(late_ns);
    }
}

/// The first time at or after `origin_ns` that lies half a period before a Program tick, so a
/// frame is ready when the tick takes it and jitter does not show one frame twice.
///
/// `tick_ns` is the time of any tick, `period_ns` the time between ticks. Without a tick (`0`)
/// the origin stays.
pub fn align(origin_ns: u64, tick_ns: u64, period_ns: u64) -> u64 {
    if tick_ns == 0 || period_ns == 0 {
        return origin_ns;
    }
    let phase = (tick_ns % period_ns + period_ns - period_ns / 2) % period_ns;
    origin_ns + (phase + period_ns - origin_ns % period_ns) % period_ns
}

fn nanos(time: Duration) -> u64 {
    u64::try_from(time.as_nanos()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: Rate = Rate { num: 25, den: 1 };
    const MS: u64 = 1_000_000;

    #[test]
    fn frames_are_one_period_apart() {
        let clock = PlayClock::new(10 * MS, RATE);
        assert_eq!(clock.due(0), 10 * MS);
        assert_eq!(clock.due(25), 1010 * MS);
    }

    #[test]
    fn a_pause_moves_the_later_frames_by_its_length() {
        let mut clock = PlayClock::new(0, RATE);
        clock.pause(100 * MS);
        clock.pause(200 * MS);
        assert!(clock.paused());
        clock.resume(600 * MS);
        clock.resume(900 * MS);
        assert!(!clock.paused());
        assert_eq!(clock.due(3), 120 * MS + 500 * MS);
    }

    #[test]
    fn frames_land_between_two_ticks() {
        let period = 40 * MS;
        let tick = 1003 * MS;
        for origin in [0, 1003 * MS, 1500 * MS, 5023 * MS] {
            let aligned = align(origin, tick, period);
            assert!(aligned >= origin && aligned < origin + period, "{origin} {aligned}");
            assert_eq!((aligned + period - tick % period) % period, period / 2, "{origin}");
        }
        assert_eq!(align(7, 0, period), 7);
    }
}
