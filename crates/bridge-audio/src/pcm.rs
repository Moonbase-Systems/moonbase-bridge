//! The program mix on its way to the encoder (D12, D13).
//!
//! The mixer writes 48 kHz stereo `f32` into one ring. Step E's frame writer reads it on its own
//! tick, a few milliseconds per frame, and never waits for the mixer: an empty bus is silence and
//! an overfull one drops its oldest samples. While nobody reads, the control thread keeps only the
//! newest 100 ms, so the ring never fills up.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bridge_project::Rate;

use crate::block::{CHANNELS, SAMPLE_RATE};

/// Capacity of the bus: 1 s.
pub const PCM_CAPACITY_FRAMES: usize = 48_000;
/// What the bus keeps while nobody reads: 100 ms.
pub const IDLE_KEEP_FRAMES: usize = 4_800;
/// Time from a source's device to the bus, in frames: 30 ms, the ring's target reserve. Step K
/// measures it.
pub const AUDIO_PATH_DELAY_FRAMES: usize = 1_440;
/// The smallest reserve: two blocks.
const MIN_RESERVE_FRAMES: usize = 960;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug)]
struct PcmShared {
    /// The mixer's end while no mixer runs.
    producer: Mutex<Option<rtrb::Producer<f32>>>,
    /// The reader's end while nobody subscribes.
    parked: Mutex<Option<rtrb::Consumer<f32>>>,
    mixer_running: AtomicBool,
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
            }),
        }
    }

    /// Step E's writer, at stream start. `None` while another subscription is alive. Skips the
    /// oldest samples down to `reserve_frames + tick_frames`.
    pub fn subscribe(&self, reserve_frames: usize, tick_frames: usize) -> Option<PcmSubscription> {
        let mut consumer = lock(&self.shared.parked).take()?;
        skip_down_to(&mut consumer, reserve_frames + tick_frames);
        Some(PcmSubscription {
            consumer: Some(consumer),
            shared: Arc::clone(&self.shared),
            reserve: reserve_frames,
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
            skip_down_to(consumer, IDLE_KEEP_FRAMES);
        }
    }
}

/// Drops the oldest frames until `keep` are left. Returns how many went.
fn skip_down_to(consumer: &mut rtrb::Consumer<f32>, keep: usize) -> usize {
    let frames = consumer.slots() / CHANNELS;
    let skip = frames.saturating_sub(keep);
    if skip > 0
        && let Ok(chunk) = consumer.read_chunk(skip * CHANNELS)
    {
        chunk.commit_all();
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
    /// Writes one block of interleaved stereo. Returns the frames that did not fit.
    pub(crate) fn push(&mut self, block: &[f32]) -> usize {
        let Some(producer) = self.producer.as_mut() else {
            return block.len() / CHANNELS;
        };
        let frames = block.len() / CHANNELS;
        let fits = (producer.slots() / CHANNELS).min(frames);
        let _ = producer.push_partial_slice(&block[..fits * CHANNELS]);
        frames - fits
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
        let Some(consumer) = self.consumer.as_mut() else {
            out.fill(0.0);
            return PcmRead::default();
        };
        let frames = out.len() / CHANNELS;
        let available = consumer.slots() / CHANNELS;
        if available < frames {
            out.fill(0.0);
            self.filled += frames as u64;
            return PcmRead {
                filled: frames,
                dropped: 0,
            };
        }
        let mut dropped = 0;
        let expected = frames.saturating_add(self.reserve).saturating_add(late);
        if available > expected.saturating_add(MIN_RESERVE_FRAMES) {
            dropped = skip_down_to(consumer, expected);
            self.dropped += dropped as u64;
        }
        let (first, second) = consumer.pop_partial_slice(&mut out[..frames * CHANNELS]);
        debug_assert_eq!(first.len() + second.len(), frames * CHANNELS);
        PcmRead { filled: 0, dropped }
    }

    /// Throws away the oldest `frames`, or all there are. Counts nothing: this is the audio of
    /// ticks the writer skipped together with their pictures.
    pub fn skip(&mut self, frames: usize) {
        if let Some(consumer) = self.consumer.as_mut() {
            let available = consumer.slots() / CHANNELS;
            skip_down_to(consumer, available.saturating_sub(frames));
        }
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

/// The reserve the writer keeps (D13): two frame periods less the delay of the audio path, at
/// least two blocks.
pub fn program_reserve_frames(rate: Rate) -> usize {
    let two_periods = 2 * u128::from(SAMPLE_RATE) * u128::from(rate.den);
    let num = u128::from(rate.num);
    // Rounded to the nearest frame.
    let frames = (two_periods + num / 2) / num;
    let frames = usize::try_from(frames).unwrap_or(usize::MAX);
    frames.saturating_sub(AUDIO_PATH_DELAY_FRAMES).max(MIN_RESERVE_FRAMES)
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
    fn program_reserve_follows_d13() {
        assert_eq!(program_reserve_frames(rate(30, 1)), 1760);
        assert_eq!(program_reserve_frames(rate(30_000, 1001)), 1763);
        assert_eq!(program_reserve_frames(rate(60, 1)), 960);
        assert_eq!(program_reserve_frames(rate(24, 1)), 2560);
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
            assert_eq!(producer.push(&block), 0);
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
        producer.push(&vec![0.5; 960]);
        assert_eq!(subscription.available_frames(), 1480);
    }

    #[test]
    fn excess_above_reserve_plus_two_blocks_is_dropped_and_counted() {
        let (bus, mut producer) = filled_bus(3360);
        let mut subscription = bus.subscribe(1760, 1600).expect("subscription");
        assert_eq!(subscription.available_frames(), 3360);
        // Within the limit nothing is dropped: 1600 + 1760 + 960 = 4320.
        producer.push(&vec![0.0; 960 * 2]);
        let mut out = vec![0.0; 1600 * 2];
        assert_eq!(subscription.read(&mut out), PcmRead::default());
        assert_eq!(subscription.available_frames(), 2720);
        // The mixer runs ahead: 2720 + 2400 = 5120 frames, over the limit.
        for _ in 0..5 {
            producer.push(&vec![0.0; 480 * 2]);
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
        producer.push(&vec![0.0; 1440 * 2]);
        let mut out = vec![0.0; 1600 * 2];
        assert_eq!(subscription.read_late(&mut out, 1440), PcmRead::default());
        // The next tick is on time: only 1600 − 1440 new frames came.
        producer.push(&vec![0.0; 160 * 2]);
        assert_eq!(subscription.read_late(&mut out, 0), PcmRead::default());
        assert_eq!(subscription.available_frames(), 1760);
    }

    #[test]
    fn skipping_takes_only_the_skipped_audio() {
        let (bus, mut producer) = filled_bus(3360);
        let mut subscription = bus.subscribe(1760, 1600).expect("subscription");
        producer.push(&vec![0.0; 4800 * 2]);
        subscription.skip(4800);
        assert_eq!(subscription.available_frames(), 3360);
        assert_eq!(subscription.dropped_frames(), 0);
        subscription.skip(10_000);
        assert_eq!(subscription.available_frames(), 0);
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
