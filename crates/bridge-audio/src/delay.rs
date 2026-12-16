//! A delay line for one channel's program send: `syncOffsetMs` and the alignment of channels
//! whose effects delay the sound by different amounts (step K).
//!
//! The line is a ring of [`LINE_FRAMES`] stereo frames. It is made off the mixer thread, and at a
//! graph swap it moves from the old strip to the new one, so a swap allocates and frees nothing
//! on the mixer thread. A new delay is reached by a crossfade between the old and the new tap
//! over [`FADE_FRAMES`], which is two blocks, so a change never steps.

use crate::block::{BLOCK_FRAMES, CHANNELS};

/// Frames of the ring: 1.36 s.
const LINE_FRAMES: usize = 65_536;
/// The longest delay: what the ring holds beside the block being written.
pub(crate) const MAX_DELAY_FRAMES: usize = LINE_FRAMES - BLOCK_FRAMES;
/// Frames of the crossfade between two taps: 20 ms.
const FADE_FRAMES: usize = 960;

#[derive(Debug)]
pub(crate) struct DelayLine {
    /// Interleaved stereo. Empty for a line that passes the signal through.
    ring: Vec<f32>,
    /// Index of the next frame to write.
    write: usize,
    /// The tap the signal comes out of now, in frames behind the write position.
    delay: usize,
    /// The tap the crossfade runs to.
    fading_to: Option<usize>,
    /// The newest tap asked for. A change during a crossfade waits for its end.
    next: usize,
    /// Frames of the crossfade done.
    done: usize,
}

impl DelayLine {
    /// A line that passes the signal through and cannot delay. Allocates nothing.
    pub(crate) const fn empty() -> Self {
        Self {
            ring: Vec::new(),
            write: 0,
            delay: 0,
            fading_to: None,
            next: 0,
            done: 0,
        }
    }

    /// A line at `delay` frames. Off the mixer thread: this allocates 512 kB.
    pub(crate) fn new(delay: usize) -> Self {
        let delay = delay.min(MAX_DELAY_FRAMES);
        Self {
            ring: vec![0.0; LINE_FRAMES * CHANNELS],
            write: 0,
            delay,
            fading_to: None,
            next: delay,
            done: 0,
        }
    }

    /// Whether this line has a ring, so that it can delay.
    pub(crate) fn can_delay(&self) -> bool {
        !self.ring.is_empty()
    }

    /// The tap the signal comes out of, for tests.
    #[cfg(test)]
    pub(crate) fn current(&self) -> usize {
        self.delay
    }

    /// Asks for `delay` frames. It is reached by a crossfade that starts at the next block, or
    /// after the one that runs now. Without a ring this does nothing.
    pub(crate) fn set(&mut self, delay: usize) {
        if self.can_delay() {
            self.next = delay.min(MAX_DELAY_FRAMES);
        }
    }

    /// Writes `block` (`BLOCK_FRAMES` stereo frames) and reads the same number of frames `delay`
    /// behind into `out`. Nothing here allocates.
    pub(crate) fn process(&mut self, block: &[f32], out: &mut [f32]) {
        if self.ring.is_empty() {
            out.copy_from_slice(block);
            return;
        }
        if self.fading_to.is_none() && self.next != self.delay {
            self.fading_to = Some(self.next);
            self.done = 0;
        }
        let mask = LINE_FRAMES - 1;
        for (index, (frame, to)) in block
            .as_chunks::<CHANNELS>()
            .0
            .iter()
            .zip(out.as_chunks_mut::<CHANNELS>().0.iter_mut())
            .enumerate()
        {
            let at = (self.write + index) & mask;
            self.ring[at * CHANNELS..(at + 1) * CHANNELS].copy_from_slice(frame);
            let tap = |delay: usize| {
                let from = (at + LINE_FRAMES - delay) & mask;
                [self.ring[from * CHANNELS], self.ring[from * CHANNELS + 1]]
            };
            let old = tap(self.delay);
            *to = match self.fading_to {
                None => old,
                Some(target) => {
                    let new = tap(target);
                    #[expect(clippy::cast_precision_loss, reason = "at most 960")]
                    let t = (self.done + index + 1) as f32 / FADE_FRAMES as f32;
                    [old[0] * (1.0 - t) + new[0] * t, old[1] * (1.0 - t) + new[1] * t]
                }
            };
        }
        self.write = (self.write + BLOCK_FRAMES) & mask;
        if let Some(target) = self.fading_to {
            self.done += BLOCK_FRAMES;
            if self.done >= FADE_FRAMES {
                self.delay = target;
                self.fading_to = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_alloc::assert_no_alloc;

    /// A block with one stereo impulse at `frame` (0.5 left, -0.25 right).
    fn impulse_block(frame: Option<usize>) -> Vec<f32> {
        let mut block = vec![0.0; BLOCK_FRAMES * CHANNELS];
        if let Some(frame) = frame {
            block[frame * 2] = 0.5;
            block[frame * 2 + 1] = -0.25;
        }
        block
    }

    /// Runs `blocks` blocks and returns the frame numbers (from the start) with sound.
    fn sound_at(
        line: &mut DelayLine,
        first_block: usize,
        blocks: usize,
        impulse_at: Option<(usize, usize)>,
    ) -> Vec<usize> {
        let mut found = Vec::new();
        let mut out = vec![0.0; BLOCK_FRAMES * CHANNELS];
        for block in first_block..first_block + blocks {
            let input = match impulse_at {
                Some((at, frame)) if at == block => impulse_block(Some(frame)),
                _ => impulse_block(None),
            };
            line.process(&input, &mut out);
            for (frame, pair) in out.as_chunks::<2>().0.iter().enumerate() {
                if pair[0] != 0.0 || pair[1] != 0.0 {
                    found.push(block * BLOCK_FRAMES + frame);
                }
            }
        }
        found
    }

    #[test]
    fn an_empty_line_passes_the_block_through_and_ignores_set() {
        let mut line = DelayLine::empty();
        line.set(1000);
        assert_eq!(sound_at(&mut line, 0, 4, Some((1, 7))), [BLOCK_FRAMES + 7]);
        assert!(!line.can_delay());
        assert_eq!(line.current(), 0);
    }

    #[test]
    fn a_line_delays_by_its_frames_exactly() {
        for delay in [0, 1, 479, 480, 481, 9_600, 40_000, MAX_DELAY_FRAMES] {
            let mut line = DelayLine::new(delay);
            assert_eq!(
                sound_at(&mut line, 0, 150, Some((2, 100))),
                [2 * BLOCK_FRAMES + 100 + delay]
            );
        }
        // More than the ring holds is cut to what it holds.
        let mut line = DelayLine::new(usize::MAX);
        assert_eq!(line.current(), MAX_DELAY_FRAMES);
        line.set(usize::MAX);
        assert_eq!(sound_at(&mut line, 0, 150, Some((0, 0))), [MAX_DELAY_FRAMES]);
    }

    #[test]
    fn a_change_crossfades_over_two_blocks_and_runs_to_the_newest_value() {
        let mut line = DelayLine::new(0);
        // A steady signal shows the crossfade as a ramp between the two taps.
        let mut out = vec![0.0; BLOCK_FRAMES * CHANNELS];
        let ones = vec![1.0; BLOCK_FRAMES * CHANNELS];
        for _ in 0..40 {
            line.process(&ones, &mut out);
        }
        line.set(240);
        for _ in 0..4 {
            line.process(&ones, &mut out);
            assert!(out.iter().all(|sample| (sample - 1.0).abs() < 1e-6));
        }
        assert_eq!(line.current(), 240);
        // 20 changes in a row, one per block: the line ends at the last.
        for step in 0..20_usize {
            line.set(1_000 + step * 37);
            line.process(&ones, &mut out);
        }
        let last = 1_000 + 19 * 37;
        let mut found = Vec::new();
        for block in 0..8 {
            let input = if block == 0 {
                impulse_block(Some(10))
            } else {
                impulse_block(None)
            };
            line.process(&input, &mut out);
            found.push(out.iter().any(|sample| *sample != 0.0));
        }
        assert_eq!(line.current(), last);
        assert!(!found.iter().all(|sound| !sound), "the impulse is heard after the runs");
        let mut check = DelayLine::new(last);
        assert_eq!(sound_at(&mut check, 0, 8, Some((0, 10))), [10 + last]);
    }

    #[test]
    fn an_impulse_that_comes_during_the_last_change_ends_at_the_newest_tap() {
        let mut line = DelayLine::new(0);
        line.set(500);
        line.set(700);
        line.set(900);
        // The first crossfade (0 to 500 or 900) runs two blocks, then the tap is the newest.
        sound_at(&mut line, 0, 4, None);
        assert_eq!(line.current(), 900);
        assert_eq!(sound_at(&mut line, 4, 6, Some((4, 5))), [4 * BLOCK_FRAMES + 5 + 900]);
    }

    #[test]
    fn changing_and_running_allocate_nothing() {
        let mut line = DelayLine::new(100);
        let input = impulse_block(Some(3));
        let mut out = vec![0.0; BLOCK_FRAMES * CHANNELS];
        assert_no_alloc(|| {
            for step in 0..200_usize {
                if step % 3 == 0 {
                    line.set(step * 211 % 20_000);
                }
                line.process(&input, &mut out);
            }
        });
    }
}
