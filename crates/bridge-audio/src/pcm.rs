//! The program mix on its way to the encoder (D12, D13).
//!
//! The mixer writes 48 kHz stereo `f32` into one ring. Step E's frame writer reads it on its own
//! tick, a few milliseconds per frame, and never waits for the mixer: an empty bus is silence and
//! an overfull one drops its oldest samples. While nobody reads, the control thread keeps only the
//! newest 100 ms, so the ring never fills up.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bridge_project::Rate;

use crate::block::{CHANNELS, SAMPLE_RATE};
use crate::drift::RESAMPLER_DELAY_FRAMES;

/// Capacity of the bus: 1 s.
pub const PCM_CAPACITY_FRAMES: usize = 48_000;
/// What the bus keeps while nobody reads: 100 ms.
pub const IDLE_KEEP_FRAMES: usize = 4_800;
/// Frames from a sample's capture to the bus without effects: the capture ring at its target
/// reserve (30 ms) and the resampler.
pub(crate) const BASE_LATENCY_FRAMES: usize = 1_440 + RESAMPLER_DELAY_FRAMES;
/// The reserve the frame writer starts with and never goes below: 40 ms, four blocks. It covers
/// a mixer that wakes late; an underrun is a whole tick of silence. The picture follows the sound
/// (step K), so the reserve costs stream latency only, not sync.
pub const PROGRAM_RESERVE_FRAMES: usize = 1_920;
/// How much more than the expected level the bus may hold before the oldest are dropped: two
/// blocks.
const TRIM_MARGIN_FRAMES: usize = 960;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Frames to nanoseconds at 48 kHz.
fn frames_ns(frames: u64) -> u64 {
    u64::try_from(u128::from(frames) * 1_000_000_000 / u128::from(SAMPLE_RATE)).unwrap_or(u64::MAX)
}

/// Frame `n` of the bus is `anchor_ns + frames_ns(n)` on the media clock when it enters the bus,
/// and was captured `latency_frames` earlier. Frames count from the birth of the bus.
///
/// Ordering: the mixer thread writes `written` and `anchor_ns`, the thread that holds the
/// subscription writes `consumed`, and the mixer thread sets `latency_frames`. `anchor_ns` is
/// stored with `Release` after the samples are in the ring and read with `Acquire`, so a reader
/// that sees an anchor also sees the frames it describes. `consumed` has one writer at a time (the
/// reader, or the control thread while nobody subscribes, handed over through the `parked` mutex),
/// so it needs no ordering of its own. The three values are not changed together: the anchor stays
/// the same from block to block, and `latency_frames` is a delay on its own.
#[derive(Debug)]
struct PcmShared {
    /// The mixer's end while no mixer runs.
    producer: Mutex<Option<rtrb::Producer<f32>>>,
    /// The reader's end while nobody subscribes.
    parked: Mutex<Option<rtrb::Consumer<f32>>>,
    mixer_running: AtomicBool,
    /// Frames written to the ring so far.
    written: AtomicU64,
    /// Frames taken out of the ring so far: read, skipped or trimmed.
    consumed: AtomicU64,
    /// Media clock time of frame 0 when it entered the bus. `0` before the first push.
    anchor_ns: AtomicU64,
    /// Frames between a sample's capture and the bus: the age in the capture ring and the
    /// resampler, and later the effects.
    latency_frames: AtomicU64,
}

/// The ring between the mixer and the encoder. Clones are the same bus.
#[derive(Debug, Clone)]
pub struct PcmBus {
    shared: Arc<PcmShared>,
}

impl Default for PcmBus {
    fn default() -> Self {
        Self::new()
    }
}

impl PcmBus {
    /// An empty bus.
    pub fn new() -> Self {
        let (producer, consumer) = rtrb::RingBuffer::new(PCM_CAPACITY_FRAMES * CHANNELS);
        Self {
            shared: Arc::new(PcmShared {
                producer: Mutex::new(Some(producer)),
                parked: Mutex::new(Some(consumer)),
                mixer_running: AtomicBool::new(false),
                written: AtomicU64::new(0),
                consumed: AtomicU64::new(0),
                anchor_ns: AtomicU64::new(0),
                latency_frames: AtomicU64::new(BASE_LATENCY_FRAMES as u64),
            }),
        }
    }

    /// Step E's writer, at stream start. `None` while another subscription is alive. Skips the
    /// oldest samples down to `reserve_frames + tick_frames`.
    pub fn subscribe(&self, reserve_frames: usize, tick_frames: usize) -> Option<PcmSubscription> {
        let mut consumer = lock(&self.shared.parked).take()?;
        skip_down_to(&mut consumer, &self.shared, reserve_frames + tick_frames);
        Some(PcmSubscription {
            consumer: Some(consumer),
            shared: Arc::clone(&self.shared),
            reserve: reserve_frames,
            owed: 0,
            filled: 0,
            dropped: 0,
        })
    }

    /// Whether a mixer is writing. When it is gone every tick of the writer is silence.
    pub fn mixer_running(&self) -> bool {
        self.shared.mixer_running.load(Ordering::Relaxed)
    }

    /// The mixer's end, once at a time. It comes back when the producer is dropped.
    pub(crate) fn take_producer(&self) -> Option<PcmProducer> {
        let producer = lock(&self.shared.producer).take()?;
        self.shared.mixer_running.store(true, Ordering::Relaxed);
        Some(PcmProducer {
            producer: Some(producer),
            shared: Arc::clone(&self.shared),
        })
    }

    /// Control thread: while nobody reads, keeps only the newest [`IDLE_KEEP_FRAMES`].
    pub(crate) fn trim_idle(&self) {
        if let Some(consumer) = lock(&self.shared.parked).as_mut() {
            skip_down_to(consumer, &self.shared, IDLE_KEEP_FRAMES);
        }
    }
}

/// Drops the oldest frames until `keep` are left. Returns how many went.
fn skip_down_to(consumer: &mut rtrb::Consumer<f32>, shared: &PcmShared, keep: usize) -> usize {
    let frames = consumer.slots() / CHANNELS;
    let skip = frames.saturating_sub(keep);
    if skip > 0
        && let Ok(chunk) = consumer.read_chunk(skip * CHANNELS)
    {
        chunk.commit_all();
        shared.consumed.fetch_add(skip as u64, Ordering::Relaxed);
    }
    skip
}

/// The mixer's end of the bus.
#[derive(Debug)]
pub(crate) struct PcmProducer {
    producer: Option<rtrb::Producer<f32>>,
    shared: Arc<PcmShared>,
}

impl PcmProducer {
    /// Writes one block of interleaved stereo that ends at `block_end_ns` on the media clock.
    /// Returns the frames that did not fit. Real time: no allocation, lock or log.
    pub(crate) fn push(&mut self, block: &[f32], block_end_ns: u64) -> usize {
        let Some(producer) = self.producer.as_mut() else {
            return block.len() / CHANNELS;
        };
        let frames = block.len() / CHANNELS;
        let fits = (producer.slots() / CHANNELS).min(frames);
        let _ = producer.push_partial_slice(&block[..fits * CHANNELS]);
        if fits > 0 {
            // What did not fit is the end of the block, so the written part ends earlier.
            let end = block_end_ns.saturating_sub(frames_ns((frames - fits) as u64));
            let written = self.shared.written.load(Ordering::Relaxed) + fits as u64;
            self.shared.written.store(written, Ordering::Relaxed);
            // After a gap (a skipped block, a restarted mixer, a full ring) the anchor describes
            // the frames written after it. Frames written before it, and not yet read, are
            // reported late by the gap.
            let anchor = end.saturating_sub(frames_ns(written)).max(1);
            self.shared.anchor_ns.store(anchor, Ordering::Release);
        }
        frames - fits
    }
}

impl PcmProducer {
    /// Says how many frames a sample takes from its capture to the bus, for the frames pushed from
    /// now on. The mixer calls it when a graph is swapped in.
    pub(crate) fn set_latency_frames(&self, frames: usize) {
        self.shared.latency_frames.store(frames as u64, Ordering::Relaxed);
    }
}

impl Drop for PcmProducer {
    fn drop(&mut self) {
        self.shared.mixer_running.store(false, Ordering::Relaxed);
        *lock(&self.shared.producer) = self.producer.take();
    }
}

/// What one [`PcmSubscription::read`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PcmRead {
    /// Frames of silence the tick got because the bus was short.
    pub filled: usize,
    /// Frames thrown away because the bus held too much.
    pub dropped: usize,
}

/// The reader of the bus. Dropping it gives the bus back.
#[derive(Debug)]
pub struct PcmSubscription {
    consumer: Option<rtrb::Consumer<f32>>,
    shared: Arc<PcmShared>,
    reserve: usize,
    /// Frames of silence the next reads deliver before they read the bus: a delay of the sound
    /// that [`shift`](Self::shift) asked for.
    owed: usize,
    filled: u64,
    dropped: u64,
}

impl PcmSubscription {
    /// One writer tick: `out.len() / 2` frames of interleaved stereo. Never blocks.
    ///
    /// - With fewer frames than the tick needs, the whole tick is silence and nothing is read, so
    ///   the reserve builds up again.
    /// - With more than a tick plus the reserve plus two blocks, the oldest are skipped first.
    pub fn read(&mut self, out: &mut [f32]) -> PcmRead {
        self.read_late(out, 0)
    }

    /// [`read`](Self::read) for a tick that runs `late` frames after it was due. The mixer kept
    /// going meanwhile, so that much more waits here. It is not excess: the writer catches up and
    /// takes it, and dropping it would leave the stream without its reserve.
    pub fn read_late(&mut self, out: &mut [f32], late: usize) -> PcmRead {
        let frames = out.len() / CHANNELS;
        let dropped = self.trim(frames, late);
        let Some(consumer) = self.consumer.as_mut() else {
            out.fill(0.0);
            return PcmRead::default();
        };
        let owed = self.owed.min(frames);
        let available = consumer.slots() / CHANNELS;
        if available < frames - owed {
            out.fill(0.0);
            self.filled += frames as u64;
            return PcmRead {
                filled: frames,
                dropped,
            };
        }
        self.owed -= owed;
        out[..owed * CHANNELS].fill(0.0);
        let (first, second) = consumer.pop_partial_slice(&mut out[owed * CHANNELS..frames * CHANNELS]);
        debug_assert_eq!(first.len() + second.len(), (frames - owed) * CHANNELS);
        self.shared
            .consumed
            .fetch_add((frames - owed) as u64, Ordering::Relaxed);
        PcmRead { filled: 0, dropped }
    }

    /// Throws away what `read_late` would drop before a tick of `frames` that runs `late` frames
    /// late: the oldest frames above the tick, the reserve and two blocks. Returns how many went.
    /// The writer calls it first, then asks [`next_capture_ns`](Self::next_capture_ns), so that
    /// the time is that of the audio the tick sends.
    pub fn trim(&mut self, frames: usize, late: usize) -> usize {
        let Some(consumer) = self.consumer.as_mut() else {
            return 0;
        };
        let available = consumer.slots() / CHANNELS;
        let expected = frames.saturating_add(self.reserve).saturating_add(late);
        if available <= expected.saturating_add(TRIM_MARGIN_FRAMES) {
            return 0;
        }
        let dropped = skip_down_to(consumer, &self.shared, expected);
        self.dropped += dropped as u64;
        dropped
    }

    /// Whether a read of `frames` finds enough in the bus, or would be silence.
    pub fn can_fill(&self, frames: usize) -> bool {
        self.consumer
            .as_ref()
            .is_some_and(|consumer| consumer.slots() / CHANNELS + self.owed.min(frames) >= frames)
    }

    /// Moves the sound against the clock by `frames`, before the stream is live. Positive skips
    /// that much of the bus, so the sound is earlier; the reserve shrinks by it, not below
    /// [`PROGRAM_RESERVE_FRAMES`]. Negative owes that much silence, which the next reads deliver
    /// first, so the sound is later; the reserve grows by it. Counts nothing as filled or dropped.
    pub fn shift(&mut self, frames: i64) {
        let by = usize::try_from(frames.unsigned_abs()).unwrap_or(usize::MAX);
        if frames > 0 {
            let before = self.available_frames();
            self.skip(by);
            let skipped = before - self.available_frames();
            self.reserve = self.reserve.saturating_sub(skipped).max(PROGRAM_RESERVE_FRAMES);
        } else {
            self.owed = self.owed.saturating_add(by);
            self.reserve = self.reserve.saturating_add(by);
        }
    }

    /// Throws away the oldest `frames`, or all there are. Counts nothing: this is the audio of
    /// ticks the writer skipped together with their pictures.
    pub fn skip(&mut self, frames: usize) {
        if let Some(consumer) = self.consumer.as_mut() {
            let available = consumer.slots() / CHANNELS;
            skip_down_to(consumer, &self.shared, available.saturating_sub(frames));
        }
    }

    /// The media clock time at which the next frame a read returns was captured by its device,
    /// in nanoseconds. `None` until the mixer has pushed a block.
    pub fn next_capture_ns(&self) -> Option<u64> {
        let anchor = self.shared.anchor_ns.load(Ordering::Acquire);
        if anchor == 0 {
            return None;
        }
        let consumed = self.shared.consumed.load(Ordering::Relaxed);
        let latency = self.shared.latency_frames.load(Ordering::Relaxed);
        let behind = frames_ns(latency) + frames_ns(self.owed as u64);
        Some((anchor + frames_ns(consumed)).saturating_sub(behind))
    }

    /// Whether a mixer is writing to the bus this subscription reads.
    pub fn mixer_running(&self) -> bool {
        self.shared.mixer_running.load(Ordering::Relaxed)
    }

    /// Frames between a sample's capture and its entering the bus.
    pub fn latency_frames(&self) -> usize {
        usize::try_from(self.shared.latency_frames.load(Ordering::Relaxed)).unwrap_or(usize::MAX)
    }

    /// Frames in the bus now.
    pub fn available_frames(&self) -> usize {
        self.consumer.as_ref().map_or(0, |consumer| consumer.slots() / CHANNELS)
    }

    /// The reserve this subscription keeps.
    pub fn reserve_frames(&self) -> usize {
        self.reserve
    }

    /// Frames of silence given so far. Step E reports `filledMs` as this divided by 48.
    pub fn filled_frames(&self) -> u64 {
        self.filled
    }

    /// Frames thrown away so far.
    pub fn dropped_frames(&self) -> u64 {
        self.dropped
    }
}

impl Drop for PcmSubscription {
    fn drop(&mut self) {
        *lock(&self.shared.parked) = self.consumer.take();
    }
}

/// Audio frames of tick `tick` of a video at `rate`: `s(n + 1) - s(n)` with
/// `s(n) = floor(n * 48000 * den / num)` (D12). The sum over ticks never drifts from the clock.
pub fn samples_for_tick(rate: Rate, tick: u64) -> usize {
    let at = |n: u128| n * u128::from(SAMPLE_RATE) * u128::from(rate.den) / u128::from(rate.num);
    let tick = u128::from(tick);
    usize::try_from(at(tick + 1) - at(tick)).unwrap_or(usize::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rate(num: u32, den: u32) -> Rate {
        Rate { num, den }
    }

    #[test]
    fn samples_per_tick_add_up_exactly() {
        for tick in 0..100 {
            assert_eq!(samples_for_tick(rate(30, 1), tick), 1600);
            assert_eq!(samples_for_tick(rate(25, 1), tick), 1920);
        }
        let ntsc: Vec<usize> = (0..10_000)
            .map(|tick| samples_for_tick(rate(30_000, 1001), tick))
            .collect();
        assert_eq!(ntsc.iter().sum::<usize>(), 16_016_000);
        assert!(ntsc.iter().all(|frames| matches!(frames, 1601 | 1602)));
        let ntsc60: usize = (0..10_000).map(|tick| samples_for_tick(rate(60_000, 1001), tick)).sum();
        assert_eq!(ntsc60, 8_008_000);
    }

    #[test]
    fn the_program_reserve_is_four_blocks() {
        assert_eq!(PROGRAM_RESERVE_FRAMES, 1920);
    }

    /// A bus with its mixer end, filled with `frames` frames whose left sample is the frame index.
    fn filled_bus(frames: usize) -> (PcmBus, PcmProducer) {
        let bus = PcmBus::new();
        let mut producer = bus.take_producer().expect("producer");
        let frames = u16::try_from(frames).expect("a test with few frames");
        for start in (0..frames).step_by(480) {
            let block: Vec<f32> = (start..start.saturating_add(480).min(frames))
                .flat_map(|index| [f32::from(index), -f32::from(index)])
                .collect();
            assert_eq!(producer.push(&block, 0), 0);
        }
        (bus, producer)
    }

    #[test]
    fn subscribe_keeps_the_newest_reserve_plus_one_tick() {
        let (bus, _producer) = filled_bus(9600);
        let mut subscription = bus.subscribe(1760, 1600).expect("subscription");
        assert_eq!(subscription.available_frames(), 3360);
        let mut out = vec![0.0; 1600 * 2];
        assert_eq!(subscription.read(&mut out), PcmRead::default());
        // The oldest frame kept is number 9600 - 3360.
        assert_eq!(out[0].to_bits(), (9600.0_f32 - 3360.0).to_bits());
        assert_eq!(out[1].to_bits(), (-(9600.0_f32 - 3360.0)).to_bits());
    }

    #[test]
    fn an_empty_bus_fills_the_whole_tick_with_silence_and_counts_it() {
        let bus = PcmBus::new();
        let mut subscription = bus.subscribe(1760, 1600).expect("subscription");
        let mut out = vec![1.0; 1600 * 2];
        assert_eq!(
            subscription.read(&mut out),
            PcmRead {
                filled: 1600,
                dropped: 0
            }
        );
        assert!(out.iter().all(|sample| *sample == 0.0));
        assert_eq!(subscription.filled_frames(), 1600);
    }

    #[test]
    fn a_short_bus_is_not_read_so_the_reserve_rebuilds() {
        let (bus, mut producer) = filled_bus(1000);
        let mut subscription = bus.subscribe(1760, 1600).expect("subscription");
        let mut out = vec![1.0; 1600 * 2];
        assert_eq!(subscription.read(&mut out).filled, 1600);
        assert_eq!(subscription.available_frames(), 1000, "nothing was read");
        producer.push(&vec![0.5; 960], 0);
        assert_eq!(subscription.available_frames(), 1480);
    }

    #[test]
    fn excess_above_reserve_plus_two_blocks_is_dropped_and_counted() {
        let (bus, mut producer) = filled_bus(3360);
        let mut subscription = bus.subscribe(1760, 1600).expect("subscription");
        assert_eq!(subscription.available_frames(), 3360);
        // Within the limit nothing is dropped: 1600 + 1760 + 960 = 4320.
        producer.push(&vec![0.0; 960 * 2], 0);
        let mut out = vec![0.0; 1600 * 2];
        assert_eq!(subscription.read(&mut out), PcmRead::default());
        assert_eq!(subscription.available_frames(), 2720);
        // The mixer runs ahead: 2720 + 2400 = 5120 frames, over the limit.
        for _ in 0..5 {
            producer.push(&vec![0.0; 480 * 2], 0);
        }
        let read = subscription.read(&mut out);
        assert_eq!(read.filled, 0);
        assert_eq!(read.dropped, 5120 - 1600 - 1760);
        assert_eq!(subscription.dropped_frames(), 1760);
        assert_eq!(subscription.available_frames(), 1760, "the reserve is what stays");
    }

    #[test]
    fn a_late_writer_keeps_its_reserve_when_it_catches_up() {
        let (bus, mut producer) = filled_bus(3360);
        let mut subscription = bus.subscribe(1760, 1600).expect("subscription");
        // The tick runs 30 ms late, so the mixer has made 1440 frames more.
        producer.push(&vec![0.0; 1440 * 2], 0);
        let mut out = vec![0.0; 1600 * 2];
        assert_eq!(subscription.read_late(&mut out, 1440), PcmRead::default());
        // The next tick is on time: only 1600 − 1440 new frames came.
        producer.push(&vec![0.0; 160 * 2], 0);
        assert_eq!(subscription.read_late(&mut out, 0), PcmRead::default());
        assert_eq!(subscription.available_frames(), 1760);
    }

    #[test]
    fn skipping_takes_only_the_skipped_audio() {
        let (bus, mut producer) = filled_bus(3360);
        let mut subscription = bus.subscribe(1760, 1600).expect("subscription");
        producer.push(&vec![0.0; 4800 * 2], 0);
        subscription.skip(4800);
        assert_eq!(subscription.available_frames(), 3360);
        assert_eq!(subscription.dropped_frames(), 0);
        subscription.skip(10_000);
        assert_eq!(subscription.available_frames(), 0);
    }

    const BASE_NS: u64 = 7_000_000_000;

    /// Pushes blocks of 480 frames until `frames` are in the bus. Block `n` ends at `BASE_NS` plus
    /// `n + 1` blocks, plus `gap_blocks` blocks of silence the mixer skipped.
    fn push_blocks(producer: &mut PcmProducer, next: &mut u64, frames: usize, gap_blocks: u64) {
        for _ in 0..frames / 480 {
            *next += 1;
            let end = BASE_NS + (*next + gap_blocks) * 10_000_000;
            assert_eq!(producer.push(&vec![0.0; 480 * 2], end), 0);
        }
    }

    #[test]
    fn the_capture_time_is_unknown_before_the_first_block() {
        let bus = PcmBus::new();
        let subscription = bus.subscribe(0, 0).expect("subscription");
        assert_eq!(subscription.next_capture_ns(), None);
    }

    #[test]
    fn the_capture_time_advances_one_tick_per_read() {
        let bus = PcmBus::new();
        let mut producer = bus.take_producer().expect("producer");
        let mut subscription = bus.subscribe(960, 1440).expect("subscription");
        let mut next = 0;
        push_blocks(&mut producer, &mut next, 2880, 0);
        // The first frame went in at BASE_NS, and was captured 1440 + 32 frames before.
        let first = subscription.next_capture_ns().expect("capture time");
        assert_eq!(first, BASE_NS - frames_ns(1_472));
        let mut out = vec![0.0; 1440 * 2];
        for tick in 0..1000_u64 {
            let expected = first + frames_ns(tick * 1440);
            assert_eq!(subscription.next_capture_ns(), Some(expected), "tick {tick}");
            assert_eq!(subscription.read(&mut out), PcmRead::default());
            push_blocks(&mut producer, &mut next, 1440, 0);
        }
    }

    #[test]
    fn trim_cuts_the_surplus_so_the_time_after_it_is_that_of_the_read() {
        let bus = PcmBus::new();
        let mut producer = bus.take_producer().expect("producer");
        let mut subscription = bus.subscribe(960, 1440).expect("subscription");
        let mut next = 0;
        push_blocks(&mut producer, &mut next, 9600, 0);
        let before = subscription.next_capture_ns().expect("capture time");
        let dropped = subscription.trim(1440, 0);
        assert!(dropped > 0);
        assert_eq!(subscription.available_frames(), 1440 + 960);
        assert_eq!(subscription.next_capture_ns(), Some(before + frames_ns(dropped as u64)));
        let mut out = vec![0.0; 1440 * 2];
        let at = subscription.next_capture_ns();
        // The read has nothing left to drop and takes the audio the time was asked for.
        assert_eq!(subscription.read(&mut out), PcmRead::default());
        assert_eq!(subscription.available_frames(), 960);
        assert_eq!(at, Some(before + frames_ns(dropped as u64)));
        assert_eq!(subscription.dropped_frames(), dropped as u64);
    }

    #[test]
    fn a_positive_shift_skips_and_shrinks_the_reserve_not_below_the_smallest() {
        let (bus, _producer) = filled_bus(4800);
        let mut subscription = bus.subscribe(3000, 0).expect("subscription");
        let at = subscription.next_capture_ns().expect("capture time");
        subscription.shift(400);
        assert_eq!(subscription.reserve_frames(), 2600);
        assert_eq!(subscription.next_capture_ns(), Some(at + frames_ns(400)));
        subscription.shift(1000);
        assert_eq!(subscription.reserve_frames(), PROGRAM_RESERVE_FRAMES);
        assert_eq!(subscription.filled_frames(), 0);
        assert_eq!(subscription.dropped_frames(), 0, "a shift is not a drop");
    }

    #[test]
    fn a_negative_shift_owes_silence_and_grows_the_reserve() {
        let (bus, _producer) = filled_bus(4800);
        let mut subscription = bus.subscribe(960, 0).expect("subscription");
        let at = subscription.next_capture_ns().expect("capture time");
        subscription.shift(-600);
        assert_eq!(subscription.reserve_frames(), 1560);
        assert_eq!(subscription.next_capture_ns(), Some(at - frames_ns(600)));
        let mut out = vec![1.0; 480 * 2];
        assert_eq!(subscription.read(&mut out), PcmRead::default());
        assert!(out.iter().all(|sample| *sample == 0.0), "the first 480 are the delay");
        let mut out = vec![1.0; 480 * 2];
        assert_eq!(subscription.read(&mut out), PcmRead::default());
        assert!(
            out[..240].iter().all(|sample| *sample == 0.0),
            "120 frames of delay left"
        );
        assert_eq!(out[240].to_bits(), (4800.0_f32 - 960.0).to_bits(), "then the bus");
        assert_eq!(subscription.filled_frames(), 0, "owed silence is not counted");
        assert_eq!(subscription.next_capture_ns(), Some(at + frames_ns(360)));
    }

    #[test]
    fn the_capture_time_stays_right_after_a_skip_and_an_idle_trim() {
        let bus = PcmBus::new();
        let mut producer = bus.take_producer().expect("producer");
        let mut next = 0;
        push_blocks(&mut producer, &mut next, 48_000, 0);
        // Idle: the newest 100 ms stay.
        bus.trim_idle();
        let mut subscription = bus.subscribe(IDLE_KEEP_FRAMES, 0).expect("subscription");
        assert_eq!(subscription.available_frames(), IDLE_KEEP_FRAMES);
        let newest_end = BASE_NS + next * 10_000_000;
        let latency = frames_ns(1_472);
        assert_eq!(
            subscription.next_capture_ns(),
            Some(newest_end - frames_ns(IDLE_KEEP_FRAMES as u64) - latency)
        );
        // Skipping 40 ms moves it by 40 ms.
        let before = subscription.next_capture_ns().expect("capture time");
        subscription.skip(1920);
        assert_eq!(subscription.next_capture_ns(), Some(before + 40_000_000));
        // A read that finds too little leaves it where it is.
        let mut out = vec![0.0; 9600 * 2];
        let at = subscription.next_capture_ns();
        assert_eq!(subscription.read(&mut out).filled, 9600);
        assert_eq!(subscription.next_capture_ns(), at);
        // A read that drops the excess moves it by what it dropped and what it read.
        push_blocks(&mut producer, &mut next, 9600, 0);
        let before = subscription.next_capture_ns().expect("capture time");
        let read = subscription.read_late(&mut out[..960 * 2], 0);
        assert_eq!(read.filled, 0);
        let moved = (read.dropped + 960) as u64;
        assert_eq!(subscription.next_capture_ns(), Some(before + frames_ns(moved)));
    }

    #[test]
    fn a_skipped_mixer_block_moves_the_capture_time_of_what_follows() {
        let bus = PcmBus::new();
        let mut producer = bus.take_producer().expect("producer");
        let mut subscription = bus.subscribe(9600, 0).expect("subscription");
        let mut next = 0;
        push_blocks(&mut producer, &mut next, 4800, 0);
        // The mixer was late and skipped 5 blocks: the next block ends 50 ms later.
        push_blocks(&mut producer, &mut next, 4800, 5);
        let latency = frames_ns(1_472);
        let mut out = vec![0.0; 4800 * 2];
        // The frames before the gap are late by the gap until they are read.
        assert_eq!(subscription.next_capture_ns(), Some(BASE_NS + 50_000_000 - latency));
        assert_eq!(subscription.read(&mut out), PcmRead::default());
        // After them the value is right for the frames that follow the gap.
        assert_eq!(subscription.next_capture_ns(), Some(BASE_NS + 150_000_000 - latency));
    }

    #[test]
    fn one_subscription_at_a_time_and_drop_gives_it_back() {
        let bus = PcmBus::new();
        let first = bus.subscribe(1760, 1600).expect("first");
        assert!(bus.subscribe(1760, 1600).is_none());
        drop(first);
        assert!(bus.subscribe(1760, 1600).is_some());
    }

    #[test]
    fn an_idle_bus_keeps_only_the_newest_100_ms() {
        let (bus, _producer) = filled_bus(48_000);
        bus.trim_idle();
        let subscription = bus.subscribe(IDLE_KEEP_FRAMES, 0).expect("subscription");
        assert_eq!(subscription.available_frames(), IDLE_KEEP_FRAMES);
    }

    #[test]
    fn the_producer_comes_back_when_the_mixer_stops() {
        let bus = PcmBus::new();
        let producer = bus.take_producer().expect("producer");
        assert!(bus.mixer_running());
        assert!(bus.take_producer().is_none());
        drop(producer);
        assert!(!bus.mixer_running());
        assert!(bus.take_producer().is_some());
    }
}
