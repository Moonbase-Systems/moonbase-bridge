//! The sound of a video decode, between the thread that reads the pipe and the thread that plays.
//!
//! Positions are counted in frames of sound from the start of the run, the time line the picture
//! uses too: frame `n` of the picture and sound frame `n·48000/fps` are the same moment.

use std::collections::VecDeque;

/// Sound frames a second.
pub(crate) const SAMPLE_RATE: u32 = 48_000;
/// Frames in a packet: 10 ms.
pub(crate) const PACKET_FRAMES: usize = 480;
/// The queue holds this much sound at most, in frames: 20 s. What is older goes first.
pub(crate) const LIMIT_FRAMES: u64 = 20 * SAMPLE_RATE as u64;

/// Nanoseconds from the start of a run to the sound frame `frames`.
pub(crate) fn nanos_of(frames: u64) -> u64 {
    u64::try_from(u128::from(frames) * 1_000_000_000 / u128::from(SAMPLE_RATE)).unwrap_or(u64::MAX)
}

/// The sound frame that starts at `nanos` from the start of a run.
pub(crate) fn frames_at(nanos: u64) -> u64 {
    u64::try_from(u128::from(nanos) * u128::from(SAMPLE_RATE) / 1_000_000_000).unwrap_or(u64::MAX)
}

/// Sound that arrived and is not played yet. The reader pushes, the sound thread takes the packet
/// that is due.
///
/// Nobody waits for anybody. A packet whose sound has not arrived is silence, and sound that
/// arrives for a time that was played already is dropped.
#[derive(Debug)]
pub(crate) struct SoundQueue {
    channels: usize,
    samples: VecDeque<f32>,
    /// The position of the first frame in `samples`. Without frames: the position after the last
    /// one that was taken, below which nothing is kept.
    front: u64,
    /// The position after the newest frame that arrived.
    end: u64,
    limit: u64,
}

impl SoundQueue {
    pub(crate) fn new(channels: u16) -> Self {
        Self::with_limit(channels, LIMIT_FRAMES)
    }

    pub(crate) fn with_limit(channels: u16, limit: u64) -> Self {
        Self {
            channels: usize::from(channels).max(1),
            samples: VecDeque::new(),
            front: 0,
            end: 0,
            limit,
        }
    }

    /// Adds the next chunk of the stream: little endian `f32`, interleaved. A half frame at the
    /// end is ignored.
    pub(crate) fn push(&mut self, bytes: &[u8]) {
        let frame_bytes = self.channels * 4;
        let frames = (bytes.len() / frame_bytes) as u64;
        let start = self.end;
        self.end += frames;
        // Sound for a time that was taken already is of no use.
        let stale = self.front.saturating_sub(start).min(frames);
        let skip = usize::try_from(stale).unwrap_or(usize::MAX) * frame_bytes;
        self.samples.extend(
            bytes[skip..bytes.len() / frame_bytes * frame_bytes]
                .as_chunks::<4>()
                .0
                .iter()
                .map(|raw| f32::from_le_bytes(*raw)),
        );
        if self.samples.is_empty() {
            return;
        }
        let held = (self.samples.len() / self.channels) as u64;
        if held > self.limit {
            let excess = held - self.limit;
            self.samples
                .drain(..usize::try_from(excess).unwrap_or(usize::MAX) * self.channels);
            self.front += excess;
        }
    }

    /// The frames `pos..pos + frames` into `out`, silence where the sound has not arrived, and
    /// everything before `pos + frames` is gone. Returns the frames that were sound.
    pub(crate) fn take(&mut self, pos: u64, frames: usize, out: &mut [f32]) -> usize {
        let wanted = frames * self.channels;
        out[..wanted].fill(0.0);
        // What lies before the packet was too late for its time.
        let held = (self.samples.len() / self.channels) as u64;
        let old = pos.saturating_sub(self.front).min(held);
        self.samples
            .drain(..usize::try_from(old).unwrap_or(usize::MAX) * self.channels);
        self.front += old;
        self.front = self.front.max(pos);
        // A gap before the first frame that is here stays silence.
        let lead = usize::try_from((self.front - pos).min(frames as u64)).unwrap_or(frames);
        let held = self.samples.len() / self.channels;
        let real = (frames - lead).min(held);
        for (slot, sample) in out[lead * self.channels..(lead + real) * self.channels]
            .iter_mut()
            .zip(self.samples.drain(..real * self.channels))
        {
            *slot = sample;
        }
        // The frames that are left start where the ones taken ended. With none left, nothing
        // older than the end of this packet is kept either.
        self.front += real as u64;
        if self.samples.is_empty() {
            self.front = self.front.max(pos + frames as u64);
        }
        real
    }

    /// The position after the newest frame that arrived.
    pub(crate) const fn end(&self) -> u64 {
        self.end
    }

    /// Frames of sound that are here for `pos` and after.
    pub(crate) fn ahead_of(&self, pos: u64) -> u64 {
        self.end.saturating_sub(pos.max(self.front))
    }
}

#[cfg(test)]
#[expect(
    clippy::float_cmp,
    clippy::cast_precision_loss,
    reason = "the values are small whole numbers that f32 holds exactly"
)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    /// Mono sound where each frame's value is its position.
    fn ramp(from: u64, frames: u64) -> Vec<u8> {
        (from..from + frames).flat_map(|at| (at as f32).to_le_bytes()).collect()
    }

    fn take(queue: &mut SoundQueue, pos: u64, frames: usize) -> (Vec<f32>, usize) {
        let mut out = vec![9.0; frames];
        let real = queue.take(pos, frames, &mut out);
        (out, real)
    }

    #[test]
    fn packets_come_out_in_order_whatever_the_chunks_are() {
        let mut queue = SoundQueue::new(1);
        queue.push(&ramp(0, 7));
        queue.push(&ramp(7, 5));
        assert_eq!(take(&mut queue, 0, 4), (vec![0.0, 1.0, 2.0, 3.0], 4));
        queue.push(&ramp(12, 4));
        assert_eq!(take(&mut queue, 4, 8), ((4..12).map(|at| at as f32).collect(), 8));
        assert_eq!(queue.end(), 16);
        assert_eq!(queue.ahead_of(12), 4);
    }

    #[test]
    fn missing_sound_is_silence_and_late_sound_is_dropped() {
        let mut queue = SoundQueue::new(1);
        queue.push(&ramp(0, 3));
        // Frames 3 and 4 have not arrived when their packet is due.
        assert_eq!(take(&mut queue, 0, 5), (vec![0.0, 1.0, 2.0, 0.0, 0.0], 3));
        // They arrive now, with the next ones: what is past is dropped.
        queue.push(&ramp(3, 6));
        assert_eq!(take(&mut queue, 5, 4), (vec![5.0, 6.0, 7.0, 8.0], 4));
        assert_eq!(queue.end(), 9);
    }

    #[test]
    fn a_gap_before_the_first_frame_stays_silence() {
        let mut queue = SoundQueue::new(1);
        // The first packet is due while only a later part is here: the front was cut by the limit.
        let mut small = SoundQueue::with_limit(1, 4);
        small.push(&ramp(0, 10));
        assert_eq!(
            take(&mut small, 0, 8),
            (vec![0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 6.0, 7.0], 2)
        );
        queue.push(&ramp(0, 2));
        assert_eq!(take(&mut queue, 0, 2).1, 2);
    }

    #[test]
    fn the_queue_never_holds_more_than_its_limit() {
        let mut queue = SoundQueue::with_limit(2, 100);
        for chunk in 0..50 {
            queue.push(&[0_u8; 20 * 8]);
            assert!(queue.samples.len() / 2 <= 100, "after chunk {chunk}");
        }
        assert_eq!(queue.end(), 1000);
        // The oldest went: what is left is the newest 100 frames.
        assert_eq!(queue.ahead_of(0), 100);
        assert_eq!(queue.front, 900);
    }

    #[test]
    fn stereo_frames_stay_together() {
        let mut queue = SoundQueue::new(2);
        let bytes: Vec<u8> = [1.0_f32, -1.0, 2.0, -2.0, 3.0, -3.0]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect();
        // A half frame at the end of a chunk is ignored.
        queue.push(&[&bytes[..], &[1, 2][..]].concat());
        let mut out = [0.0; 8];
        assert_eq!(queue.take(0, 4, &mut out), 3);
        assert_eq!(out, [1.0, -1.0, 2.0, -2.0, 3.0, -3.0, 0.0, 0.0]);
    }

    #[test]
    fn positions_and_times_convert_both_ways() {
        assert_eq!(nanos_of(48_000), 1_000_000_000);
        assert_eq!(nanos_of(PACKET_FRAMES as u64), 10_000_000);
        // Frame 3 of 25 fps starts at 120 ms, which is sound frame 5760.
        assert_eq!(frames_at(120_000_000), 5760);
        assert_eq!(nanos_of(frames_at(40_000_000 * 7)), 40_000_000 * 7);
    }

    #[test]
    fn a_packet_before_the_first_frame_that_is_here_leaves_it_alone() {
        let mut queue = SoundQueue::new(1);
        queue.push(&ramp(0, 20));
        // Take the first ten, then ask for a packet that lies wholly before what remains: the
        // time stamps the caller gives are ahead of the sound that is here.
        assert_eq!(take(&mut queue, 0, 10).1, 10);
        let mut small = SoundQueue::with_limit(1, 4);
        small.push(&ramp(0, 10));
        // Positions 6 to 9 are here; a packet for 0..4 is silence and does not eat them.
        assert_eq!(take(&mut small, 0, 4), (vec![0.0; 4], 0));
        assert_eq!(take(&mut small, 4, 6), (vec![0.0, 0.0, 6.0, 7.0, 8.0, 9.0], 4));
    }

    #[test]
    fn a_queue_that_ran_dry_and_takes_a_longer_packet_than_it_has() {
        let mut queue = SoundQueue::new(1);
        assert_eq!(take(&mut queue, 0, 3), (vec![0.0, 0.0, 0.0], 0));
        // The three frames are past: sound for them is dropped, the rest plays.
        queue.push(&ramp(0, 5));
        assert_eq!(take(&mut queue, 3, 2), (vec![3.0, 4.0], 2));
    }
}
