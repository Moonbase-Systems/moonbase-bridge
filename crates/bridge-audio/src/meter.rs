//! Level meters of the mix (D10): one per channel, one for the master, one for the overlay bus.
//!
//! The mixer thread writes a [`LevelCell`] with two atomic stores per block. The publisher task
//! takes the cells through [`MeterBoard::take`]. Nothing here allocates or locks after
//! construction.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use bridge_contract::SourceId;
use bridge_contract::{AudioLevels, ChannelLevel, LevelReading};
use bridge_project::ChannelId;

use crate::drift::InputStats;
use crate::plan::MixPlan;

/// Samples the RMS is taken over: about 43 ms at 48 kHz.
pub(crate) const METER_WINDOW: usize = 2048;
/// What an empty meter reads, in dB.
const FLOOR_DB: f64 = -60.0;

/// What one meter measured, as linear amplitudes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CellReading {
    pub(crate) peak: f32,
    pub(crate) rms: f32,
}

/// Written by the mixer, taken by the publisher task. The values are `f32` bits, never negative.
#[derive(Debug, Default)]
pub(crate) struct LevelCell {
    peak: AtomicU32,
    rms: AtomicU32,
}

impl LevelCell {
    /// The peak keeps the highest value since the last [`Self::take`]; the RMS is the latest.
    fn store(&self, peak: f32, rms: f32) {
        // For non-negative floats the order of the bits is the order of the values.
        self.peak.fetch_max(peak.to_bits(), Ordering::Relaxed);
        self.rms.store(rms.to_bits(), Ordering::Relaxed);
    }

    /// The highest peak since the previous call, which is reset, and the latest RMS.
    pub(crate) fn take(&self) -> CellReading {
        CellReading {
            peak: f32::from_bits(self.peak.swap(0, Ordering::Relaxed)),
            rms: f32::from_bits(self.rms.load(Ordering::Relaxed)),
        }
    }
}

/// The meter of one strip. It reads `(L + R) / 2` of the stereo signal.
#[derive(Debug)]
pub(crate) struct Meter {
    window: Box<[f32]>,
    at: usize,
    /// Sum of the squares in `window`.
    sum: f64,
    /// Sum of the squares written since `at` was last 0. At the wrap it is the exact sum of the
    /// whole window, which replaces `sum` so that rounding never builds up.
    fresh: f64,
    cell: Arc<LevelCell>,
}

impl Meter {
    /// A meter whose cell nobody reads, until [`Self::connect`]. Allocates.
    pub(crate) fn new() -> Self {
        Self {
            window: vec![0.0; METER_WINDOW].into_boxed_slice(),
            at: 0,
            sum: 0.0,
            fresh: 0.0,
            cell: Arc::new(LevelCell::default()),
        }
    }

    /// Writes to `cell` from now on. Off the mixer thread: it frees the old cell.
    pub(crate) fn connect(&mut self, cell: Arc<LevelCell>) {
        self.cell = cell;
    }

    /// Measures one block of interleaved stereo. Constant time, no allocation.
    pub(crate) fn push(&mut self, stereo: &[f32]) {
        let mut peak = 0.0_f32;
        for frame in stereo.as_chunks::<2>().0 {
            let mono = f32::midpoint(frame[0], frame[1]);
            let mono = if mono.is_finite() { mono } else { 0.0 };
            peak = peak.max(mono.abs());
            let new = f64::from(mono) * f64::from(mono);
            let old = std::mem::replace(&mut self.window[self.at], mono);
            self.sum += new - f64::from(old) * f64::from(old);
            self.fresh += new;
            self.at += 1;
            if self.at == METER_WINDOW {
                self.at = 0;
                self.sum = self.fresh;
                self.fresh = 0.0;
            }
        }
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_precision_loss,
            reason = "2048 is exact in f64 and an RMS of samples fits f32"
        )]
        let rms = (self.sum.max(0.0) / METER_WINDOW as f64).sqrt() as f32;
        self.cell.store(peak, rms);
    }
}

/// An amplitude in dB, floored at −60. Silence is the floor.
fn level_db(amplitude: f32) -> f64 {
    if amplitude > 0.0 {
        (20.0 * f64::from(amplitude).log10()).max(FLOOR_DB)
    } else {
        FLOOR_DB
    }
}

fn reading(level: CellReading) -> LevelReading {
    LevelReading {
        peak_db: level_db(level.peak),
        rms_db: level_db(level.rms),
    }
}

/// The cells of one plan, in plan order.
#[derive(Debug)]
pub(crate) struct MeterBoard {
    pub(crate) channels: Vec<(ChannelId, Arc<LevelCell>)>,
    /// The inputs of each channel, in the order of `channels`: what `live` is read from.
    inputs: Vec<Vec<Arc<InputStats>>>,
    pub(crate) master: Arc<LevelCell>,
    /// The overlay bus. It reads the floor while no voice plays.
    pub(crate) overlay: Arc<LevelCell>,
}

impl MeterBoard {
    /// The board of `plan`. A channel and the master that `previous` has keep their cells, so a
    /// change of the document never shows a gap in a meter.
    pub(crate) fn for_plan(plan: &MixPlan, previous: Option<&Self>) -> Self {
        Self {
            channels: plan
                .channels
                .iter()
                .map(|channel| {
                    let kept = previous
                        .and_then(|board| board.channels.iter().find(|(id, _)| *id == channel.id))
                        .map(|(_, cell)| Arc::clone(cell));
                    (channel.id.clone(), kept.unwrap_or_default())
                })
                .collect(),
            inputs: vec![Vec::new(); plan.channels.len()],
            master: previous.map_or_else(Arc::default, |board| Arc::clone(&board.master)),
            overlay: previous.map_or_else(Arc::default, |board| Arc::clone(&board.overlay)),
        }
    }

    /// Says which inputs each channel of `plan` reads, for the `live` flag of its reading.
    pub(crate) fn connect_inputs(&mut self, plan: &MixPlan, input_of: &HashMap<SourceId, Arc<InputStats>>) {
        self.inputs = plan
            .channels
            .iter()
            .map(|channel| {
                channel
                    .sources
                    .iter()
                    .filter_map(|source| input_of.get(&source.source_id).cloned())
                    .collect()
            })
            .collect();
    }

    /// The readings since the last call, without reductions (the compressors publish those).
    /// `now_ns` is the end of the newest block, on the media clock.
    pub(crate) fn take(&self, now_ns: u64) -> AudioLevels {
        AudioLevels {
            channels: self
                .channels
                .iter()
                .enumerate()
                .map(|(index, (id, cell))| {
                    let level = reading(cell.take());
                    ChannelLevel {
                        channel_id: id.to_string(),
                        peak_db: level.peak_db,
                        rms_db: level.rms_db,
                        live: self
                            .inputs
                            .get(index)
                            .is_some_and(|inputs| inputs.iter().any(|input| input.live(now_ns))),
                        position_ms: None,
                    }
                })
                .collect(),
            master: reading(self.master.take()),
            overlay: reading(self.overlay.take()),
            reductions: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_alloc::assert_no_alloc;
    use crate::testing::{fixture, view};

    const TOLERANCE: f64 = 0.01;

    /// `blocks` blocks of 480 constant stereo frames.
    fn pcm(left: f32, right: f32, blocks: usize) -> Vec<f32> {
        [left, right].repeat(480 * blocks)
    }

    fn read(cell: &LevelCell) -> LevelReading {
        reading(cell.take())
    }

    fn connected() -> (Meter, Arc<LevelCell>) {
        let cell = Arc::new(LevelCell::default());
        let mut meter = Meter::new();
        meter.connect(Arc::clone(&cell));
        (meter, cell)
    }

    fn near(value: f64, expected: f64) {
        assert!((value - expected).abs() < TOLERANCE, "{value} is not {expected}");
    }

    #[test]
    fn nothing_pushed_reads_the_floor() {
        let (_meter, cell) = connected();
        let level = read(&cell);
        assert_eq!((level.peak_db, level.rms_db), (-60.0, -60.0));
    }

    #[test]
    fn one_block_fills_a_fraction_of_the_window() {
        let (mut meter, cell) = connected();
        meter.push(&pcm(0.5, 0.5, 1));
        let level = read(&cell);
        near(level.peak_db, -6.02);
        near(level.rms_db, -12.32);
    }

    #[test]
    fn five_blocks_fill_the_window() {
        let (mut meter, cell) = connected();
        for _ in 0..5 {
            meter.push(&pcm(0.5, 0.5, 1));
        }
        let level = read(&cell);
        near(level.peak_db, -6.02);
        near(level.rms_db, -6.02);
    }

    #[test]
    fn silence_drains_the_window_and_the_peak_resets_on_take() {
        let (mut meter, cell) = connected();
        for _ in 0..5 {
            meter.push(&pcm(0.5, 0.5, 1));
        }
        let _ = cell.take();
        for _ in 0..4 {
            meter.push(&pcm(0.0, 0.0, 1));
        }
        // 2048 - 4 * 480 = 128 samples of the tone are left.
        let level = read(&cell);
        near(level.rms_db, -18.06);
        near(level.peak_db, -60.0);
        meter.push(&pcm(0.0, 0.0, 1));
        near(read(&cell).rms_db, -60.0);
    }

    #[test]
    fn opposite_channels_cancel_and_one_channel_is_halved() {
        let (mut meter, cell) = connected();
        for _ in 0..5 {
            meter.push(&pcm(0.5, -0.5, 1));
        }
        let level = read(&cell);
        assert_eq!((level.peak_db, level.rms_db), (-60.0, -60.0));
        for _ in 0..5 {
            meter.push(&pcm(1.0, 0.0, 1));
        }
        let level = read(&cell);
        near(level.peak_db, -6.02);
        near(level.rms_db, -6.02);
    }

    #[test]
    fn a_lone_sample_leaves_a_peak_and_no_rms() {
        let (mut meter, cell) = connected();
        let mut block = pcm(0.0, 0.0, 1);
        block[0] = 1.0;
        block[1] = 1.0;
        meter.push(&block);
        for _ in 0..5 {
            meter.push(&pcm(0.0, 0.0, 1));
        }
        let level = read(&cell);
        near(level.peak_db, 0.0);
        near(level.rms_db, -60.0);
        near(read(&cell).peak_db, -60.0);
    }

    #[test]
    fn a_nan_block_reads_as_silence_and_does_not_poison_the_meter() {
        let (mut meter, cell) = connected();
        meter.push(&pcm(f32::NAN, f32::NAN, 1));
        let level = read(&cell);
        assert_eq!((level.peak_db, level.rms_db), (-60.0, -60.0));
        for _ in 0..5 {
            meter.push(&pcm(0.5, 0.5, 1));
        }
        near(read(&cell).rms_db, -6.02);
    }

    #[test]
    fn the_running_sum_equals_the_direct_sum_after_a_minute() {
        let (mut meter, cell) = connected();
        let mut state = 12345_u64;
        let mut all: Vec<f32> = Vec::new();
        for _ in 0..(2_880_000 / 480) {
            let block: Vec<f32> = (0..480)
                .map(|_| {
                    state = state
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1_442_695_040_888_963_407);
                    #[expect(clippy::cast_precision_loss, reason = "a test signal")]
                    let value = ((state >> 40) as f32 / 16_777_216.0) * 2.0 - 1.0;
                    value
                })
                .collect();
            let stereo: Vec<f32> = block.iter().flat_map(|sample| [*sample, *sample]).collect();
            meter.push(&stereo);
            all.extend_from_slice(&block);
        }
        let last = &all[all.len() - METER_WINDOW..];
        let direct = (last.iter().map(|s| f64::from(*s) * f64::from(*s)).sum::<f64>() / 2048.0).sqrt();
        let measured = f64::from(cell.take().rms);
        assert!(
            (measured / direct - 1.0).abs() < 1e-6,
            "{measured} is not {direct} within 1e-6"
        );
    }

    #[test]
    fn push_does_not_allocate() {
        let (mut meter, _cell) = connected();
        let block = pcm(0.3, 0.1, 1);
        assert_no_alloc(|| {
            for _ in 0..100 {
                meter.push(&block);
            }
        });
    }

    #[test]
    fn a_board_keeps_the_cells_of_the_channels_that_stay() {
        let doc = fixture();
        let first = MixPlan::from_view(&view(&doc, 1)).expect("plan");
        let board = MeterBoard::for_plan(&first, None);
        assert_eq!(board.channels.len(), 2);
        let mut second = first.clone();
        let removed = second.channels.pop().expect("a channel");
        let next = MeterBoard::for_plan(&second, Some(&board));
        assert_eq!(next.channels.len(), 1);
        assert!(Arc::ptr_eq(&next.channels[0].1, &board.channels[0].1));
        assert!(Arc::ptr_eq(&next.master, &board.master));
        assert!(next.channels.iter().all(|(id, _)| *id != removed.id));
        // A channel that comes back gets a new cell.
        let third = MeterBoard::for_plan(&first, Some(&next));
        assert!(!Arc::ptr_eq(&third.channels[1].1, &board.channels[1].1));
    }
}
