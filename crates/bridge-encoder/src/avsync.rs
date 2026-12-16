//! Lines the picture up with the sound (step K).
//!
//! The sound is the master. It is never spliced or resampled while the stream is live, so it
//! cannot click. Every frame says when it was drawn (`Frame::drawn_ns`) and the bus says when its
//! next sample was captured, so for each tick the writer picks the frame that goes with the sound
//! it sends: the one drawn half a period after that sample was captured. The half period is the
//! frame grid: a frame shows its picture for a whole period.
//!
//! Before the stream is live the sound may be shifted once, by less than a frame, so that a frame
//! lands exactly on that time ([`align_shift`]).

use std::collections::VecDeque;
use std::sync::Arc;

use bridge_audio::SAMPLE_RATE;
use bridge_render::Frame;

/// The queue keeps the frames of this much time, and at least [`QUEUE_MIN_FRAMES`]. It is a time
/// and not a count, because the renderer may run at another rate than the stream. The sound a
/// frame goes with is about 31 ms (capture ring and resampler) plus the reserve of 40 ms, a
/// period, and the latency of the effects old; this is room for a chain of 100 ms and more.
const QUEUE_SPAN_NS: u64 = 250_000_000;
/// The fewest frames the queue keeps, for slow rates.
const QUEUE_MIN_FRAMES: usize = 8;
/// A shift of less than this is not made: 2 ms.
const DEAD_ZONE_NS: u64 = 2_000_000;
/// The picture holds the same frame at most this many ticks in a row for the sound, and then it
/// goes on at the normal rate. A sound that is late by a few frames, for example after an
/// underrun, is followed in steps of this size.
const MAX_REPEATS: u32 = 3;
/// A frame that follows the last one is kept while it is within half a period of the target and
/// this much more, so that jitter at the boundary between two frames does not make the picture
/// skip and repeat in turn.
const HYSTERESIS_NS: u64 = 1_000_000;
/// The picture follows a sound that is up to this far behind it: as far as the queue reaches. A
/// stream that wakes the renderer starts with no older frames, so with a long effect chain the
/// picture begins this late. Beyond that it goes on at the normal rate and the sound stays late.
const MAX_HOLD_NS: u64 = QUEUE_SPAN_NS;

fn frames_to_ns(frames: u64) -> u64 {
    frames * 1_000_000_000 / u64::from(SAMPLE_RATE)
}

fn ns_to_frames(ns: u64) -> u64 {
    ns * u64::from(SAMPLE_RATE) / 1_000_000_000
}

/// Frames of sound to skip (> 0) or to delay (< 0) so that a frame lands on the target time
/// `audio_ns + P/2`. `slack_frames` is the reserve less the smallest reserve.
///
/// With `e` the distance from the target back to the frame before it, delaying the sound by `e`
/// or skipping `P - e` of it puts the target on a frame. Skipping needs `P - e` frames of reserve
/// to spare, so the reserve stays in `[smallest, smallest + P)`. A shift of 2 ms or less is not
/// worth a gap in the sound.
pub(crate) fn align_shift(drawn_ns: u64, audio_ns: u64, slack_frames: usize, period_ns: u64) -> i64 {
    if period_ns == 0 {
        return 0;
    }
    let target = i128::from(audio_ns) + i128::from(period_ns / 2);
    let e = u64::try_from((target - i128::from(drawn_ns)).rem_euclid(i128::from(period_ns))).unwrap_or(0);
    if e <= DEAD_ZONE_NS || period_ns - e <= DEAD_ZONE_NS {
        return 0;
    }
    let slack_ns = frames_to_ns(slack_frames as u64);
    if slack_ns + e < period_ns {
        -i64::try_from(ns_to_frames(e)).unwrap_or(0)
    } else {
        i64::try_from(ns_to_frames(period_ns - e)).unwrap_or(0)
    }
}

/// The frames the renderer made and the writer has not sent yet, oldest first.
pub(crate) struct PictureQueue {
    frames: VecDeque<Arc<Frame>>,
    /// `drawn_ns` of the frame sent last.
    last_ns: Option<u64>,
    /// Ticks in a row that sent the same frame for the sound.
    repeats: u32,
    period_ns: u64,
    /// Frames in [`QUEUE_SPAN_NS`] at the stream's rate: 8 at 30 fps and 15 at 60 fps. The queue
    /// never holds more than twice this.
    max_frames: usize,
}

impl PictureQueue {
    pub(crate) fn new(period_ns: u64) -> Self {
        Self {
            frames: VecDeque::new(),
            last_ns: None,
            repeats: 0,
            period_ns,
            max_frames: usize::try_from(QUEUE_SPAN_NS.div_ceil(period_ns.max(1)))
                .unwrap_or(usize::MAX)
                .max(QUEUE_MIN_FRAMES),
        }
    }

    /// The newest frame, which the renderer made last.
    pub(crate) fn newest(&self) -> Option<&Arc<Frame>> {
        self.frames.back()
    }

    /// Frames held now.
    pub(crate) fn len(&self) -> usize {
        self.frames.len()
    }

    /// Keeps `frame` as the newest. A frame that is already the newest is ignored. The oldest
    /// ones go when they are older than [`QUEUE_SPAN_NS`]. The cap of twice `max_frames` limits
    /// the memory, also for frames that carry no draw time.
    pub(crate) fn push(&mut self, frame: Arc<Frame>) {
        if let Some(newest) = self.frames.back()
            && (Arc::ptr_eq(newest, &frame) || (frame.drawn_ns != 0 && frame.drawn_ns <= newest.drawn_ns))
        {
            return;
        }
        let oldest_ns = frame.drawn_ns.saturating_sub(QUEUE_SPAN_NS);
        self.frames.push_back(frame);
        while self.frames.len() > 2 * self.max_frames
            || (self.frames.len() > QUEUE_MIN_FRAMES
                && self.frames.front().is_some_and(|front| front.drawn_ns < oldest_ns))
        {
            self.frames.pop_front();
        }
    }

    /// The frame to send with the sound whose next sample was captured at `audio_ns`, and drops
    /// the older ones. `None` when no frame has come yet.
    ///
    /// - Without `audio_ns` (no mixer, no block yet, or sound the writer cannot tell the time
    ///   of), or with frames that carry no draw time, the newest frame goes, as it did before.
    /// - The target is `audio_ns + P/2`. The frame after the last one sent is kept when it is
    ///   within P/4 of its time, `last + P`, and within P/2 + 1 ms of the target, so a target on
    ///   the boundary between two frames does not flicker. Otherwise the nearest frame goes.
    /// - A sound that is behind the picture (an underrun put silence in the stream) is followed
    ///   by repeating the last frame, at most [`MAX_REPEATS`] ticks in a row, and only while the
    ///   sound is within [`MAX_HOLD_NS`]. Then the next frame goes. A dead or stuck mixer
    ///   therefore cannot hold the picture.
    /// - A sound ahead of every frame (the renderer stalled) repeats the newest frame.
    pub(crate) fn choose(&mut self, audio_ns: Option<u64>) -> Option<Arc<Frame>> {
        let newest = self.frames.back()?;
        let index = match audio_ns {
            Some(audio) if newest.drawn_ns != 0 => self.by_sound(audio + self.period_ns / 2),
            _ => self.frames.len() - 1,
        };
        self.frames.drain(..index);
        let chosen = Arc::clone(self.frames.front()?);
        self.repeats = if self.last_ns == Some(chosen.drawn_ns) {
            self.repeats + 1
        } else {
            0
        };
        self.last_ns = Some(chosen.drawn_ns);
        Some(chosen)
    }

    fn by_sound(&self, target: u64) -> usize {
        let period = self.period_ns;
        let nearest_to = |time: u64| {
            self.frames
                .iter()
                .enumerate()
                .min_by_key(|(_, frame)| frame.drawn_ns.abs_diff(time))
                .map_or(0, |(index, _)| index)
        };
        let mut index = nearest_to(target);
        let Some(last) = self.last_ns else {
            return index;
        };
        let next = nearest_to(last + period);
        let next_ns = self.frames[next].drawn_ns;
        if next_ns.abs_diff(last + period) <= period / 4 && next_ns.abs_diff(target) <= period / 2 + HYSTERESIS_NS {
            return next;
        }
        if self.frames[index].drawn_ns == last {
            if last.saturating_sub(target) > MAX_HOLD_NS {
                // Out of reach: the normal rate, one frame for each tick.
                index = next;
            } else if self.repeats >= MAX_REPEATS && index + 1 < self.frames.len() {
                index += 1;
            }
        }
        index
    }
}

#[cfg(test)]
mod tests {
    use bridge_audio::PROGRAM_RESERVE_FRAMES;
    use bridge_project::Rate;

    use super::*;

    const MS: u64 = 1_000_000;
    const START: u64 = 100_000_000_000;

    fn frame(drawn_ns: u64) -> Arc<Frame> {
        Arc::new(Frame {
            seq: 0,
            width: 1,
            height: 1,
            drawn_ns,
            data: vec![0; 4],
        })
    }

    /// The rates of the plan: 30, 60, 29.97 and 24 frames per second.
    fn rates() -> [Rate; 4] {
        [
            Rate { num: 30, den: 1 },
            Rate { num: 60, den: 1 },
            Rate { num: 30_000, den: 1001 },
            Rate { num: 24, den: 1 },
        ]
    }

    fn period(rate: Rate) -> u64 {
        u64::try_from(rate.frame_time(1).as_nanos()).expect("period")
    }

    /// A small generator for jitter: a value in `-max..=max`.
    struct Jitter(u64);

    impl Jitter {
        fn next(&mut self, max: u64) -> i64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let range = i64::try_from(max).expect("small") * 2 + 1;
            i64::try_from((self.0 >> 33) % u64::try_from(range).expect("positive")).expect("small")
                - i64::try_from(max).expect("small")
        }
    }

    fn shifted(time: u64, by: i64) -> u64 {
        time.checked_add_signed(by).expect("time")
    }

    /// What a simulated run of the writer saw.
    #[derive(Default)]
    struct Outcome {
        /// `drawn - P/2 - audio` of every tick after the alignment, in nanoseconds.
        errors: Vec<i64>,
        /// The `drawn_ns` sent at every tick.
        sent: Vec<u64>,
        most_held: usize,
        /// Ticks the picture was repeated for the sound.
        reserve_end: usize,
    }

    /// The writer on a simulated clock. The renderer draws frame `k` at `phase + k P` (plus
    /// jitter) and it reaches the writer `readback_ns` later. The sound captured `path_ns` before
    /// the tick enters the writer at tick `n`: its next sample is `n P - path` old. `audio` says
    /// what the bus tells the writer at tick `n`: `None` for a dead mixer, a time otherwise.
    struct Run {
        rate: Rate,
        phase_ns: u64,
        path_ns: u64,
        jitter_ns: u64,
        readback_ns: u64,
        /// Frames stop arriving from tick `.0` to tick `.1`.
        stall: Option<(u64, u64)>,
        /// Called with the tick, to change the nominal sound time: returns an offset to add and
        /// whether the mixer tells the time at all.
        sound: fn(u64) -> (i64, bool),
        /// Ticks the writer is not live, so it aligns the sound.
        align_ticks: u64,
        /// Frames are taken when they arrive (as the writer does) or once per tick (as it did).
        on_arrival: bool,
        /// The renderer wakes with the stream: no frame is older than the first tick.
        cold_start: bool,
        /// The renderer starts a new clock: no frame is drawn from tick `.0` for `.1` ticks, and
        /// the ones after that have the phase `.2` in nanoseconds.
        restart: Option<(u64, u64, u64)>,
        /// The renderer goes to the rate `.1` at tick `.0`. The stream keeps its own.
        renderer: Option<(u64, Rate)>,
    }

    impl Run {
        fn new(rate: Rate, phase_ns: u64, path_ns: u64) -> Self {
            Self {
                rate,
                phase_ns,
                path_ns,
                jitter_ns: 0,
                readback_ns: 2 * MS,
                stall: None,
                sound: |_| (0, true),
                align_ticks: 3,
                on_arrival: true,
                cold_start: false,
                restart: None,
                renderer: None,
            }
        }

        fn play(&self, ticks: u64) -> Outcome {
            let p = period(self.rate);
            let at_rate = |rate: Rate, n: u64| {
                u64::try_from(u128::from(n) * 1_000_000_000 * u128::from(rate.den) / u128::from(rate.num))
                    .expect("time")
            };
            let exact = |n: u64| at_rate(self.rate, n);
            let mut jitter = Jitter(7);
            // Frames drawn from 2 s before the start, with their arrival times.
            let before = if self.cold_start { 0 } else { 2_000_000_000 };
            let first_frame = START - before + self.phase_ns;
            let mut drawn: Vec<u64> = (0..(ticks + 200)).map(|k| first_frame + exact(k)).collect();
            if let Some((tick, gap, phase_ns)) = self.restart {
                drawn.retain(|drawn| *drawn < START + exact(tick));
                drawn.extend((tick + gap..ticks).map(|k| START + phase_ns + exact(k)));
            }
            if let Some((tick, rate)) = self.renderer {
                let from = START + self.phase_ns + exact(tick);
                drawn.retain(|drawn| *drawn < from);
                drawn.extend(
                    (0..)
                        .map(|k| from + at_rate(rate, k))
                        .take_while(|drawn| *drawn < START + exact(ticks)),
                );
            }
            let mut arrivals: Vec<(u64, u64)> = drawn
                .into_iter()
                .map(|drawn| {
                    let drawn = shifted(drawn, jitter.next(self.jitter_ns));
                    (drawn + self.readback_ns, drawn)
                })
                .collect();
            arrivals.sort_unstable();
            let mut next_arrival = 0;
            let mut queue = PictureQueue::new(p);
            let mut out = Outcome::default();
            let mut audio_shift: i64 = 0;
            let mut reserve = PROGRAM_RESERVE;
            let mut latest: Option<Arc<Frame>> = None;
            for n in 0..ticks {
                let tick_at = shifted(START + exact(n), jitter.next(self.jitter_ns));
                while next_arrival < arrivals.len() && arrivals[next_arrival].0 <= tick_at {
                    let (_, drawn) = arrivals[next_arrival];
                    next_arrival += 1;
                    if self.stall.is_some_and(|(from, to)| (from..to).contains(&n)) {
                        continue;
                    }
                    let frame = frame(drawn);
                    if self.on_arrival {
                        queue.push(frame);
                    } else {
                        latest = Some(frame);
                    }
                }
                if !self.on_arrival
                    && let Some(frame) = latest.take()
                {
                    queue.push(frame);
                }
                let (offset, tells) = (self.sound)(n);
                let nominal = shifted(START + exact(n), offset - i64::try_from(self.path_ns).expect("path"));
                let mut audio = shifted(nominal, audio_shift);
                if n < self.align_ticks
                    && tells
                    && let Some(newest) = queue.newest()
                {
                    let shift = align_shift(newest.drawn_ns, audio, reserve - PROGRAM_RESERVE, p);
                    let ns = i64::try_from(frames_to_ns(shift.unsigned_abs())).expect("small");
                    if shift > 0 {
                        audio_shift += ns;
                        reserve -= usize::try_from(shift).expect("positive");
                    } else if shift < 0 {
                        audio_shift -= ns;
                        reserve += usize::try_from(-shift).expect("positive");
                    }
                    audio = shifted(nominal, audio_shift);
                }
                let chosen = queue.choose(tells.then_some(audio));
                out.most_held = out.most_held.max(queue.len());
                if let Some(chosen) = chosen {
                    out.sent.push(chosen.drawn_ns);
                    if n >= self.align_ticks && tells {
                        out.errors.push(
                            i64::try_from(chosen.drawn_ns).expect("time")
                                - i64::try_from(p / 2).expect("period")
                                - i64::try_from(audio).expect("time"),
                        );
                    }
                }
            }
            out.reserve_end = reserve;
            out
        }
    }

    const PROGRAM_RESERVE: usize = PROGRAM_RESERVE_FRAMES;

    fn mean(values: &[i64]) -> f64 {
        #[expect(clippy::cast_precision_loss, reason = "a test")]
        let (sum, count) = (values.iter().sum::<i64>() as f64, values.len() as f64);
        sum / count
    }

    #[test]
    fn the_alignment_puts_a_frame_on_the_sound_at_every_phase_rate_and_latency() {
        for rate in rates() {
            let p = period(rate);
            for phase in 0..10 {
                for path_ms in [30, 36, 56, 82] {
                    let run = Run::new(rate, phase * p / 10, path_ms * MS).play(300);
                    let mean_ms = mean(&run.errors) / 1e6;
                    assert!(
                        mean_ms.abs() <= 2.0,
                        "{rate:?} phase {phase} path {path_ms}: mean {mean_ms} ms"
                    );
                    let worst = run
                        .errors
                        .iter()
                        .map(|error| error.unsigned_abs())
                        .max()
                        .expect("errors");
                    assert!(
                        worst <= p / 2 + MS,
                        "{rate:?} phase {phase} path {path_ms}: worst {worst} ns"
                    );
                    assert!(run.reserve_end >= PROGRAM_RESERVE);
                    let slack = frames_to_ns((run.reserve_end - PROGRAM_RESERVE) as u64);
                    assert!(slack < p, "the reserve stays in [1920, 1920 + P): {slack} ns of slack");
                    assert!(run.most_held <= 8, "{} frames held", run.most_held);
                }
            }
        }
    }

    #[test]
    fn a_live_latency_change_of_20_ms_leaves_the_error_within_half_a_period() {
        for rate in rates() {
            let p = period(rate);
            for phase in 0..10 {
                let mut run = Run::new(rate, phase * p / 10, 56 * MS);
                run.sound = |n| if n < 150 { (0, true) } else { (-20_000_000, true) };
                let outcome = run.play(400);
                // The error is measured from the change on.
                let worst = outcome.errors[150 - 3..]
                    .iter()
                    .map(|error| error.unsigned_abs())
                    .max()
                    .expect("errors");
                assert!(
                    worst <= p / 2 + MS,
                    "{rate:?} phase {phase}: {worst} ns after the change"
                );
                // One step, not a stutter: no frame is sent more than once in a row beyond what
                // the step needs.
                let repeats = outcome.sent.windows(2).filter(|pair| pair[0] == pair[1]).count();
                assert!(repeats <= 2, "{rate:?} phase {phase}: {repeats} repeated frames");
            }
        }
    }

    #[test]
    fn a_slider_that_moves_the_latency_by_a_few_milliseconds_does_not_make_the_picture_stutter() {
        // A drag over a limiter lookahead swaps the graph every 5 ticks and the latency steps by
        // 1 ms, up to 3 ms and back. Every phase: the frame stays or moves once, never in turns.
        for rate in rates() {
            let p = period(rate);
            for phase in 0..10 {
                let mut run = Run::new(rate, phase * p / 10, 56 * MS);
                run.sound = |n| {
                    let step = i64::try_from((n / 5) % 8).expect("small");
                    (-(if step < 4 { step } else { 8 - step }) * 1_000_000, true)
                };
                let outcome = run.play(400);
                let odd = outcome.sent[10..]
                    .windows(2)
                    .filter(|pair| pair[1].abs_diff(pair[0]) > p + p / 2 || pair[1] <= pair[0])
                    .count();
                assert!(odd <= 2, "{rate:?} phase {phase}: {odd} skipped or repeated frames");
            }
        }
    }

    #[test]
    fn with_jitter_on_the_boundary_every_frame_is_sent_once() {
        for rate in [Rate { num: 30, den: 1 }, Rate { num: 60, den: 1 }] {
            let p = period(rate);
            // The renderer's frames reach the writer right at the tick: readback 0, jitter 3 ms.
            let mut run = Run::new(rate, 0, 56 * MS);
            run.jitter_ns = 3 * MS;
            run.readback_ns = 0;
            let outcome = run.play(10_000);
            let mut sent = outcome.sent[100..9_900].to_vec();
            let all = sent.len();
            sent.dedup();
            assert_eq!(sent.len(), all, "{rate:?}: a frame was sent twice in a row");
            // And none was skipped: consecutive frames are one period apart, give or take jitter.
            let gaps = outcome.sent[100..9_900]
                .windows(2)
                .filter(|pair| pair[1] - pair[0] > p + p / 2)
                .count();
            assert_eq!(gaps, 0, "{rate:?}: a frame was missed");
            // Taking one frame per tick, as the writer did, loses frames on the same input.
            let mut once = Run::new(rate, 0, 56 * MS);
            once.jitter_ns = 3 * MS;
            once.readback_ns = 0;
            once.on_arrival = false;
            let old = once.play(10_000);
            let missed = old.sent[100..9_900]
                .windows(2)
                .filter(|pair| pair[1] == pair[0] || pair[1] - pair[0] > p + p / 2)
                .count();
            assert!(missed > 0, "{rate:?}: the input does not show the problem");
        }
    }

    #[test]
    fn after_a_render_stall_the_last_frame_repeats_and_the_picture_recovers() {
        let rate = Rate { num: 30, den: 1 };
        let p = period(rate);
        let mut run = Run::new(rate, p / 4, 56 * MS);
        run.stall = Some((100, 110));
        let outcome = run.play(300);
        let during = &outcome.sent[103..110];
        assert!(
            during.windows(2).all(|pair| pair[0] == pair[1]),
            "the last frame repeats"
        );
        let worst = outcome.errors[150..]
            .iter()
            .map(|error| error.unsigned_abs())
            .max()
            .expect("errors");
        assert!(worst <= p / 2 + MS, "{worst} ns after the stall");
    }

    #[test]
    fn the_picture_follows_the_sound_again_after_the_renderer_starts_a_new_clock() {
        // A lost GPU device: no frame from tick 100 to 160, then frames a third of a period off the
        // old ones. The sound goes on, and the stream is live, so it is not shifted for them.
        for rate in rates() {
            let p = period(rate);
            for phase in 0..10 {
                let phase_ns = phase * p / 10;
                let mut run = Run::new(rate, phase_ns, 56 * MS);
                run.restart = Some((100, 60, phase_ns + p / 3));
                let outcome = run.play(400);
                let sent = &outcome.sent;
                let name = format!("{rate:?} phase {phase}");
                assert_eq!(sent.len(), 400, "{name}: every tick sends a frame");
                assert!(
                    sent.windows(2).all(|pair| pair[0] <= pair[1]),
                    "{name}: never back in time"
                );
                // The sound reaches the last frame a few ticks into the gap. It stays until the end.
                assert!(
                    sent[110..160].iter().all(|drawn| *drawn == sent[110]),
                    "{name}: the last frame repeats"
                );
                // `errors` begins after the ticks of the alignment.
                let worst = outcome.errors[160 + 30 - 3..]
                    .iter()
                    .map(|error| error.unsigned_abs())
                    .max()
                    .expect("errors");
                assert!(worst <= p / 2 + MS, "{name}: {worst} ns after the gap");
                let back = sent.iter().position(|drawn| *drawn > sent[110]).expect("new frames");
                assert!(back <= 170, "{name}: the picture moves again at tick {back}");
                let longest = longest_run(&sent[back..]);
                assert!(longest <= 4, "{name}: a frame was sent {longest} times in a row");
            }
        }
    }

    #[test]
    fn a_dead_mixer_does_not_hold_the_picture() {
        let rate = Rate { num: 30, den: 1 };
        let mut run = Run::new(rate, 5 * MS, 56 * MS);
        run.sound = |_| (0, false);
        let outcome = run.play(300);
        let p = period(rate);
        assert!(
            outcome.sent[5..]
                .windows(2)
                .all(|pair| pair[1] > pair[0] && pair[1] - pair[0] <= p + 2 * MS),
            "the newest frame goes every tick, one after the other"
        );
    }

    /// The longest run of the same frame sent in a row.
    fn longest_run(sent: &[u64]) -> usize {
        let mut longest = 1;
        let mut run = 1;
        for pair in sent.windows(2) {
            run = if pair[0] == pair[1] { run + 1 } else { 1 };
            longest = longest.max(run);
        }
        longest
    }

    #[test]
    fn a_short_underrun_is_followed_and_a_long_one_does_not_hold_the_picture() {
        let rate = Rate { num: 30, den: 1 };
        let p = period(rate);
        // The sound stalls for 2 ticks: it is 2 periods late afterwards, and the picture waits.
        let mut run = Run::new(rate, p / 2, 56 * MS);
        run.sound = |n| {
            let late = if n >= 100 { 2 * 33_333_333 } else { 0 };
            (-late, true)
        };
        let outcome = run.play(300);
        assert!(
            longest_run(&outcome.sent[10..]) <= 4,
            "{}",
            longest_run(&outcome.sent[10..])
        );
        let worst = outcome.errors[150..]
            .iter()
            .map(|error| error.unsigned_abs())
            .max()
            .expect("errors");
        assert!(worst <= p / 2 + MS, "followed: {worst} ns");
        // A sound 20 periods late is out of reach: the picture goes on at the normal rate.
        let mut run = Run::new(rate, p / 2, 56 * MS);
        run.sound = |n| (if n >= 100 { -20 * 33_333_333 } else { 0 }, true);
        let outcome = run.play(300);
        assert!(
            longest_run(&outcome.sent[10..]) <= 4,
            "{}",
            longest_run(&outcome.sent[10..])
        );
        let moved = outcome.sent[150..].windows(2).filter(|pair| pair[1] > pair[0]).count();
        assert!(moved >= 140, "the picture keeps moving: {moved} steps in 150 ticks");
    }

    #[test]
    fn the_picture_is_aligned_again_within_a_second_after_the_sound_comes_back() {
        let rate = Rate { num: 30, den: 1 };
        let p = period(rate);
        // The mixer is dead from tick 100 to 250 (5 s), then back with the right time.
        let mut run = Run::new(rate, p / 5, 56 * MS);
        run.sound = |n| (0, !(100..250).contains(&n));
        let outcome = run.play(400);
        // `errors` holds the ticks that tell the time; the first ones after the outage.
        let after: Vec<i64> = outcome.errors[100 - 3..].to_vec();
        assert!(
            after.iter().take(30).all(|error| error.unsigned_abs() <= p / 2 + MS),
            "aligned from the first tick: {:?}",
            &after[..5]
        );
        assert!(longest_run(&outcome.sent[250..]) <= 4);
    }

    #[test]
    fn a_frame_without_a_draw_time_goes_newest_first() {
        let mut queue = PictureQueue::new(33_333_333);
        queue.push(frame(0));
        assert!(queue.choose(Some(START)).is_some());
        // Unstamped frames are not the same frame: each one is kept.
        let first = frame(0);
        let second = frame(0);
        queue.push(Arc::clone(&first));
        queue.push(Arc::clone(&second));
        let chosen = queue.choose(Some(START)).expect("frame");
        assert!(Arc::ptr_eq(&chosen, &second));
        assert!(PictureQueue::new(1).choose(None).is_none());
    }

    #[test]
    fn the_queue_keeps_a_quarter_second_and_ignores_a_repeat() {
        for (period, kept) in [(33_333_333, 8), (16_666_667, 15), (41_666_667, 8)] {
            let mut queue = PictureQueue::new(period);
            let same = frame(START);
            queue.push(Arc::clone(&same));
            queue.push(Arc::clone(&same));
            queue.push(frame(START));
            assert_eq!(queue.len(), 1);
            for k in 1..40 {
                queue.push(frame(START + k * period));
            }
            assert_eq!(queue.len(), kept, "period {period}");
        }
    }

    #[test]
    fn a_long_effect_chain_at_60_fps_still_sends_every_frame_once() {
        // The sound is 31 ms + 40 ms + 60 ms of chain + a period old: 150 ms, nine frames.
        let rate = Rate { num: 60, den: 1 };
        let p = period(rate);
        for phase in 0..10 {
            let mut run = Run::new(rate, phase * p / 10, 150 * MS);
            run.jitter_ns = 3 * MS;
            run.readback_ns = 0;
            let outcome = run.play(10_000);
            let sent = &outcome.sent[100..9_900];
            let gaps = sent
                .windows(2)
                .filter(|pair| pair[1] <= pair[0] || pair[1] - pair[0] > p + p / 2)
                .count();
            assert_eq!(gaps, 0, "phase {phase}: a frame was repeated or missed");
            let worst = outcome.errors[100..]
                .iter()
                .map(|error| error.unsigned_abs())
                .max()
                .expect("errors");
            assert!(worst <= p / 2 + 4 * MS, "phase {phase}: {worst} ns");
            assert!(outcome.most_held <= 15, "{} frames held", outcome.most_held);
        }
    }

    #[test]
    fn a_stream_that_wakes_the_renderer_still_follows_a_long_effect_chain() {
        // The sound is 255 ms old at the first tick, and no frame is older than that tick: the
        // picture starts far ahead of the sound and has to wait for it.
        for (rate, readback_ms) in [(Rate { num: 30, den: 1 }, 35), (Rate { num: 60, den: 1 }, 20)] {
            let p = period(rate);
            for phase in 0..10 {
                let mut run = Run::new(rate, phase * p / 10, 255 * MS);
                run.readback_ns = readback_ms * MS;
                run.cold_start = true;
                let outcome = run.play(300);
                let worst = outcome.errors[60..]
                    .iter()
                    .map(|error| error.unsigned_abs())
                    .max()
                    .expect("errors");
                assert!(worst <= p / 2 + MS, "{rate:?} phase {phase}: {worst} ns");
                let longest = longest_run(&outcome.sent);
                assert!(
                    longest <= 4,
                    "{rate:?} phase {phase}: a frame was sent {longest} times in a row"
                );
            }
        }
    }

    #[test]
    fn a_renderer_that_gets_faster_than_the_stream_still_follows_a_long_effect_chain() {
        // The project goes to 60 fps while the stream keeps its rate: the queue must still reach
        // back to the sound, with more frames in it.
        let fast = Rate { num: 60, den: 1 };
        for rate in [Rate { num: 30, den: 1 }, Rate { num: 24, den: 1 }] {
            let p = period(rate);
            let most = 2 * PictureQueue::new(p).max_frames;
            for path_ms in [180, 215] {
                for phase in 0..10 {
                    let mut run = Run::new(rate, phase * p / 10, path_ms * MS);
                    run.readback_ns = 20 * MS;
                    run.renderer = Some((100, fast));
                    let outcome = run.play(400);
                    let name = format!("{rate:?} path {path_ms} phase {phase}");
                    // `errors` begins after the ticks of the alignment.
                    let worst = outcome.errors[160 - 3..]
                        .iter()
                        .map(|error| error.unsigned_abs())
                        .max()
                        .expect("errors");
                    assert!(worst <= p / 2 + MS, "{name}: {worst} ns");
                    assert!(outcome.most_held <= most, "{name}: {} frames held", outcome.most_held);
                }
            }
        }
    }

    #[test]
    fn the_queue_has_a_hard_cap_for_a_fast_renderer_and_for_frames_without_a_draw_time() {
        let mut queue = PictureQueue::new(33_333_333);
        for k in 1..100 {
            queue.push(frame(START + k * 4 * MS));
        }
        assert_eq!(queue.len(), 16, "250 frames per second");
        let mut queue = PictureQueue::new(33_333_333);
        for _ in 0..100 {
            queue.push(frame(0));
        }
        assert_eq!(queue.len(), 16, "no draw time");
    }

    #[test]
    fn a_shift_below_the_dead_zone_is_not_made_and_the_others_land_on_a_frame() {
        let p = 33_333_333;
        // On target already, or within 2 ms of a frame.
        assert_eq!(align_shift(START, START - p / 2, 0, p), 0);
        assert_eq!(align_shift(START + 2 * MS, START - p / 2, 0, p), 0);
        assert_eq!(align_shift(START - 2 * MS, START - p / 2, 0, p), 0);
        for extra in [3 * MS, 10 * MS, 16 * MS, 25 * MS, 31 * MS] {
            let audio = START - p / 2 + extra;
            // No slack: always a delay.
            let shift = align_shift(START, audio, 0, p);
            assert!(shift < 0, "{extra}: {shift}");
            let moved = audio - frames_to_ns(shift.unsigned_abs());
            assert!((moved + p / 2 - START) % p < 30_000 || p - (moved + p / 2 - START) % p < 30_000);
            // A reserve with enough slack skips instead.
            let shift = align_shift(START, audio, 1_600, p);
            assert!(shift > 0, "{extra}: {shift}");
            let moved = audio + frames_to_ns(shift.unsigned_abs());
            assert!((moved + p / 2 - START) % p < 30_000 || p - (moved + p / 2 - START) % p < 30_000);
        }
        assert_eq!(align_shift(START, START, 0, 0), 0);
    }
}
