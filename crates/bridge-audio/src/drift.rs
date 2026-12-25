//! Drift compensation: keeps each source's ring at its target reserve while the device clock
//! differs from the media clock (D3).
//!
//! The device writes at its own rate. The mixer reads 10 ms blocks on the media clock. A PI
//! controller watches the ring level and nudges the ratio of an asynchronous `rubato` resampler
//! by up to ±1000 ppm, so the level stays near `target_ms` for hours. The same resampler turns
//! 44.1 kHz into 48 kHz.
//!
//! The headphone monitor uses the same compensator the other way round: the mixer writes 48 kHz
//! blocks on the media clock, and the output device, with its own clock, asks for audio at its
//! rate. [`CompensatorSpec::monitor`] sets the reserve and the output rate for that.
//!
//! A sound server can deliver in longer pieces than the reserve covers: PipeWire in cycles of
//! 1024 or 2048 frames, whatever Bridge asks for. It also takes the monitor's sound in such
//! pieces. The ring then runs empty in every cycle, so a compensator whose underruns repeat gets a
//! larger reserve, up to [`MAX_RESERVE_MS`]. Its sound is later by what was added.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bridge_platform::AudioReader;
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{
    Adjustable, Async, FixedAsync, Resampler, ResamplerConstructionError, SincInterpolationParameters,
    SincInterpolationType, WindowFunction, calculate_cutoff,
};

use crate::block::SAMPLE_RATE;

/// What a compensator renders and where it keeps its ring.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CompensatorSpec {
    /// Rate of the blocks it renders. A block is 10 ms of it.
    pub(crate) out_rate: u32,
    /// The reserve the ring aims for.
    pub(crate) target_ms: f64,
    /// This much above the target the compensator skips down to it and counts it.
    pub(crate) overflow_ms: f64,
    /// The largest reserve it may grow to when underruns repeat.
    pub(crate) max_target_ms: f64,
}

impl CompensatorSpec {
    /// An input: 48 kHz blocks, a reserve of 30 ms.
    pub(crate) const INPUT: Self = Self {
        out_rate: SAMPLE_RATE,
        target_ms: 30.0,
        overflow_ms: 100.0,
        max_target_ms: MAX_RESERVE_MS,
    };

    /// The monitor: blocks at the device rate, a reserve of 20 ms.
    pub(crate) const fn monitor(out_rate: u32) -> Self {
        Self {
            out_rate,
            target_ms: 20.0,
            overflow_ms: 40.0,
            max_target_ms: MAX_RESERVE_MS,
        }
    }

    /// Frames of one rendered block.
    const fn out_frames(self) -> usize {
        (self.out_rate / 100) as usize
    }
}

/// Frames the sinc resampler delays what passes through it: half of its 64 taps. A test measures
/// it through a compensator.
pub(crate) const RESAMPLER_DELAY_FRAMES: usize = 32;
/// The largest correction of the ratio: ±1000 ppm.
pub(crate) const MAX_CORRECTION: f64 = 1e-3;
/// Proportional gain, 1/s.
const KP: f64 = 0.28;
/// Integral gain, 1/s².
const KI: f64 = 0.04;
/// Time constant of the level filter in seconds.
const LEVEL_TAU_S: f64 = 1.0;
/// Seconds per block.
const BLOCK_S: f64 = 0.01;
/// How far ahead of the last delivered packet the device may have captured, in nanoseconds.
const UNDELIVERED_MAX_NS: u64 = 20_000_000;
/// The largest reserve: two cycles of 2048 frames at 48 kHz and [`RESERVE_MARGIN_MS`].
const MAX_RESERVE_MS: f64 = 100.0;
/// What a grown reserve keeps above the oldest the newest packet gets. The fixed 30 ms leave as
/// much above packets of 10 ms, which get 20 ms old.
const RESERVE_MARGIN_MS: f64 = 10.0;
/// What a reserve grows by at least.
const RESERVE_STEP_MS: f64 = 10.0;
/// Underruns closer together than this many blocks (1 s) repeat: the source is not late once.
const REPEAT_BLOCKS: u64 = 100;
/// An input is live when it delivered packets within this long: 200 ms.
pub(crate) const LIVE_WINDOW_NS: u64 = 200_000_000;
/// The resampler may move the ratio this far from the nominal one in either direction.
const MAX_RELATIVE_RATIO: f64 = 1.01;

/// What the control thread reads about one input. Floats are stored as bits.
#[derive(Debug, Default)]
pub(crate) struct InputStats {
    drift_ppm: AtomicU64,
    buffer_ms: AtomicU64,
    /// The reserve the ring aims for.
    reserve_ms: AtomicU64,
    underruns: AtomicU64,
    overflows: AtomicU64,
    silent_blocks: AtomicU64,
    /// End of the newest block in which the input delivered packets, on the media clock. 0: never.
    delivered_ns: AtomicU64,
}

impl InputStats {
    /// Measured device clock offset against the media clock. Positive: the device is faster.
    pub(crate) fn drift_ppm(&self) -> f64 {
        f64::from_bits(self.drift_ppm.load(Ordering::Relaxed))
    }

    /// Smoothed level of the ring in milliseconds.
    pub(crate) fn buffer_ms(&self) -> f64 {
        f64::from_bits(self.buffer_ms.load(Ordering::Relaxed))
    }

    /// The reserve the ring aims for, in milliseconds. 0 before the first compensator.
    pub(crate) fn reserve_ms(&self) -> f64 {
        f64::from_bits(self.reserve_ms.load(Ordering::Relaxed))
    }

    /// Blocks that found the ring empty.
    pub(crate) fn underruns(&self) -> u64 {
        self.underruns.load(Ordering::Relaxed)
    }

    /// Times the ring held too much and was skipped down.
    pub(crate) fn overflows(&self) -> u64 {
        self.overflows.load(Ordering::Relaxed)
    }

    /// Whether the input delivered packets within [`LIVE_WINDOW_NS`] before `now_ns`. Packets of
    /// silence count: it is the input that is live, not the sound.
    pub(crate) fn live(&self, now_ns: u64) -> bool {
        let delivered = self.delivered_ns.load(Ordering::Relaxed);
        delivered != 0 && now_ns.saturating_sub(delivered) <= LIVE_WINDOW_NS
    }

    /// Says that the input delivered packets in the block that ends at `now_ns`.
    #[cfg(test)]
    pub(crate) fn mark_delivered(&self, now_ns: u64) {
        self.delivered_ns.store(now_ns, Ordering::Relaxed);
    }

    /// Blocks rendered as silence, for any reason.
    #[cfg(test)]
    pub(crate) fn silent_blocks(&self) -> u64 {
        self.silent_blocks.load(Ordering::Relaxed)
    }
}

/// The sinc filter: 64 taps, a 256 times oversampled table, linear interpolation. It is
/// anti-aliased for 44.1 to 48 kHz and costs 128 multiply-adds per output sample and channel.
fn sinc_parameters() -> SincInterpolationParameters {
    SincInterpolationParameters {
        sinc_len: 64,
        f_cutoff: Some(calculate_cutoff::<f32>(64, WindowFunction::BlackmanHarris2)),
        oversampling_factor: 256,
        interpolation: SincInterpolationType::Linear,
        window: WindowFunction::BlackmanHarris2,
    }
}

/// PI controller on the level error. Its output is the relative correction of the ratio.
#[derive(Debug, Default)]
pub(crate) struct PiController {
    integral: f64,
}

impl PiController {
    /// One block. `error_s` is the level minus the target, in seconds. Returns the correction,
    /// clamped to ±[`MAX_CORRECTION`]. The integral is clamped so that its share stays inside the
    /// same bound.
    pub(crate) fn update(&mut self, error_s: f64) -> f64 {
        let bound = MAX_CORRECTION / KI;
        self.integral = (self.integral + error_s * BLOCK_S).clamp(-bound, bound);
        (KP * error_s + KI * self.integral).clamp(-MAX_CORRECTION, MAX_CORRECTION)
    }

    pub(crate) fn reset(&mut self) {
        self.integral = 0.0;
    }
}

/// Reads one source's ring and renders exactly one block per call at 48 kHz.
pub(crate) struct DriftCompensator {
    reader: AudioReader,
    channels: usize,
    rate: f64,
    resampler: Async<f32>,
    scratch: Vec<f32>,
    pi: PiController,
    level_ms: f64,
    raw_ms: f64,
    level_alpha: f64,
    /// The reserve now: the one of `spec`, or more after repeated underruns.
    target_ms: f64,
    /// Blocks rendered so far.
    blocks: u64,
    /// The block of the last underrun.
    last_underrun: Option<u64>,
    /// The oldest the newest packet was in the current second and in the one before.
    oldest_ms: [f64; 2],
    primed: bool,
    /// The next block fades in: a source that starts (or starts again) must not click.
    fade_in: bool,
    seen_discontinuities: u64,
    /// Frames the writer had written when the last block looked.
    last_written: u64,
    stats: Arc<InputStats>,
    spec: CompensatorSpec,
    out_frames: usize,
    /// Gain added per frame while fading in: the fade lasts one block.
    fade_step: f32,
}

impl std::fmt::Debug for DriftCompensator {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DriftCompensator")
            .field("channels", &self.channels)
            .field("rate", &self.rate)
            .field("primed", &self.primed)
            .finish_non_exhaustive()
    }
}

impl DriftCompensator {
    /// Off the mixer thread: this allocates.
    pub(crate) fn new(reader: AudioReader, stats: Arc<InputStats>) -> Result<Self, ResamplerConstructionError> {
        Self::with_spec(reader, stats, CompensatorSpec::INPUT)
    }

    /// Like [`Self::new`], for blocks and a reserve as `spec` says. Off the mixer thread.
    pub(crate) fn with_spec(
        reader: AudioReader,
        stats: Arc<InputStats>,
        spec: CompensatorSpec,
    ) -> Result<Self, ResamplerConstructionError> {
        let format = reader.format();
        let channels = usize::from(format.channels);
        let out_frames = spec.out_frames();
        let resampler = Async::<f32>::new_sinc(
            f64::from(spec.out_rate) / f64::from(format.sample_rate),
            MAX_RELATIVE_RATIO,
            &sinc_parameters(),
            out_frames,
            channels,
            FixedAsync::Output,
        )?;
        let scratch = vec![0.0; resampler.input_frames_max() * channels];
        let seen_discontinuities = reader.discontinuities();
        stats.reserve_ms.store(spec.target_ms.to_bits(), Ordering::Relaxed);
        Ok(Self {
            reader,
            channels,
            rate: f64::from(format.sample_rate),
            resampler,
            scratch,
            pi: PiController::default(),
            level_ms: spec.target_ms,
            raw_ms: spec.target_ms,
            level_alpha: 1.0 - (-BLOCK_S / LEVEL_TAU_S).exp(),
            target_ms: spec.target_ms,
            blocks: 0,
            last_underrun: None,
            oldest_ms: [0.0; 2],
            primed: false,
            fade_in: false,
            seen_discontinuities,
            last_written: 0,
            stats,
            spec,
            out_frames,
            fade_step: 1.0 / f32::from(u16::try_from(out_frames).unwrap_or(u16::MAX)),
        })
    }

    /// Frames the writer dropped because the ring was full.
    pub(crate) fn dropped_frames(&self) -> u64 {
        self.reader.dropped_frames()
    }

    /// 1 or 2.
    pub(crate) fn channels(&self) -> usize {
        self.channels
    }

    /// Frames of `ms` milliseconds at the source rate.
    fn frames_for_ms(&self, ms: f64) -> usize {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a small positive count"
        )]
        let frames = (ms * self.rate / 1000.0).round() as usize;
        frames
    }

    /// Exactly one block (10 ms, 480 frames at 48 kHz for an input) into `out[..frames * channels]`.
    /// `block_end_ns` is the block's
    /// nominal end on the media clock. Silence when the source has too little. Nothing here
    /// allocates, locks, or logs.
    pub(crate) fn render(&mut self, block_end_ns: u64, out: &mut [f32]) {
        let out = &mut out[..self.out_frames * self.channels];
        let written = self.reader.written_frames();
        if written != self.last_written {
            self.last_written = written;
            self.stats.delivered_ns.store(block_end_ns, Ordering::Relaxed);
        }
        let discontinuities = self.reader.discontinuities();
        if discontinuities != self.seen_discontinuities {
            self.seen_discontinuities = discontinuities;
            self.primed = false;
        }
        self.watch_age(block_end_ns);
        let target = self.frames_for_ms(self.target_ms);
        let mut avail = self.reader.available_frames();
        let mut need = self.resampler.input_frames_next();
        if !self.primed {
            // The level counts the frames the device captured but has not delivered yet, so the
            // reserve is right at the first block whatever the packet phase is.
            let level = avail + self.undelivered_frames(block_end_ns);
            if level < target + need {
                self.silent(out);
                return;
            }
            self.reader.skip((level - target - need).min(avail));
            self.resampler.reset();
            self.pi.reset();
            self.level_ms = self.target_ms;
            self.primed = true;
            self.fade_in = true;
            avail = self.reader.available_frames();
            need = self.resampler.input_frames_next();
        } else if avail > self.frames_for_ms(self.target_ms + self.spec.overflow_ms) {
            self.reader.skip(avail.saturating_sub(target + need));
            self.stats.overflows.fetch_add(1, Ordering::Relaxed);
            self.pi.reset();
            avail = self.reader.available_frames();
        }
        if avail < need {
            self.stats.underruns.fetch_add(1, Ordering::Relaxed);
            self.grow_reserve();
            self.primed = false;
            self.silent(out);
            return;
        }
        let channels = self.channels;
        self.reader.read(&mut self.scratch[..need * channels]);
        let resampled = match (
            InterleavedSlice::new(&self.scratch[..need * channels], channels, need),
            InterleavedSlice::new_mut(out, channels, self.out_frames),
        ) {
            (Ok(input), Ok(mut output)) => self.resampler.process_into_buffer(&input, &mut output, None).is_ok(),
            _ => false,
        };
        if !resampled {
            // The sizes are right by construction, so this does not happen.
            self.silent(out);
            return;
        }
        if self.fade_in {
            self.fade_in = false;
            let step = self.fade_step;
            let mut gain = 0.0_f32;
            for frame in out.chunks_exact_mut(channels) {
                for sample in frame {
                    *sample *= gain;
                }
                gain += step;
            }
        }
        self.steer(block_end_ns);
    }

    /// Notes how old the newest packet is. A source that stopped is not one with long packets.
    fn watch_age(&mut self, block_end_ns: u64) {
        self.blocks += 1;
        if self.blocks.is_multiple_of(REPEAT_BLOCKS) {
            self.oldest_ms = [0.0, self.oldest_ms[0]];
        }
        #[expect(clippy::cast_precision_loss, reason = "nanoseconds stay far below 2^52")]
        let age_ms = self
            .reader
            .last_packet_end_ns()
            .map_or(0.0, |end| block_end_ns.saturating_sub(end) as f64 / 1e6);
        if age_ms + RESERVE_MARGIN_MS <= self.spec.max_target_ms {
            self.oldest_ms[0] = self.oldest_ms[0].max(age_ms);
        }
    }

    /// After an underrun: when it is the second within a second, the reserve grows to what the
    /// packets of this source need, and by [`RESERVE_STEP_MS`] at least: an output that takes much
    /// at once needs more than the age of a packet tells. It does not shrink again; a source that
    /// opens again starts from the usual reserve.
    fn grow_reserve(&mut self) {
        let repeats = self
            .last_underrun
            .is_some_and(|block| self.blocks - block <= REPEAT_BLOCKS);
        self.last_underrun = Some(self.blocks);
        if repeats {
            let needed = self.oldest_ms[0].max(self.oldest_ms[1]) + RESERVE_MARGIN_MS;
            self.target_ms = needed
                .max(self.target_ms + RESERVE_STEP_MS)
                .min(self.spec.max_target_ms);
            self.stats.reserve_ms.store(self.target_ms.to_bits(), Ordering::Relaxed);
        }
    }

    /// Nanoseconds the device has captured beyond the end of its newest packet: the time from
    /// that packet's end to the block's end, up to 20 ms, or up to a grown reserve. These frames
    /// are in flight, not lost.
    fn undelivered_ns(&self, block_end_ns: u64) -> u64 {
        let most = if self.target_ms > self.spec.target_ms {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "at most MAX_RESERVE_MS"
            )]
            let reserve = (self.target_ms * 1e6) as u64;
            reserve
        } else {
            UNDELIVERED_MAX_NS
        };
        self.reader
            .last_packet_end_ns()
            .map_or(0, |end| block_end_ns.saturating_sub(end).min(most))
    }

    fn undelivered_frames(&self, block_end_ns: u64) -> usize {
        #[expect(clippy::cast_precision_loss, reason = "nanoseconds stay far below 2^52")]
        let ms = self.undelivered_ns(block_end_ns) as f64 / 1e6;
        self.frames_for_ms(ms)
    }

    /// Updates the level from what is left in the ring, and the ratio from the level.
    fn steer(&mut self, block_end_ns: u64) {
        #[expect(
            clippy::cast_precision_loss,
            reason = "frame counts and nanoseconds stay far below 2^52"
        )]
        let raw_ms = (self.reader.available_frames() as f64 / self.rate) * 1000.0
            + self.undelivered_ns(block_end_ns) as f64 / 1e6;
        self.raw_ms = raw_ms;
        self.level_ms += self.level_alpha * (raw_ms - self.level_ms);
        let correction = self.pi.update((self.level_ms - self.target_ms) / 1000.0);
        // Out of bounds cannot happen: the correction is clamped well inside the allowed range.
        let _ = self.resampler.set_resample_ratio_relative(1.0 - correction, true);
        self.stats
            .drift_ppm
            .store((correction * 1e6).to_bits(), Ordering::Relaxed);
        self.stats.buffer_ms.store(self.level_ms.to_bits(), Ordering::Relaxed);
    }

    fn silent(&self, out: &mut [f32]) {
        out.fill(0.0);
        self.stats.silent_blocks.fetch_add(1, Ordering::Relaxed);
        if !self.primed {
            self.stats.buffer_ms.store(0.0_f64.to_bits(), Ordering::Relaxed);
        }
    }

    /// Forgets the level and starts again at the next block that has enough data.
    pub(crate) fn reset(&mut self) {
        self.primed = false;
        self.resampler.reset();
        self.pi.reset();
    }

    /// The unsmoothed level after the last block, for tests.
    #[cfg(test)]
    pub(crate) fn raw_level_ms(&self) -> f64 {
        self.raw_ms
    }
}

#[cfg(test)]
mod tests {
    use bridge_platform::{AudioFormat, AudioSink, FakeAudio, FakeScript, FakeSignal};

    use super::*;
    use crate::block::{BLOCK_FRAMES, BLOCK_NS as STEP_NS};

    const T0: u64 = 5_000_000_000;

    /// A fake device and a compensator on its ring, driven in 10 ms steps.
    struct Rig {
        fake: FakeAudio,
        comp: DriftCompensator,
        stats: Arc<InputStats>,
        step: u64,
        out: Vec<f32>,
    }

    impl Rig {
        fn new(script: FakeScript, offset_ns: u64) -> Self {
            let (sink, live) = AudioSink::new();
            let writer = sink.start(script.format);
            let reader = live.take_reader().expect("reader");
            let stats = Arc::new(InputStats::default());
            let comp = DriftCompensator::new(reader, Arc::clone(&stats)).expect("compensator");
            let channels = comp.channels();
            let mut fake = FakeAudio::new(writer, sink, script);
            fake.pump(T0 + offset_ns);
            Self {
                fake,
                comp,
                stats,
                step: 0,
                out: vec![0.0; BLOCK_FRAMES * channels],
            }
        }

        /// The time at the end of the next block.
        fn time(&self) -> u64 {
            T0 + (self.step + 1) * STEP_NS
        }

        /// One block. The output stays in `self.out`.
        fn block(&mut self) {
            let now = self.time();
            self.fake.pump(now);
            self.comp.render(now, &mut self.out);
            self.step += 1;
        }
    }

    fn constant(ppm: f64) -> FakeScript {
        FakeScript {
            signal: FakeSignal::Constant(0.25),
            drift_ppm: ppm,
            ..FakeScript::default()
        }
    }

    fn an_hour_within_five_milliseconds(ppm: f64) {
        let mut rig = Rig::new(constant(ppm), 3_700_000);
        let (mut lowest, mut highest) = (f64::MAX, f64::MIN);
        for block in 0..360_000_u32 {
            rig.block();
            if block >= 100 {
                for level in [rig.comp.raw_level_ms(), rig.stats.buffer_ms()] {
                    lowest = lowest.min(level);
                    highest = highest.max(level);
                }
            }
            if block == 60_000 {
                let measured = rig.stats.drift_ppm();
                assert!(
                    (measured - ppm).abs() <= 20.0,
                    "{measured} ppm measured at 600 s, expected {ppm}"
                );
            }
        }
        assert!(
            lowest >= 25.0 && highest <= 35.0,
            "level ran from {lowest} to {highest} ms"
        );
        assert_eq!(rig.stats.underruns(), 0);
        assert_eq!(rig.stats.overflows(), 0);
        assert!(
            rig.stats.silent_blocks() <= 5,
            "{} silent blocks",
            rig.stats.silent_blocks()
        );
    }

    #[test]
    fn an_hour_at_plus_200_ppm_keeps_the_reserve_within_5_ms() {
        an_hour_within_five_milliseconds(200.0);
    }

    #[test]
    fn an_hour_at_minus_200_ppm_keeps_the_reserve_within_5_ms() {
        an_hour_within_five_milliseconds(-200.0);
    }

    #[test]
    fn a_44100_hz_source_plays_1_khz_at_48_khz() {
        let script = FakeScript {
            format: AudioFormat::new(44_100, 1).expect("format"),
            signal: FakeSignal::Sine {
                hz: 1000.0,
                amplitude: 0.5,
            },
            ..FakeScript::default()
        };
        let mut rig = Rig::new(script, 3_700_000);
        let mut tail = Vec::new();
        for block in 0..6000 {
            rig.block();
            if block >= 5000 {
                tail.extend_from_slice(&rig.out);
            }
        }
        let crossings = tail.windows(2).filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0).count();
        assert!(crossings.abs_diff(10_000) <= 2, "{crossings} rising crossings in 10 s");
        #[expect(clippy::cast_precision_loss, reason = "a test with 480 000 samples")]
        let rms = (tail.iter().map(|sample| f64::from(*sample).powi(2)).sum::<f64>() / tail.len() as f64).sqrt();
        assert!((rms / 0.353_55 - 1.0).abs() < 0.01, "rms {rms}");
        assert_eq!(rig.stats.underruns(), 0);
    }

    #[test]
    fn a_stereo_44100_hz_source_keeps_both_channels() {
        let script = FakeScript {
            format: AudioFormat::new(44_100, 2).expect("format"),
            signal: FakeSignal::Constant(0.5),
            ..FakeScript::default()
        };
        let mut rig = Rig::new(script, 0);
        for _ in 0..300 {
            rig.block();
        }
        assert_eq!(rig.out.len(), 960);
        assert!(
            rig.out.iter().all(|sample| (sample - 0.5).abs() < 1e-3),
            "a constant stays constant"
        );
    }

    #[test]
    fn an_empty_ring_is_silence_and_primes_again() {
        let script = FakeScript {
            signal: FakeSignal::Sine {
                hz: 440.0,
                amplitude: 0.5,
            },
            ..FakeScript::default()
        };
        let mut rig = Rig::new(script, 3_700_000);
        let gap_from = T0 + 3_000_000_000;
        let gap_to = gap_from + 500_000_000;
        rig.fake.add_gap(gap_from, gap_to);
        let mut first_starved = None;
        let mut back_at = None;
        for _ in 0..600 {
            rig.block();
            let now = rig.time() - STEP_NS;
            let silent = rig.out.iter().all(|sample| *sample == 0.0);
            if now > gap_from && now <= gap_to + 30_000_000 && first_starved.is_none() && silent {
                first_starved = Some(now);
            }
            if first_starved.is_some() && now <= gap_to {
                assert!(silent, "sound inside the gap at {now}");
            }
            if now > gap_to && !silent && back_at.is_none() {
                back_at = Some(now);
            }
        }
        let back = back_at.expect("sound after the gap");
        assert!(
            back - gap_to <= 60_000_000,
            "back {} ms after the gap",
            (back - gap_to) / 1_000_000
        );
        assert_eq!(rig.stats.underruns(), 1);
        assert!(first_starved.is_some());
    }

    #[test]
    fn a_discontinuity_sets_the_reserve_again() {
        let mut rig = Rig::new(constant(0.0), 3_700_000);
        for _ in 0..300 {
            rig.block();
        }
        // The mixer stalls for 90 ms: the ring fills up to about 120 ms, still under the overflow
        // limit. Only the discontinuity makes the compensator start from the target again.
        rig.fake.pump(rig.time() + 90_000_000);
        rig.step += 9;
        rig.fake.mark_discontinuity();
        rig.block();
        assert!(rig.comp.raw_level_ms() < 40.0, "level {} ms", rig.comp.raw_level_ms());
        assert_eq!(rig.stats.overflows(), 0, "priming skipped it, not the overflow rule");
    }

    #[test]
    fn a_backlog_is_skipped_down_to_the_target() {
        let mut rig = Rig::new(constant(0.0), 3_700_000);
        // The device wrote 500 ms before the first block.
        rig.fake.pump(T0 + 500_000_000);
        rig.step = 50;
        for _ in 0..100 {
            rig.block();
        }
        assert!(rig.comp.raw_level_ms() <= 35.0, "level {} ms", rig.comp.raw_level_ms());
        assert_eq!(rig.stats.overflows(), 0);
    }

    #[test]
    fn an_overfull_ring_is_skipped_down_and_counted() {
        let mut rig = Rig::new(constant(0.0), 3_700_000);
        for _ in 0..300 {
            rig.block();
        }
        // 200 ms arrive at once.
        let now = rig.time();
        rig.fake.pump(now + 200_000_000);
        rig.step += 20;
        rig.block();
        assert_eq!(rig.stats.overflows(), 1);
        for _ in 0..10 {
            rig.block();
        }
        assert!(rig.comp.raw_level_ms() < 45.0, "level {} ms", rig.comp.raw_level_ms());
    }

    /// Where an impulse that a device captured at a known time comes out of the bus, through the
    /// compensator and `PcmSubscription::next_capture_ns`. Also measures the resampler's delay.
    #[test]
    fn an_impulse_comes_out_where_the_bus_says_it_was_captured() {
        use crate::pcm::PcmBus;

        let format = AudioFormat::new(48_000, 1).expect("format");
        let (sink, live) = AudioSink::new();
        let mut writer = sink.start(format);
        let reader = live.take_reader().expect("reader");
        let mut comp = DriftCompensator::new(reader, Arc::new(InputStats::default())).expect("compensator");
        let bus = PcmBus::new();
        let mut producer = bus.take_producer().expect("producer");
        let mut subscription = bus.subscribe(0, 0).expect("subscription");

        let frame_ns = |frame: u64| T0 + frame * 1_000_000 / 48;
        let impulse: u64 = 48_000 + 123;
        let packet = BLOCK_FRAMES as u64;
        let mut out = vec![0.0; BLOCK_FRAMES];
        let mut stereo = vec![0.0; BLOCK_FRAMES * 2];
        let mut read = vec![0.0; BLOCK_FRAMES * 2];
        let mut peak = (0.0_f32, 0_u64);
        for block in 0..300_u64 {
            // The device delivers the packet that ends with this block.
            let first = block * packet;
            let samples: Vec<f32> = (first..first + packet).map(|n| f32::from(n == impulse)).collect();
            writer.write(&samples, Some(frame_ns(first)));
            let block_end = T0 + (block + 1) * STEP_NS;
            comp.render(block_end, &mut out);
            for (frame, sample) in stereo.as_chunks_mut::<2>().0.iter_mut().zip(&out) {
                frame.fill(*sample);
            }
            assert_eq!(producer.push(&stereo, block_end), 0);
            let capture = subscription.next_capture_ns().expect("a block was pushed");
            let read_frames = subscription.read(&mut read);
            assert_eq!(read_frames.filled, 0);
            for (index, frame) in read.as_chunks::<2>().0.iter().enumerate() {
                if frame[0].abs() > peak.0 {
                    peak = (frame[0].abs(), capture + index as u64 * 1_000_000 / 48);
                }
            }
        }
        assert!(peak.0 > 0.3, "the impulse came out at {} of its height", peak.0);
        let captured = peak.1.abs_diff(frame_ns(impulse));
        assert!(
            captured <= 100_000,
            "the bus says the impulse was captured {captured} ns off"
        );
        // The resampler alone: half its taps, which the bus counts in its path delay.
        assert_eq!(comp.resampler.output_delay(), RESAMPLER_DELAY_FRAMES);
    }

    /// A source as PipeWire runs it: one packet of `cycle` frames each cycle, which ends one cycle
    /// before it arrives. Returns the underruns of the first two seconds, those of the ten seconds
    /// after them, and the reserve at the end.
    fn in_cycles(cycle: u64, late: Option<(u64, u64)>) -> (u64, u64, f64) {
        let format = AudioFormat::new(48_000, 1).expect("format");
        let (sink, live) = AudioSink::new();
        let mut writer = sink.start(format);
        let reader = live.take_reader().expect("reader");
        let stats = Arc::new(InputStats::default());
        let mut comp = DriftCompensator::new(reader, Arc::clone(&stats)).expect("compensator");
        let ns = |frames: u64| T0 + frames * 1_000_000 / 48;
        let packet = vec![0.25; usize::try_from(cycle).expect("small")];
        let mut out = vec![0.0; BLOCK_FRAMES];
        let (mut packets, mut early) = (0, 0);
        for block in 0..1200_u64 {
            let now = T0 + (block + 1) * STEP_NS;
            // From one block to another nothing arrives; then all of it does.
            let held = late.is_some_and(|(from, to)| (from..to).contains(&block));
            while !held && ns((packets + 2) * cycle) <= now {
                writer.write(&packet, Some(ns(packets * cycle)));
                packets += 1;
            }
            comp.render(now, &mut out);
            if block == 200 {
                early = stats.underruns();
            }
        }
        (early, stats.underruns() - early, comp.target_ms)
    }

    #[test]
    fn a_source_in_long_cycles_gets_a_reserve_that_covers_them() {
        for (cycle, needed) in [(1024, 42.6), (2048, 85.3)] {
            let (early, later, reserve) = in_cycles(cycle, None);
            assert!(
                early <= 4,
                "{early} underruns before the reserve fits cycles of {cycle}"
            );
            assert_eq!(later, 0, "underruns in cycles of {cycle}");
            assert!(
                reserve >= needed && reserve <= MAX_RESERVE_MS,
                "a reserve of {reserve} ms in cycles of {cycle}"
            );
        }
    }

    #[test]
    fn a_monitor_whose_output_takes_long_cycles_gets_a_reserve_that_covers_them() {
        for cycle in [1024_u64, 2048] {
            let (sink, live) = AudioSink::new();
            let mut writer = sink.start(AudioFormat::new(48_000, 1).expect("format"));
            let reader = live.take_reader().expect("reader");
            let stats = Arc::new(InputStats::default());
            let spec = CompensatorSpec::monitor(SAMPLE_RATE);
            let mut comp = DriftCompensator::with_spec(reader, Arc::clone(&stats), spec).expect("compensator");
            let block = vec![0.25; BLOCK_FRAMES];
            let mut out = vec![0.0; BLOCK_FRAMES];
            let (mut taken, mut rendered, mut early) = (0, 0, 0);
            for step in 1..=1200_u64 {
                let now = T0 + step * STEP_NS;
                writer.write(&block, Some(now - STEP_NS));
                while taken + cycle <= step * BLOCK_FRAMES as u64 {
                    taken += cycle;
                    while rendered < taken {
                        comp.render(now, &mut out);
                        rendered += BLOCK_FRAMES as u64;
                    }
                }
                if step == 200 {
                    early = stats.underruns();
                }
            }
            assert!(
                early <= 10,
                "{early} underruns before the reserve fits cycles of {cycle}"
            );
            assert_eq!(stats.underruns(), early, "underruns in cycles of {cycle}");
            assert!(stats.reserve_ms() <= 60.0, "a reserve of {} ms", stats.reserve_ms());
        }
    }

    #[test]
    fn the_reserve_stays_when_the_packets_are_short_or_late_only_once() {
        assert_eq!(in_cycles(480, None), (0, 0, 30.0));
        let (early, later, reserve) = in_cycles(480, Some((500, 506)));
        assert_eq!((early, later), (0, 1));
        assert!((reserve - 30.0).abs() < f64::EPSILON, "{reserve} ms");
    }

    #[test]
    fn the_controller_stays_inside_its_bounds() {
        let mut pi = PiController::default();
        for _ in 0..100_000 {
            assert!(pi.update(1.0).abs() <= MAX_CORRECTION);
        }
        pi.reset();
        assert!(pi.update(0.0).abs() < 1e-12);
    }

    /// A steady level through a compensator, then the ending a film's pause writes: a packet faded
    /// to zero and `silent` packets of silence. Returns the largest step between two samples of
    /// the output after the input settled. `shift` moves the phase of the ring.
    fn ending_step(silent: usize, shift: usize) -> f32 {
        const LEVEL: f32 = 0.5;
        let format = AudioFormat::new(48_000, 1).expect("format");
        let (sink, live) = AudioSink::new();
        let mut writer = sink.start(format);
        let reader = live.take_reader().expect("reader");
        let stats = Arc::new(InputStats::default());
        let mut comp = DriftCompensator::new(reader, stats).expect("compensator");
        let mut out = vec![0.0_f32; BLOCK_FRAMES];
        let mut heard: Vec<f32> = Vec::new();
        writer.write(&vec![LEVEL; 1440 + shift], None);
        let mut now = T0;
        for block in 0..40 {
            now += STEP_NS;
            writer.write(&[LEVEL; 480], None);
            comp.render(now, &mut out);
            if block >= 10 {
                heard.extend_from_slice(&out);
            }
        }
        // The ending: the sound at the next packet fades to zero, then silence.
        let mut fade = [LEVEL; 480];
        for (index, sample) in fade.iter_mut().enumerate() {
            *sample *= 1.0 - f32::from(u16::try_from(index + 1).expect("a packet")) / 480.0;
        }
        writer.write(&fade, None);
        for _ in 0..silent {
            writer.write(&[0.0; 480], None);
        }
        for _ in 0..12 {
            now += STEP_NS;
            comp.render(now, &mut out);
            heard.extend_from_slice(&out);
        }
        heard
            .windows(2)
            .map(|pair| (pair[1] - pair[0]).abs())
            .fold(0.0, f32::max)
    }

    #[test]
    fn a_faded_ending_with_two_silent_packets_leaves_no_step_whatever_the_phase_of_the_ring() {
        // A 480-frame fade falls 0.001 a sample. A cut at a level of 0.2, or 0.5, is a step of that size.
        for shift in (0..480).step_by(13) {
            let step = ending_step(2, shift);
            assert!(step < 0.01, "a step of {step} with the ring shifted by {shift}");
        }
    }

    #[test]
    fn an_ending_without_the_silent_packets_leaves_a_step_for_some_phase() {
        let worst = |silent: usize| {
            (0..480)
                .step_by(13)
                .map(|shift| ending_step(silent, shift))
                .fold(0.0, f32::max)
        };
        assert!(worst(0) > 0.02, "no silent packet: {}", worst(0));
        assert!(worst(1) > 0.02, "one silent packet: {}", worst(1));
    }
}
