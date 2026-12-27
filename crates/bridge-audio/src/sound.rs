//! The sound of single mixer channels, for a director plugin (`docs/director-plugins.md`,
//! "Microphone sound").
//!
//! The mixer thread copies each heard channel, mono, after its fader and mute, into a lock-free
//! queue. The control thread empties the queue into a history of the last 5 seconds per channel,
//! and a request reads from there. The mixer thread takes no lock and waits for nobody: with a
//! full queue it drops the block, and the gap shows in the sample indices.
//!
//! A sample index counts from the start of the mixer, on the mixer's own block clock, so the same
//! index of two channels is the same moment of the mix.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bridge_project::ChannelId;

use crate::block::{BLOCK_FRAMES, SAMPLE_RATE};
use crate::decimate::{HALF_TAPS, decimate_by_3};

/// Most channels heard at once.
pub const MAX_HEARD_CHANNELS: usize = 8;
/// Blocks the history of a channel holds: 5 seconds.
const HISTORY_BLOCKS: usize = 500;
const HISTORY_BLOCKS_U64: u64 = HISTORY_BLOCKS as u64;
/// Blocks that may wait between the mixer and the control thread: 1 second of every channel.
pub(crate) const QUEUE_BLOCKS: usize = 100 * MAX_HEARD_CHANNELS;
const BLOCK: u64 = BLOCK_FRAMES as u64;

/// The rate the samples are read at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoundRate {
    /// 16 000 Hz, low-passed.
    Hz16000,
    /// 48 000 Hz, the mixer's own.
    Hz48000,
}

impl SoundRate {
    /// Samples a second.
    #[must_use]
    pub const fn hz(self) -> u32 {
        match self {
            Self::Hz16000 => 16_000,
            Self::Hz48000 => SAMPLE_RATE,
        }
    }

    /// Samples of the mixer per sample of this rate.
    const fn factor(self) -> u64 {
        match self {
            Self::Hz16000 => 3,
            Self::Hz48000 => 1,
        }
    }
}

/// What a read finds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoundChunk {
    /// Index of the first sample.
    pub first: u64,
    /// Index to read from next.
    pub next: u64,
    /// Mono samples without a gap. Empty when there is nothing at or after the asked index.
    pub samples: Vec<i16>,
}

/// One block of one heard channel, from the mixer thread.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SoundBlock {
    /// Which hearing of which channel, never reused.
    pub(crate) tap: u32,
    /// Number of the mixer's block.
    pub(crate) number: u64,
    pub(crate) samples: [i16; BLOCK_FRAMES],
}

/// The last blocks of one channel. A block sits at `number % HISTORY_BLOCKS`, so a block that was
/// never written stays a hole.
struct History {
    numbers: Box<[u64]>,
    samples: Box<[i16]>,
    newest: u64,
}

impl History {
    fn new(first: u64) -> Self {
        Self {
            numbers: vec![u64::MAX; HISTORY_BLOCKS].into_boxed_slice(),
            samples: vec![0; HISTORY_BLOCKS * BLOCK_FRAMES].into_boxed_slice(),
            newest: first,
        }
    }

    const fn slot(number: u64) -> usize {
        (number % HISTORY_BLOCKS_U64) as usize
    }

    fn push(&mut self, number: u64, samples: &[i16; BLOCK_FRAMES]) {
        let slot = Self::slot(number);
        self.numbers[slot] = number;
        self.samples[slot * BLOCK_FRAMES..][..BLOCK_FRAMES].copy_from_slice(samples);
        self.newest = self.newest.max(number);
    }

    fn block(&self, number: u64) -> Option<&[i16]> {
        let slot = Self::slot(number);
        let held = number <= self.newest && self.newest - number < HISTORY_BLOCKS_U64 && self.numbers[slot] == number;
        held.then(|| &self.samples[slot * BLOCK_FRAMES..][..BLOCK_FRAMES])
    }

    /// The mixer's sample `at`, 0 where nothing is held.
    fn sample(&self, at: u64) -> i16 {
        self.block(at / BLOCK).map_or(0, |block| block[(at % BLOCK) as usize])
    }

    /// The index after the newest sample that can be read at `rate`. The low pass needs
    /// [`HALF_TAPS`] samples after a moment, so at 16 kHz the newest 1.25 ms wait.
    fn end(&self, rate: SoundRate) -> u64 {
        let end = (self.newest + 1) * BLOCK;
        match rate {
            SoundRate::Hz16000 => end.saturating_sub(HALF_TAPS as u64).div_ceil(3),
            SoundRate::Hz48000 => end,
        }
    }

    /// The samples of the first run without a gap at or after `from`, as the mixer's samples with
    /// what the low pass needs around them. `(first, count, samples)`, the first two at `rate`.
    fn run(&self, from: Option<u64>, rate: SoundRate) -> Option<(u64, u64, Vec<i16>)> {
        let factor = rate.factor();
        let block_len = BLOCK / factor;
        let end = self.end(rate);
        let latest = end.saturating_sub(u64::from(rate.hz()) / 10);
        let from = match from {
            None => latest,
            // More than a second ahead of what exists: the count started again.
            Some(from) if from > end + u64::from(rate.hz()) => latest,
            Some(from) => from,
        };
        let oldest = (self.newest + 1).saturating_sub(HISTORY_BLOCKS_U64);
        let start = (oldest.max(from / block_len)..=self.newest).find(|&number| self.block(number).is_some())?;
        let stop = (start..=self.newest + 1)
            .find(|&number| self.block(number).is_none())
            .unwrap_or(self.newest + 1);
        let first = from.max(start * block_len);
        // A run that reaches the newest block waits for the low pass; one before a gap does not.
        let last = if stop > self.newest { end } else { stop * block_len };
        let count = last.checked_sub(first).filter(|&count| count > 0)?;
        let margin = if factor == 1 { 0 } else { HALF_TAPS as u64 };
        let lead = first * factor;
        let length = (count - 1) * factor + 1 + 2 * margin;
        let samples = (0..length)
            .map(|at| (lead + at).checked_sub(margin).map_or(0, |at| self.sample(at)))
            .collect();
        Some((first, count, samples))
    }
}

#[derive(Default)]
struct Shared {
    wanted: Vec<ChannelId>,
    histories: HashMap<ChannelId, History>,
}

/// The heard channels of one mixer. Clones share them.
#[derive(Clone, Default)]
pub struct ChannelSound {
    shared: Arc<Mutex<Shared>>,
}

impl std::fmt::Debug for ChannelSound {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("ChannelSound").finish_non_exhaustive()
    }
}

impl ChannelSound {
    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Hears `channels` from now on, and no others: at most [`MAX_HEARD_CHANNELS`]. Without any,
    /// the mixer copies nothing and no history is kept.
    pub fn hear(&self, channels: &[ChannelId]) {
        let mut wanted: Vec<ChannelId> = Vec::new();
        for channel in channels {
            if wanted.len() < MAX_HEARD_CHANNELS && !wanted.contains(channel) {
                wanted.push(channel.clone());
            }
        }
        self.lock().wanted = wanted;
    }

    /// The channels of the last [`Self::hear`].
    pub(crate) fn wanted(&self) -> Vec<ChannelId> {
        self.lock().wanted.clone()
    }

    /// Forgets the histories of every channel but `heard`.
    pub(crate) fn keep(&self, heard: &[(ChannelId, u32)]) {
        self.lock()
            .histories
            .retain(|channel, _| heard.iter().any(|(kept, _)| kept == channel));
    }

    /// Takes what the mixer queued. `heard` says which channel a tap is; a block of another is
    /// dropped.
    pub(crate) fn take(&self, queue: &mut rtrb::Consumer<SoundBlock>, heard: &[(ChannelId, u32)]) {
        if queue.is_empty() {
            return;
        }
        let mut shared = self.lock();
        while let Ok(block) = queue.pop() {
            if let Some((channel, _)) = heard.iter().find(|(_, tap)| *tap == block.tap) {
                shared
                    .histories
                    .entry(channel.clone())
                    .or_insert_with(|| History::new(block.number))
                    .push(block.number, &block.samples);
            }
        }
    }

    /// The samples of `channel` from index `from`, at `rate`, up to the newest or the next gap.
    /// Without `from`, the newest 100 ms. A `from` older than the history gets what is left; one
    /// more than a second ahead of the newest sample gets the newest 100 ms, with a `first` below
    /// it.
    #[must_use]
    pub fn read(&self, channel: &ChannelId, from: Option<u64>, rate: SoundRate) -> SoundChunk {
        let empty = |next: u64| SoundChunk {
            first: next,
            next,
            samples: Vec::new(),
        };
        // Copied out, so the low pass holds no lock.
        let found = {
            let shared = self.lock();
            let Some(history) = shared.histories.get(channel) else {
                return empty(from.unwrap_or(0));
            };
            history
                .run(from, rate)
                .ok_or_else(|| from.unwrap_or_else(|| history.end(rate)))
        };
        match found {
            Ok((first, count, samples)) => SoundChunk {
                first,
                next: first + count,
                samples: match rate {
                    SoundRate::Hz16000 => decimate_by_3(&samples),
                    SoundRate::Hz48000 => samples,
                },
            },
            Err(next) => empty(next),
        }
    }
}

/// A sample of the mix as 16 bit, the way a WAV file is read: 1.0 is 32768, and what does not fit
/// is clipped.
pub(crate) fn pcm16(sample: f32) -> i16 {
    #[expect(clippy::cast_possible_truncation, reason = "clamped to the range of i16")]
    let value = (sample * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16;
    if sample.is_nan() { 0 } else { value }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: SoundRate = SoundRate::Hz48000;

    fn channel() -> ChannelId {
        ChannelId::from("mic")
    }

    /// A block whose every sample is its number.
    fn block(number: u64) -> [i16; BLOCK_FRAMES] {
        [i16::try_from(number % 30_000).expect("small"); BLOCK_FRAMES]
    }

    fn sound(numbers: impl IntoIterator<Item = u64>) -> ChannelSound {
        let sound = ChannelSound::default();
        let mut shared = sound.lock();
        for number in numbers {
            shared
                .histories
                .entry(channel())
                .or_insert_with(|| History::new(number))
                .push(number, &block(number));
        }
        drop(shared);
        sound
    }

    #[test]
    fn without_from_the_newest_100_ms() {
        let chunk = sound(0..50).read(&channel(), None, RATE);
        assert_eq!((chunk.first, chunk.next), (50 * 480 - 4_800, 50 * 480));
        assert_eq!(chunk.samples.len(), 4_800);
        assert_eq!((chunk.samples[0], chunk.samples[4_799]), (40, 49));
    }

    #[test]
    fn a_wrapped_history_keeps_5_seconds_and_from_before_it_gets_what_is_left() {
        let chunk = sound(0..1_234).read(&channel(), Some(0), RATE);
        assert_eq!((chunk.first, chunk.next), (734 * 480, 1_234 * 480));
        assert_eq!(chunk.samples.len(), 500 * 480);
        assert_eq!((chunk.samples[0], chunk.samples[500 * 480 - 1]), (734, 1_233));
    }

    #[test]
    fn reads_follow_each_other_without_a_gap() {
        let first = sound(0..10).read(&channel(), Some(100), RATE);
        assert_eq!((first.first, first.next), (100, 4_800));
        let next = sound(0..12).read(&channel(), Some(first.next), RATE);
        assert_eq!((next.first, next.next), (4_800, 12 * 480));
        assert_eq!(next.samples[0], 10);
    }

    #[test]
    fn a_gap_ends_a_read_and_the_next_one_starts_after_it() {
        let sound = sound((0..5).chain(8..10));
        let before = sound.read(&channel(), Some(0), RATE);
        assert_eq!((before.first, before.next), (0, 5 * 480));
        let after = sound.read(&channel(), Some(before.next), RATE);
        assert_eq!(
            (after.first, after.next),
            (8 * 480, 10 * 480),
            "the index shows the gap"
        );
        assert_eq!(after.samples[0], 8);
    }

    #[test]
    fn nothing_new_is_empty_and_keeps_the_index() {
        let sound = sound(0..10);
        for from in [4_800, 4_800 + 480, 4_800 + 48_000] {
            let chunk = sound.read(&channel(), Some(from), RATE);
            assert_eq!((chunk.next, chunk.samples.len()), (from, 0), "{from}");
        }
    }

    #[test]
    fn a_from_far_in_the_future_means_the_count_started_again() {
        let from = 10 * 480 + 48_000 + 1;
        let chunk = sound(0..10).read(&channel(), Some(from), RATE);
        assert!(chunk.first < from);
        assert_eq!((chunk.first, chunk.next), (0, 4_800));
    }

    #[test]
    fn a_channel_that_is_not_heard_has_nothing() {
        let sound = ChannelSound::default();
        assert_eq!(sound.read(&channel(), None, RATE).next, 0);
        assert_eq!(sound.read(&channel(), Some(7), RATE).next, 7);
    }

    #[test]
    fn at_16_khz_the_newest_samples_wait_for_the_low_pass_and_indices_go_on() {
        let rate = SoundRate::Hz16000;
        let first = sound(0..10).read(&channel(), Some(0), rate);
        // 10 blocks are 4800 samples at 48 kHz; the last 60 wait.
        assert_eq!((first.first, first.next), (0, 1_580));
        assert_eq!(first.samples.len(), 1_580);
        let next = sound(0..20).read(&channel(), Some(first.next), rate);
        assert_eq!((next.first, next.next), (1_580, 3_180));
        // Sample 100 at 16 kHz is the moment of sample 300 at 48 kHz: still in block 0.
        assert_eq!(first.samples[100], 0);
        assert_eq!(first.samples[1_500], 9);
    }

    #[test]
    fn at_16_khz_a_run_before_a_gap_is_read_to_its_end() {
        let chunk = sound((0..5).chain(8..10)).read(&channel(), Some(0), SoundRate::Hz16000);
        assert_eq!(chunk.next, 5 * 160);
    }

    #[test]
    fn hear_keeps_at_most_eight_different_channels() {
        let sound = ChannelSound::default();
        let many: Vec<ChannelId> = (0..12).map(|n| ChannelId::from(format!("c{n}").as_str())).collect();
        sound.hear(&many);
        assert_eq!(sound.wanted().len(), MAX_HEARD_CHANNELS);
        sound.hear(&[channel(), channel()]);
        assert_eq!(sound.wanted(), [channel()]);
    }

    #[test]
    fn samples_are_16_bit_as_a_wav_file_is_read() {
        assert_eq!(pcm16(0.5), 16_384);
        assert_eq!(pcm16(-1.0), -32_768);
        assert_eq!(pcm16(1.5), 32_767);
        assert_eq!(pcm16(f32::NAN), 0);
    }
}
