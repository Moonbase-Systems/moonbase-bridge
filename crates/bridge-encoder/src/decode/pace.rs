//! When each frame of a video is due.

use std::time::Duration;

use bridge_platform::Tick;
use bridge_project::Rate;

/// The times of the frames of one run, on the media clock. All in nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayClock {
    origin_ns: u64,
    paused_at: Option<u64>,
    rate: Rate,
    /// How often the clock was paused, run again, or delayed.
    shifts: u32,
}

impl PlayClock {
    /// A running clock whose frame 0 is due at `origin_ns`.
    pub fn new(origin_ns: u64, rate: Rate) -> Self {
        Self {
            origin_ns,
            paused_at: None,
            rate,
            shifts: 0,
        }
    }

    /// When the position `offset_ns` into the run is due: a frame, a sample, anything with a
    /// place on the time line of the run. The picture and the sound read the same clock, so they
    /// stay together through every pause and delay.
    pub fn at(&self, offset_ns: u64) -> u64 {
        self.origin_ns.saturating_add(offset_ns)
    }

    /// When frame `n` is due. Moves on while the clock is paused, by the length of the pause,
    /// once [`resume`](Self::resume) is called.
    pub fn due(&self, n: u64) -> u64 {
        self.at(nanos(self.rate.frame_time(n)))
    }

    /// Stops the clock at `now_ns`. A paused clock stays paused from the first call.
    pub fn pause(&mut self, now_ns: u64) {
        if self.paused_at.is_none() {
            self.paused_at = Some(now_ns);
            self.shifts += 1;
        }
    }

    /// Runs the clock again at `now_ns`: what was left until each frame still is.
    pub fn resume(&mut self, now_ns: u64) {
        if let Some(paused) = self.paused_at.take() {
            self.origin_ns = self.origin_ns.saturating_add(now_ns.saturating_sub(paused));
            self.shifts += 1;
        }
    }

    /// How often the clock was paused, run again, or delayed. A sound that follows the clock
    /// knows by a change of this number that its position jumped.
    pub const fn shifts(&self) -> u32 {
        self.shifts
    }

    /// Whether the clock is paused.
    pub fn paused(&self) -> bool {
        self.paused_at.is_some()
    }

    /// Moves every frame `delta_ns` later, or earlier when it is negative. The picture and the sound
    /// follow it together, and [`shifts`](Self::shifts) tells the sound.
    pub fn retime(&mut self, delta_ns: i64) {
        self.origin_ns = self.origin_ns.saturating_add_signed(delta_ns);
        self.shifts += 1;
    }

    /// Moves every frame `late_ns` later. A decoder that fell behind goes on from where it is
    /// instead of rushing.
    pub fn delay(&mut self, late_ns: u64) {
        self.origin_ns = self.origin_ns.saturating_add(late_ns);
        self.shifts += 1;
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

/// Pictures may sit this far off their phase, as a part of a tick's period, before they are aligned
/// again. The draw and the wake of a thread jitter by well under it, so a steady tick never
/// moves the run; a shift of an eighth of a period (4 ms at 30 fps, 2 ms at 60) is where a
/// picture starts to miss the tick it was meant for.
pub(super) const DEAD_BAND_DIV: u64 = 8;

/// Whether the frames of a clip with `clip_ns` between them fall on the grid of ticks `tick_ns`
/// apart: a clip at the rate of the Program, or at half of it, a third, and so on. A clip at
/// 25 fps in a 30 fps Program falls on no grid, so it has no phase to keep.
pub(super) fn on_grid(clip_ns: u64, tick_ns: u64) -> bool {
    if tick_ns == 0 || clip_ns < tick_ns {
        return false;
    }
    let steps = (clip_ns + tick_ns / 2) / tick_ns;
    clip_ns.abs_diff(steps * tick_ns) <= 1000
}

/// How far after its phase the time `origin_ns` lies, in `-period/2..period/2`. The phase is half
/// a period before a tick, as [`align`] makes it.
pub(super) fn phase_error(origin_ns: u64, tick_ns: u64, period_ns: u64) -> i64 {
    let period = i128::from(period_ns.max(1));
    let off = (i128::from(origin_ns) - i128::from(tick_ns) + i128::from(period_ns / 2)).rem_euclid(period);
    i64::try_from(if off >= period / 2 { off - period } else { off }).unwrap_or(0)
}

/// What to add to the origin of a run so that its frames sit half a period before the ticks
/// again. `None` while they are close enough ([`DEAD_BAND_DIV`]), or when there is no tick, no
/// period, or the clip's frames fall on no grid of ticks. After the correction the phase is exact,
/// so a steady tick asks for it once.
pub(super) fn correction(origin_ns: u64, tick: Option<Tick>, clip_ns: u64) -> Option<i64> {
    let tick = tick.filter(|tick| on_grid(clip_ns, tick.period_ns))?;
    let error = phase_error(origin_ns, tick.planned_ns, tick.period_ns);
    (error.unsigned_abs() > tick.period_ns / DEAD_BAND_DIV).then_some(-error)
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
    fn any_position_follows_the_frames_through_a_pause() {
        let mut clock = PlayClock::new(10 * MS, RATE);
        // Frame 3 of 25 fps sits 120 ms into the run, and so does the sample 5760 of 48 kHz.
        let sample_ns = 5760 * 1_000_000_000 / 48_000;
        assert_eq!(clock.at(sample_ns), clock.due(3));
        clock.pause(100 * MS);
        clock.resume(600 * MS);
        assert_eq!(clock.at(sample_ns), 10 * MS + 500 * MS + 120 * MS);
        assert_eq!(clock.at(sample_ns), clock.due(3));
        clock.delay(30 * MS);
        assert_eq!(clock.at(sample_ns), clock.due(3));
        assert_eq!(clock.at(0), 540 * MS);
    }

    #[test]
    fn the_clock_counts_its_jumps() {
        let mut clock = PlayClock::new(0, RATE);
        assert_eq!(clock.shifts(), 0);
        clock.pause(10 * MS);
        clock.pause(20 * MS);
        assert_eq!(clock.shifts(), 1);
        clock.resume(30 * MS);
        clock.resume(40 * MS);
        assert_eq!(clock.shifts(), 2);
        clock.delay(MS);
        assert_eq!(clock.shifts(), 3);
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

    fn tick(planned_ms: u64, period_ms: u64) -> Tick {
        Tick {
            planned_ns: planned_ms * MS,
            period_ns: period_ms * MS,
        }
    }

    #[test]
    fn the_phase_error_is_how_far_after_the_phase_a_frame_sits() {
        let (tick, period) = (1003 * MS, 40 * MS);
        for error in [-19, -5, 0, 5, 19] {
            let origin = align(5000 * MS, tick, period).saturating_add_signed(error * MS.cast_signed());
            assert_eq!(phase_error(origin, tick, period), error * MS.cast_signed(), "{error}");
        }
        // Half a period is as far as it gets, and it reads the same from either side.
        assert_eq!(
            phase_error(align(0, tick, period) + 20 * MS, tick, period),
            -20 * MS.cast_signed()
        );
    }

    #[test]
    fn a_clip_sits_on_the_grid_of_a_whole_number_of_ticks() {
        let ms = |n: u64| n * MS;
        assert!(on_grid(ms(33), ms(33)));
        assert!(on_grid(ms(66), ms(33)));
        assert!(on_grid(33_366_667, 33_366_667));
        assert!(on_grid(66_733_334, 33_366_667));
        assert!(!on_grid(ms(40), ms(33)), "25 fps in a 30 fps Program");
        assert!(!on_grid(33_366_667, 33_333_333), "29.97 fps in a 30 fps Program");
        assert!(!on_grid(ms(16), ms(33)), "60 fps in a 30 fps Program");
        assert!(!on_grid(ms(33), 0));
    }

    #[test]
    fn a_run_in_its_phase_is_left_alone_and_one_outside_it_is_moved_once() {
        let period = 33_333_333;
        let hint = Some(Tick {
            planned_ns: 7_000_000_000 + 4_000_000,
            period_ns: period,
        });
        let phase = align(2_000_000_000, 7_004_000_000, period);
        // Jitter inside the dead band: nothing.
        for error in [-4_000_000_i64, -1, 0, 1, 4_000_000] {
            assert_eq!(
                correction(phase.saturating_add_signed(error), hint, period),
                None,
                "{error}"
            );
        }
        // The Program clock restarted: any other phase is brought back, whatever its side.
        for error in [-16_000_000_i64, -4_200_000, 4_200_000, 7_800_000, 16_000_000] {
            let origin = phase.saturating_add_signed(error);
            let delta = correction(origin, hint, period).expect("outside the band");
            assert_eq!(delta, -error, "{error}");
            // And once moved, it stays: the same tick asks for nothing more.
            assert_eq!(correction(origin.saturating_add_signed(delta), hint, period), None);
        }
    }

    #[test]
    fn a_restart_of_the_tick_clock_is_followed_once_at_each_rate() {
        // 30, 60 and 29.97 fps; the clip at the rate of the Program, and 30 fps in a 60 fps one.
        for (clip, program) in [
            (33_333_333_u64, 33_333_333_u64),
            (16_666_667, 16_666_667),
            (33_366_667, 33_366_667),
            (33_333_334, 16_666_667),
        ] {
            let mut origin = align(10_000_000_000, 9_000_000_000, program);
            let mut corrections = 0;
            // The tick clock restarts at several other phases.
            for restart in 0..12_u64 {
                let planned = 20_000_000_000 + restart * 137_000_000 + restart * restart * 1_300_000;
                let hint = Some(Tick {
                    planned_ns: planned,
                    period_ns: program,
                });
                // Many frames on the same hint: at most one correction.
                for _ in 0..50 {
                    if let Some(delta) = correction(origin, hint, clip) {
                        origin = origin.saturating_add_signed(delta);
                        corrections += 1;
                    }
                    origin += clip;
                }
                let error = phase_error(origin, planned, program);
                assert!(
                    error.unsigned_abs() <= program / DEAD_BAND_DIV,
                    "{clip}/{program}: {error}"
                );
            }
            assert!(corrections <= 12, "{clip}/{program}: {corrections}");
        }
    }

    #[test]
    fn there_is_nothing_to_follow_without_a_tick_a_period_or_a_grid() {
        let far = 12_345_678;
        assert_eq!(correction(far, None, 33 * MS), None);
        assert_eq!(
            correction(far, Some(tick(1000, 0)), 33 * MS),
            None,
            "a hint without a period"
        );
        assert_eq!(
            correction(far, Some(tick(1000, 33)), 40 * MS),
            None,
            "25 fps in a 30 fps Program"
        );
    }

    #[test]
    fn retime_moves_a_clock_either_way_and_counts() {
        let mut clock = PlayClock::new(100 * MS, RATE);
        clock.retime(-30 * MS.cast_signed());
        assert_eq!(clock.at(0), 70 * MS);
        clock.retime(5 * MS.cast_signed());
        assert_eq!(clock.due(1), 75 * MS + 40 * MS);
        assert_eq!(clock.shifts(), 2);
    }
}
