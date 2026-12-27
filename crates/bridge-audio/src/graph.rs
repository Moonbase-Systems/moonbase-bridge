//! The mix graph: channels in Studio's order, then the master (D8).
//!
//! A graph is built off the mixer thread from a [`MixPlan`] and swapped in at a block boundary.
//! `process` allocates nothing: every buffer is made in `build_graph`.

use std::collections::HashMap;
use std::sync::Arc;

use bridge_contract::SourceId;
use bridge_project::{ChannelId, EffectId};

use crate::block::{BLOCK_FRAMES, CHANNELS, InputBlock};
use crate::delay::DelayLine;
use crate::effects::{EffectChain, ReductionCell, build_chain, latency_frames};
use crate::meter::{Meter, MeterBoard};
use crate::pan::{PanGains, pan_mono, pan_stereo};
use crate::pcm::BASE_LATENCY_FRAMES;
use crate::plan::{Chain, ChannelPlan, MixPlan, OverlayBusPlan};
use crate::ramp::Ramp;
use crate::sound::{MAX_HEARD_CHANNELS, pcm16};

/// Plan values are f64; the mixer works in f32.
#[expect(clippy::cast_possible_truncation, reason = "gains and pans fit f32")]
fn gain(value: f64) -> f32 {
    value as f32
}

/// Where one compressor of the graph publishes its reduction.
#[derive(Debug, Clone)]
pub(crate) struct ReductionMeter {
    pub(crate) chain: Chain,
    pub(crate) effect_id: EffectId,
    pub(crate) cell: ReductionCell,
}

/// A strip of the graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Strip {
    /// A channel by its place in the plan.
    Channel(usize),
    Overlay,
    Master,
}

/// The gains of a strip that change without a new graph. What a strip does not have is 1 or 0 and
/// is not read.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Levels {
    trim: f32,
    level: f32,
    pan: f32,
    mute: f32,
}

/// A channel whose sound is copied out: its place in the plan and the number of the hearing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Tap {
    pub(crate) channel: usize,
    pub(crate) id: u32,
}

/// Every heard channel of a graph.
pub(crate) type Taps = [Option<Tap>; MAX_HEARD_CHANNELS];

/// The gains of every strip of `plan`.
pub(crate) fn plan_levels(plan: &MixPlan) -> Vec<(Strip, Levels)> {
    let bus = |level: f64, mute: f64| Levels {
        trim: 1.0,
        level: gain(level),
        pan: 0.0,
        mute: gain(mute),
    };
    plan.channels
        .iter()
        .enumerate()
        .map(|(index, channel)| {
            let levels = Levels {
                trim: gain(channel.trim),
                level: gain(channel.fader),
                pan: gain(channel.pan),
                mute: gain(channel.mute),
            };
            (Strip::Channel(index), levels)
        })
        .chain([
            (Strip::Overlay, bus(plan.overlay.fader, plan.overlay.mute)),
            (Strip::Master, bus(plan.master.volume, plan.master.mute)),
        ])
        .collect()
}

/// One mixer channel: sources → trim → effects → fader → pan → mute → sends.
#[derive(Debug)]
pub(crate) struct ChannelStrip {
    id: ChannelId,
    /// Session slots, one per source that has one.
    inputs: Vec<usize>,
    /// The channel was in the previous graph. A new one fades in over 10 ms.
    carried: bool,
    trim: Ramp,
    effects: EffectChain,
    /// Frames the effects delay the sound by.
    latency: usize,
    /// Frames the program send is delayed by: what the channel lacks against the one with the most
    /// latency, and `syncOffsetMs`. Set by `build_graph`.
    program_delay: usize,
    /// Delays the program send only. The meter and the monitor send come before it.
    delay: DelayLine,
    fader: Ramp,
    pan: Ramp,
    pan_gains: PanGains,
    mute: Ramp,
    program_send: Ramp,
    monitor_send: Ramp,
    /// Reads the stereo output after the pan and the mute.
    meter: Meter,
    /// Channels of the last block after the effects. 0 before the first.
    width: usize,
    /// The number of the hearing when the channel is heard.
    tap: Option<u32>,
    /// The last block of a heard channel: mono, after the fader and the mute, before the pan.
    heard: Vec<f32>,
    /// Mono or stereo sum of the inputs, `BLOCK_FRAMES * 2` long.
    sum: Vec<f32>,
    /// Stereo after the pan.
    out: Vec<f32>,
}

impl ChannelStrip {
    fn new(plan: &ChannelPlan, slot_of: &HashMap<SourceId, usize>, previous: &[ChannelId]) -> Self {
        let carried = previous.contains(&plan.id);
        let mut mute = Ramp::new(if carried { gain(plan.mute) } else { 0.0 });
        mute.set(gain(plan.mute));
        Self {
            id: plan.id.clone(),
            inputs: plan
                .sources
                .iter()
                .filter_map(|source| slot_of.get(&source.source_id).copied())
                .collect(),
            carried,
            trim: Ramp::new(gain(plan.trim)),
            effects: build_chain(&plan.effects),
            latency: latency_frames(&plan.effects),
            program_delay: 0,
            // A carried channel takes the line of the old strip at the swap. A new one gets its
            // own in `align`.
            delay: DelayLine::empty(),
            fader: Ramp::new(gain(plan.fader)),
            pan: Ramp::new(gain(plan.pan)),
            pan_gains: PanGains::new(gain(plan.pan)),
            mute,
            program_send: Ramp::new(gain(plan.program_send)),
            monitor_send: Ramp::new(gain(plan.monitor_send)),
            meter: Meter::new(),
            width: 0,
            tap: None,
            heard: vec![0.0; BLOCK_FRAMES],
            sum: vec![0.0; BLOCK_FRAMES * CHANNELS],
            out: vec![0.0; BLOCK_FRAMES * CHANNELS],
        }
    }

    /// Takes the running values of the same channel in the old graph, so nothing jumps.
    fn adopt(&mut self, old: &mut Self) {
        self.trim.start_at(old.trim.current());
        self.fader.start_at(old.fader.current());
        self.pan.start_at(old.pan.current());
        self.mute.start_at(old.mute.current());
        self.program_send.start_at(old.program_send.current());
        self.monitor_send.start_at(old.monitor_send.current());
        self.effects.carry_from(&mut old.effects);
        // The window and the cell move; nothing is allocated.
        std::mem::swap(&mut self.meter, &mut old.meter);
        self.width = old.width;
        // The old strip's ring and its history come here, and the old strip keeps the empty line,
        // which leaves with the old graph. The delay glides to the new value.
        if old.delay.can_delay() {
            std::mem::swap(&mut self.delay, &mut old.delay);
        }
        self.delay.set(self.program_delay);
    }

    fn process(&mut self, inputs: &[InputBlock], program: &mut [f32], monitor: &mut [f32]) {
        let width = self.sum_inputs(inputs);
        self.trim.apply(&mut self.sum[..BLOCK_FRAMES * width], width);
        // A compressor makes a mono channel stereo, as Chrome's does: fader and pan see that.
        let width = self.effects.process(&mut self.sum, width);
        self.fader.apply(&mut self.sum[..BLOCK_FRAMES * width], width);
        if self.tap.is_some() {
            self.hear(width);
        }
        self.pan_into(width);
        self.mute.apply(&mut self.out, CHANNELS);
        // The meter tap: post-mute, pre-send (D10).
        self.meter.push(&self.out);
        // `sum` is free now: it takes the delayed copy for the program.
        self.delay.process(&self.out, &mut self.sum);
        self.program_send.add_scaled(&self.sum, program, CHANNELS);
        self.monitor_send.add_scaled(&self.out, monitor, CHANNELS);
    }

    /// Copies this block for the plugin: what the channel has before the pan, muted as the output
    /// is. A stereo channel is `(L + R) / 2`.
    fn hear(&mut self, width: usize) {
        if width == 1 {
            self.heard.copy_from_slice(&self.sum[..BLOCK_FRAMES]);
        } else {
            for (to, pair) in self.heard.iter_mut().zip(self.sum.as_chunks::<2>().0) {
                *to = f32::midpoint(pair[0], pair[1]);
            }
        }
        // A copy of the ramp: the output's own is applied after the pan.
        let mut mute = self.mute;
        mute.apply(&mut self.heard, 1);
    }

    /// Sums the live inputs into `sum`. The channel is stereo when any input is, and then a mono
    /// input goes to both sides, as Web Audio's "speakers" up-mix does. Returns 1 or 2.
    fn sum_inputs(&mut self, inputs: &[InputBlock]) -> usize {
        let live = |slot: &usize| inputs.get(*slot).filter(|input| input.channels != 0);
        let width = if self.inputs.iter().filter_map(live).any(|input| input.channels == 2) {
            2
        } else {
            1
        };
        let sum = &mut self.sum[..BLOCK_FRAMES * width];
        sum.fill(0.0);
        for input in self.inputs.iter().filter_map(live) {
            match (width, input.channels) {
                (2, 1) => {
                    for (frame, sample) in sum.as_chunks_mut::<2>().0.iter_mut().zip(&input.samples) {
                        frame[0] += sample;
                        frame[1] += sample;
                    }
                }
                _ => {
                    for (to, from) in sum.iter_mut().zip(&input.samples) {
                        *to += from;
                    }
                }
            }
        }
        width
    }

    /// Pans `sum` (mono or stereo) into the stereo `out`.
    fn pan_into(&mut self, width: usize) {
        let before = std::mem::replace(&mut self.width, width);
        if before != 0 && before != width {
            self.pan_across_width_change(width);
            return;
        }
        let sum = &self.sum[..BLOCK_FRAMES * width];
        if self.pan.is_steady() {
            self.pan_gains.set(self.pan.current());
            let gains = &self.pan_gains;
            if width == 1 {
                for (frame, sample) in self.out.as_chunks_mut::<2>().0.iter_mut().zip(sum) {
                    frame[0] = sample * gains.mono[0];
                    frame[1] = sample * gains.mono[1];
                }
            } else {
                let [ll, rl, lr, rr] = gains.stereo;
                for (frame, pair) in self.out.as_chunks_mut::<2>().0.iter_mut().zip(sum.as_chunks::<2>().0) {
                    frame[0] = pair[0] * ll + pair[1] * rl;
                    frame[1] = pair[0] * lr + pair[1] * rr;
                }
            }
            return;
        }
        // The pan moves: gains per sample, for the one block the ramp lasts.
        if width == 1 {
            for (frame, sample) in self.out.as_chunks_mut::<2>().0.iter_mut().zip(sum) {
                let (left, right) = pan_mono(*sample, self.pan.next());
                frame[0] = left;
                frame[1] = right;
            }
        } else {
            for (frame, pair) in self.out.as_chunks_mut::<2>().0.iter_mut().zip(sum.as_chunks::<2>().0) {
                let (left, right) = pan_stereo(pair[0], pair[1], self.pan.next());
                frame[0] = left;
                frame[1] = right;
            }
        }
    }

    /// The channel went from mono to stereo or back, for example because a compressor was added.
    /// The two pan laws differ by 3 dB at the centre, so this block goes from the law of the old
    /// width to that of the new one in a straight line.
    fn pan_across_width_change(&mut self, width: usize) {
        let sum = &self.sum[..BLOCK_FRAMES * width];
        #[expect(clippy::cast_precision_loss, reason = "at most 480")]
        let steps = BLOCK_FRAMES as f32;
        for (index, frame) in self.out.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let (left, right) = if width == 1 {
                (sum[index], sum[index])
            } else {
                (sum[index * 2], sum[index * 2 + 1])
            };
            let pan = self.pan.next();
            let (mono_left, mono_right) = pan_mono(f32::midpoint(left, right), pan);
            let (stereo_left, stereo_right) = pan_stereo(left, right, pan);
            #[expect(clippy::cast_precision_loss, reason = "at most 480")]
            let towards_new = (index + 1) as f32 / steps;
            let (new, old) = if width == 2 {
                ((stereo_left, stereo_right), (mono_left, mono_right))
            } else {
                ((mono_left, mono_right), (stereo_left, stereo_right))
            };
            frame[0] = old.0 * (1.0 - towards_new) + new.0 * towards_new;
            frame[1] = old.1 * (1.0 - towards_new) + new.1 * towards_new;
        }
    }
}

/// The master bus: effects → volume → mute.
#[derive(Debug)]
struct MasterStrip {
    effects: EffectChain,
    /// Frames the effects delay the sound by.
    latency: usize,
    volume: Ramp,
    mute: Ramp,
    /// Reads the program after the mute, before the clamp, as Studio's analyser does.
    meter: Meter,
}

/// The overlay bus: voices → effects → fader → mute → sends. The voices are summed by the mixer.
#[derive(Debug)]
struct OverlayStrip {
    effects: EffectChain,
    /// Frames the effects delay the sound by.
    latency: usize,
    fader: Ramp,
    mute: Ramp,
    program_send: Ramp,
    monitor_send: Ramp,
    /// Reads the stereo output after the mute, as a channel's meter does.
    meter: Meter,
    /// The bus after its chain, stereo.
    block: Vec<f32>,
}

impl OverlayStrip {
    fn new(plan: &OverlayBusPlan) -> Self {
        Self {
            effects: build_chain(&plan.effects),
            latency: latency_frames(&plan.effects),
            fader: Ramp::new(gain(plan.fader)),
            mute: Ramp::new(gain(plan.mute)),
            program_send: Ramp::new(gain(plan.program_send)),
            monitor_send: Ramp::new(gain(plan.monitor_send)),
            meter: Meter::new(),
            block: vec![0.0; BLOCK_FRAMES * CHANNELS],
        }
    }

    /// Takes the running values of the old graph's bus, so nothing jumps and a compressor or
    /// limiter keeps its tail.
    fn adopt(&mut self, old: &mut Self) {
        self.fader.start_at(old.fader.current());
        self.mute.start_at(old.mute.current());
        self.program_send.start_at(old.program_send.current());
        self.monitor_send.start_at(old.monitor_send.current());
        self.effects.carry_from(&mut old.effects);
        std::mem::swap(&mut self.meter, &mut old.meter);
    }

    /// Runs `voices` through the bus and adds the result to the program and the monitor. The
    /// bus runs on silence too, so the tails of its effects run out.
    fn process(&mut self, voices: &[f32], program: &mut [f32], monitor: &mut [f32]) {
        self.block.copy_from_slice(voices);
        self.effects.process(&mut self.block, CHANNELS);
        self.fader.apply(&mut self.block, CHANNELS);
        self.mute.apply(&mut self.block, CHANNELS);
        self.meter.push(&self.block);
        self.program_send.add_scaled(&self.block, program, CHANNELS);
        self.monitor_send.add_scaled(&self.block, monitor, CHANNELS);
    }
}

/// Every channel, the overlay bus and the master.
#[derive(Debug)]
pub(crate) struct MixGraph {
    channels: Vec<ChannelStrip>,
    overlay: OverlayStrip,
    master: MasterStrip,
}

/// Builds the graph for `plan`. Off the mixer thread: this allocates. Ramps start at their
/// targets, except that a channel not in `previous` fades in over 10 ms.
pub(crate) fn build_graph(plan: &MixPlan, slot_of: &HashMap<SourceId, usize>, previous: &[ChannelId]) -> MixGraph {
    let mut graph = MixGraph {
        channels: plan
            .channels
            .iter()
            .map(|channel| ChannelStrip::new(channel, slot_of, previous))
            .collect(),
        overlay: OverlayStrip::new(&plan.overlay),
        master: MasterStrip {
            effects: build_chain(&plan.master.effects),
            latency: latency_frames(&plan.master.effects),
            volume: Ramp::new(gain(plan.master.volume)),
            mute: Ramp::new(gain(plan.master.mute)),
            meter: Meter::new(),
        },
    };
    graph.align(plan);
    graph
}

/// Frames of `syncOffsetMs`: negative plays as 0, and the offset is at most one second.
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "0 to 48000")]
fn sync_frames(sync_offset_ms: f64) -> usize {
    let ms = if sync_offset_ms.is_nan() {
        0.0
    } else {
        sync_offset_ms.clamp(0.0, 1000.0)
    };
    (ms * 48.0).round() as usize
}

impl MixGraph {
    /// Sets the delay of every channel's program send, so that all of them come out of the chain
    /// when the slowest does, plus their own `syncOffsetMs`. The offset never counts in the
    /// latency of the mix. The overlay bus counts like a channel but needs no delay line: its
    /// voices start later instead (see [`Self::voice_wait_frames`]).
    fn align(&mut self, plan: &MixPlan) {
        let longest = self.longest_chain();
        for (strip, channel) in self.channels.iter_mut().zip(&plan.channels) {
            strip.program_delay = longest - strip.latency + sync_frames(channel.sync_offset_ms);
            if !strip.carried {
                strip.delay = DelayLine::new(strip.program_delay);
            }
        }
    }

    /// The longest chain among the channels and the overlay bus, in frames.
    fn longest_chain(&self) -> usize {
        self.channels
            .iter()
            .map(|channel| channel.latency)
            .chain([self.overlay.latency])
            .max()
            .unwrap_or(0)
    }

    /// Frames from a sample's capture to the bus when it plays through this graph, without
    /// `syncOffsetMs`: the longest chain and the master's.
    pub(crate) fn latency_frames(&self) -> usize {
        self.longest_chain() + self.master.latency
    }

    /// Frames a voice waits after the mixer takes its start, so that it meets the picture drawn
    /// at that moment: the sound of a picture's moment enters the bus `BASE_LATENCY_FRAMES` plus
    /// the longest chain later, and the overlay bus's own chain makes up part of that. The wait
    /// delays an overlay sound in the headphones by the same 30 to 80 ms, which is accepted.
    pub(crate) fn voice_wait_frames(&self) -> usize {
        BASE_LATENCY_FRAMES + self.longest_chain() - self.overlay.latency
    }

    /// Runs the gains of one strip to new targets, on the mixer thread.
    pub(crate) fn set_levels(&mut self, strip: Strip, levels: Levels) {
        match strip {
            Strip::Channel(index) => {
                if let Some(channel) = self.channels.get_mut(index) {
                    channel.trim.set(levels.trim);
                    channel.fader.set(levels.level);
                    channel.pan.set(levels.pan);
                    channel.mute.set(levels.mute);
                }
            }
            Strip::Overlay => {
                self.overlay.fader.set(levels.level);
                self.overlay.mute.set(levels.mute);
            }
            Strip::Master => {
                self.master.volume.set(levels.level);
                self.master.mute.set(levels.mute);
            }
        }
    }

    /// Copies the channels of `taps` from the next block on, and no others.
    pub(crate) fn set_taps(&mut self, taps: &Taps) {
        for (index, channel) in self.channels.iter_mut().enumerate() {
            channel.tap = taps.iter().flatten().find(|tap| tap.channel == index).map(|tap| tap.id);
        }
    }

    /// The last block of every heard channel, as 16 bit, with the number of its hearing.
    pub(crate) fn heard(&self, mut take: impl FnMut(u32, [i16; BLOCK_FRAMES])) {
        for channel in &self.channels {
            if let Some(id) = channel.tap {
                take(id, std::array::from_fn(|at| pcm16(channel.heard[at])));
            }
        }
    }

    /// The channels, for the control thread to keep for the next build.
    pub(crate) fn channel_ids(&self) -> Vec<ChannelId> {
        self.channels.iter().map(|channel| channel.id.clone()).collect()
    }

    /// Every compressor of every channel and of the master, for the readers of the reduction.
    pub(crate) fn reductions(&self) -> Vec<ReductionMeter> {
        let meter = |chain: Chain, effects: &EffectChain| {
            effects
                .reductions()
                .map(|(effect_id, cell)| ReductionMeter {
                    chain: chain.clone(),
                    effect_id: effect_id.clone(),
                    cell: cell.clone(),
                })
                .collect::<Vec<_>>()
        };
        let mut meters: Vec<ReductionMeter> = self
            .channels
            .iter()
            .flat_map(|channel| meter(Chain::Channel(channel.id.clone()), &channel.effects))
            .collect();
        meters.extend(meter(Chain::Master, &self.master.effects));
        meters.extend(meter(Chain::Overlay, &self.overlay.effects));
        meters
    }

    /// At a swap, on the mixer thread: ramps start at the old graph's values and run to the new
    /// targets, and effects carry their state. The overlay bus and the master always carry.
    pub(crate) fn adopt(&mut self, old: &mut Self) {
        for channel in self.channels.iter_mut().filter(|channel| channel.carried) {
            if let Some(before) = old.channels.iter_mut().find(|before| before.id == channel.id) {
                channel.adopt(before);
            }
        }
        self.overlay.adopt(&mut old.overlay);
        self.master.volume.start_at(old.master.volume.current());
        self.master.mute.start_at(old.master.mute.current());
        self.master.effects.carry_from(&mut old.master.effects);
        std::mem::swap(&mut self.master.meter, &mut old.master.meter);
    }

    /// Points the meters at the cells of `board`. Off the mixer thread, before the graph is queued.
    pub(crate) fn connect_meters(&mut self, board: &MeterBoard) {
        for channel in &mut self.channels {
            if let Some((_, cell)) = board.channels.iter().find(|(id, _)| *id == channel.id) {
                channel.meter.connect(Arc::clone(cell));
            }
        }
        self.overlay.meter.connect(Arc::clone(&board.overlay));
        self.master.meter.connect(Arc::clone(&board.master));
    }

    /// One block. `overlay` is the sum of the overlay voices, `program` and `monitor` are
    /// overwritten. All three are `BLOCK_FRAMES` interleaved stereo frames.
    pub(crate) fn process(&mut self, inputs: &[InputBlock], overlay: &[f32], program: &mut [f32], monitor: &mut [f32]) {
        program.fill(0.0);
        monitor.fill(0.0);
        for channel in &mut self.channels {
            channel.process(inputs, program, monitor);
        }
        // The overlay bus adds to the program before the master effects, as Studio's graph does.
        self.overlay.process(overlay, program, monitor);
        self.master.effects.process(program, CHANNELS);
        self.master.volume.apply(program, CHANNELS);
        self.master.mute.apply(program, CHANNELS);
        self.master.meter.push(program);
        // Chrome's destination clips at full scale.
        for sample in program.iter_mut() {
            *sample = if sample.is_nan() { 0.0 } else { sample.clamp(-1.0, 1.0) };
        }
        // Step H: the monitor ring push takes `monitor` as it is.
    }
}

#[cfg(test)]
mod tests {
    use bridge_contract::SourceId;

    use super::*;
    use crate::gain::db_to_gain;
    use crate::plan::{EffectParams, EffectPlan, MixPlan, SourcePlan};
    use crate::testing::{GUEST_SOURCE, HOST_SOURCE, fixture, fixture_with_effects, view};
    use bridge_project::{Compressor, EffectId};

    /// The host channel of the fixture alone, with explicit simple gains.
    fn host_plan() -> MixPlan {
        let mut plan = MixPlan::from_view(&view(&fixture(), 1)).expect("plan");
        plan.channels.truncate(1);
        plan.master.effects.clear();
        let channel = &mut plan.channels[0];
        channel.effects.clear();
        channel.trim = 1.0;
        channel.fader = 1.0;
        channel.pan = 0.0;
        channel.mute = 1.0;
        channel.program_send = 1.0;
        channel.monitor_send = 0.0;
        plan.master.volume = 1.0;
        plan.master.mute = 1.0;
        plan
    }

    fn slots() -> HashMap<SourceId, usize> {
        HashMap::from([(SourceId::from(HOST_SOURCE), 0), (SourceId::from(GUEST_SOURCE), 1)])
    }

    fn input(channels: usize, left: f32, right: f32) -> InputBlock {
        let mut block = InputBlock::EMPTY;
        block.channels = channels;
        if channels == 1 {
            // A mono block carries one sample per frame.
            block.samples[..BLOCK_FRAMES].fill(left);
        } else {
            for frame in block.samples.as_chunks_mut::<2>().0 {
                frame[0] = left;
                frame[1] = right;
            }
        }
        block
    }

    fn inputs(host: InputBlock, guest: InputBlock) -> Vec<InputBlock> {
        let mut all = vec![InputBlock::EMPTY; 4];
        all[0] = host;
        all[1] = guest;
        all
    }

    struct Out {
        program: Vec<f32>,
        monitor: Vec<f32>,
        /// What the overlay voices sum to. Silence unless a test sets it.
        overlay: Vec<f32>,
    }

    impl Out {
        fn new() -> Self {
            Self {
                program: vec![0.0; 960],
                monitor: vec![0.0; 960],
                overlay: vec![0.0; 960],
            }
        }

        /// The overlay voices sum to `value` on both sides.
        fn with_overlay(value: f32) -> Self {
            Self {
                overlay: vec![value; 960],
                ..Self::new()
            }
        }

        fn run(&mut self, graph: &mut MixGraph, inputs: &[InputBlock]) {
            graph.process(inputs, &self.overlay, &mut self.program, &mut self.monitor);
        }
    }

    fn close(value: f32, expected: f64, tolerance: f64) {
        assert!(
            (f64::from(value) - expected).abs() < tolerance,
            "{value} is not {expected}"
        );
    }

    #[test]
    fn gains_and_pan_match_studio_to_1e_6() {
        let mut plan = host_plan();
        let channel = &mut plan.channels[0];
        channel.trim = db_to_gain(3.0);
        channel.fader = db_to_gain(-6.0);
        channel.pan = 0.25;
        plan.master.volume = 0.8;
        let mut graph = build_graph(&plan, &slots(), &[]);
        let all = inputs(input(1, 0.5, 0.5), InputBlock::EMPTY);
        let mut out = Out::new();
        // The first block fades the new channel in.
        out.run(&mut graph, &all);
        out.run(&mut graph, &all);
        let common = 0.5 * db_to_gain(3.0) * db_to_gain(-6.0) * 0.8;
        let x = f64::midpoint(0.25, 1.0);
        for frame in out.program.as_chunks::<2>().0 {
            close(frame[0], common * (x * std::f64::consts::FRAC_PI_2).cos(), 1e-6);
            close(frame[1], common * (x * std::f64::consts::FRAC_PI_2).sin(), 1e-6);
        }
    }

    #[test]
    fn a_stereo_channel_pans_its_stereo_input() {
        let mut plan = host_plan();
        plan.channels[0].pan = -0.5;
        let mut graph = build_graph(&plan, &slots(), &[]);
        let all = inputs(input(2, 0.6, 0.2), InputBlock::EMPTY);
        let mut out = Out::new();
        out.run(&mut graph, &all);
        out.run(&mut graph, &all);
        let x = 0.5;
        close(
            out.program[0],
            0.6 + 0.2 * (x * std::f64::consts::FRAC_PI_2).cos(),
            1e-6,
        );
        close(out.program[1], 0.2 * (x * std::f64::consts::FRAC_PI_2).sin(), 1e-6);
    }

    #[test]
    fn mono_sources_are_upmixed_when_one_source_is_stereo() {
        let mut plan = host_plan();
        let second = SourcePlan {
            source_id: SourceId::from(GUEST_SOURCE),
            input: plan.channels[0].sources[0].input.clone(),
        };
        plan.channels[0].sources.push(second);
        let mut graph = build_graph(&plan, &slots(), &[]);
        let all = inputs(input(1, 0.5, 0.5), input(2, 0.2, 0.1));
        let mut out = Out::new();
        out.run(&mut graph, &all);
        out.run(&mut graph, &all);
        close(out.program[0], 0.7, 1e-6);
        close(out.program[1], 0.6, 1e-6);
    }

    fn steady(plan: &MixPlan, all: &[InputBlock]) -> (MixGraph, Out) {
        let mut graph = build_graph(plan, &slots(), &[]);
        let mut out = Out::new();
        out.run(&mut graph, all);
        out.run(&mut graph, all);
        (graph, out)
    }

    #[test]
    fn mute_ramps_to_silence_in_one_block() {
        let plan = host_plan();
        let all = inputs(input(1, 0.5, 0.5), InputBlock::EMPTY);
        let (mut old, mut out) = steady(&plan, &all);
        let ids = old.channel_ids();
        let mut muted = plan.clone();
        muted.channels[0].mute = 0.0;
        let mut graph = build_graph(&muted, &slots(), &ids);
        graph.adopt(&mut old);
        out.run(&mut graph, &all);
        assert!(out.program[0] > 0.34, "starts near the old level: {}", out.program[0]);
        assert!(out.program[958].abs() < 0.01 && out.program[0] > out.program[958]);
        out.run(&mut graph, &all);
        assert!(out.program.iter().all(|sample| *sample == 0.0), "exact zeros");
    }

    #[test]
    fn a_monitor_only_channel_stays_off_the_program() {
        let mut plan = host_plan();
        plan.channels[0].program_send = 0.0;
        plan.channels[0].monitor_send = 1.0;
        let all = inputs(input(1, 0.5, 0.5), InputBlock::EMPTY);
        let (_graph, out) = steady(&plan, &all);
        assert!(out.program.iter().all(|sample| *sample == 0.0));
        assert!(out.monitor[0] > 0.3, "the monitor hears it: {}", out.monitor[0]);
    }

    #[test]
    fn master_mute_and_volume() {
        let mut plan = host_plan();
        let all = inputs(input(1, 0.5, 0.5), InputBlock::EMPTY);
        let (mut old, mut out) = steady(&plan, &all);
        let full = out.program[0];
        let ids = old.channel_ids();
        plan.master.volume = 0.5;
        let mut half = build_graph(&plan, &slots(), &ids);
        half.adopt(&mut old);
        out.run(&mut half, &all);
        out.run(&mut half, &all);
        close(out.program[0], f64::from(full) * 0.5, 1e-6);
        plan.master.mute = 0.0;
        let mut muted = build_graph(&plan, &slots(), &ids);
        muted.adopt(&mut half);
        out.run(&mut muted, &all);
        out.run(&mut muted, &all);
        assert!(out.program.iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn the_program_is_clipped_at_full_scale() {
        let plan = host_plan();
        let all = inputs(input(1, 3.0, 3.0), InputBlock::EMPTY);
        let (_graph, out) = steady(&plan, &all);
        assert!(out.program.iter().all(|sample| (-1.0..=1.0).contains(sample)));
        assert!(out.program.contains(&1.0));
    }

    #[test]
    fn the_fader_ramps_from_the_old_graph() {
        let mut plan = host_plan();
        plan.channels[0].pan = -1.0;
        plan.channels[0].fader = db_to_gain(-6.0);
        let all = inputs(input(1, 0.5, 0.5), InputBlock::EMPTY);
        let (mut old, mut out) = steady(&plan, &all);
        let before = out.program[0];
        close(before, 0.5 * db_to_gain(-6.0), 1e-6);
        let ids = old.channel_ids();
        plan.channels[0].fader = 1.0;
        let mut graph = build_graph(&plan, &slots(), &ids);
        graph.adopt(&mut old);
        out.run(&mut graph, &all);
        assert!((out.program[0] - before).abs() < 0.001, "starts at the old gain");
        close(out.program[958], 0.5, 1e-6);
        let left: Vec<f32> = out.program.iter().copied().step_by(2).collect();
        assert!(left.windows(2).all(|pair| pair[0] <= pair[1]), "rises steadily");
    }

    #[test]
    fn a_new_channel_fades_in() {
        let plan = host_plan();
        let all = inputs(input(1, 0.5, 0.5), InputBlock::EMPTY);
        let mut graph = build_graph(&plan, &slots(), &[]);
        let mut out = Out::new();
        out.run(&mut graph, &all);
        assert!(out.program[0] < 0.01, "starts silent: {}", out.program[0]);
        let last = out.program[958];
        let steady = 0.5 * std::f64::consts::FRAC_1_SQRT_2;
        close(last, steady, 1e-6);
        out.run(&mut graph, &all);
        close(out.program[0], steady, 1e-6);
    }

    fn compressor_plan(threshold_db: f64, ratio: f64) -> EffectPlan {
        EffectPlan {
            id: EffectId::from("compressor"),
            params: EffectParams::Compressor(Compressor {
                threshold_db,
                knee_db: 0.0,
                ratio,
                attack_ms: 10.0,
                release_ms: 120.0,
                makeup_db: 0.0,
            }),
        }
    }

    #[test]
    fn effects_change_the_program() {
        let with = MixPlan::from_view(&view(&fixture_with_effects(), 1)).expect("plan");
        assert!(!with.channels[0].effects.is_empty() && !with.master.effects.is_empty());
        let mut without = with.clone();
        without.master.effects.clear();
        for channel in &mut without.channels {
            channel.effects.clear();
        }
        let all = inputs(input(1, 0.5, 0.5), input(2, 0.1, 0.2));
        let mut first = build_graph(&with, &slots(), &[]);
        let mut second = build_graph(&without, &slots(), &[]);
        let (mut a, mut b) = (Out::new(), Out::new());
        for _ in 0..30 {
            a.run(&mut first, &all);
            b.run(&mut second, &all);
        }
        // The high-pass of the host channel takes a constant out of the mix.
        let loudest = |out: &Out| out.program.iter().fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        assert!(loudest(&b) > 0.2, "the dry mix: {}", loudest(&b));
        assert!(
            loudest(&a) < loudest(&b) * 0.7,
            "{} against {}",
            loudest(&a),
            loudest(&b)
        );
    }

    #[test]
    fn a_compressor_makes_a_mono_channel_stereo() {
        let mut plan = host_plan();
        let all = inputs(input(1, 0.5, 0.5), InputBlock::EMPTY);
        let (_graph, dry) = steady(&plan, &all);
        close(dry.program[0], 0.5 * std::f64::consts::FRAC_1_SQRT_2, 1e-6);
        plan.channels[0].effects = vec![compressor_plan(0.0, 1.0)];
        let mut graph = build_graph(&plan, &slots(), &[]);
        let mut out = Out::new();
        for _ in 0..100 {
            out.run(&mut graph, &all);
        }
        // Chrome's compressor has two outputs, so the mono signal reaches the panner as stereo and
        // the centre pan is no longer -3 dB.
        for frame in out.program.as_chunks::<2>().0 {
            close(frame[0], 0.5, 1e-3);
            close(frame[1], 0.5, 1e-3);
        }
    }

    #[test]
    fn adding_a_compressor_does_not_step_the_pan() {
        let plan = host_plan();
        let all = inputs(input(1, 0.5, 0.5), InputBlock::EMPTY);
        let (mut old, mut out) = steady(&plan, &all);
        let before = out.program[958];
        let mut with = plan.clone();
        with.channels[0].effects = vec![compressor_plan(0.0, 1.0)];
        let mut graph = build_graph(&with, &slots(), &old.channel_ids());
        graph.adopt(&mut old);
        out.run(&mut graph, &all);
        // The compressor delays its signal by 6 ms, so the first 288 frames are the fading dry
        // mix. Their panning goes from the mono law to the stereo law without a step.
        let mut last = before;
        let mut largest = 0.0_f32;
        for frame in out.program.as_chunks::<2>().0.iter().take(280) {
            largest = largest.max((frame[0] - last).abs());
            last = frame[0];
        }
        assert!(largest < 0.01, "largest step {largest}");
    }

    #[test]
    fn a_stereo_input_after_a_mono_one_does_not_step_the_pan() {
        let plan = host_plan();
        let mono = inputs(input(1, 0.4, 0.4), InputBlock::EMPTY);
        let mut graph = build_graph(&plan, &slots(), &[]);
        let mut out = Out::new();
        for _ in 0..3 {
            out.run(&mut graph, &mono);
        }
        let before = out.program[958];
        out.run(&mut graph, &inputs(input(2, 0.4, 0.4), InputBlock::EMPTY));
        let mut last = before;
        let mut largest = 0.0_f32;
        for frame in out.program.as_chunks::<2>().0 {
            largest = largest.max((frame[0] - last).abs());
            last = frame[0];
        }
        assert!(largest < 0.01, "largest step {largest}");
    }

    /// The overlay bus alone: no channel plays, and the bus has no effect, unity gain and the
    /// sends to the program only.
    fn overlay_plan() -> MixPlan {
        let mut plan = host_plan();
        plan.channels.clear();
        plan.overlay.effects.clear();
        plan.overlay.fader = 1.0;
        plan.overlay.mute = 1.0;
        plan.overlay.program_send = 1.0;
        plan.overlay.monitor_send = 0.0;
        plan
    }

    fn silence() -> Vec<InputBlock> {
        vec![InputBlock::EMPTY; 4]
    }

    /// Two blocks of a steady graph, so every ramp has settled.
    fn settled(plan: &MixPlan, mut out: Out) -> (MixGraph, Out) {
        let mut graph = build_graph(plan, &slots(), &[]);
        out.run(&mut graph, &silence());
        out.run(&mut graph, &silence());
        (graph, out)
    }

    #[test]
    fn the_overlay_fader_scales_the_voices() {
        let mut plan = overlay_plan();
        plan.overlay.fader = db_to_gain(-6.0);
        let (_graph, out) = settled(&plan, Out::with_overlay(0.5));
        for sample in &out.program {
            close(*sample, 0.5 * db_to_gain(-6.0), 1e-6);
        }
        assert!(
            out.monitor.iter().all(|sample| sample.to_bits() == 0),
            "no monitor send"
        );
    }

    #[test]
    fn the_overlay_mute_ramps_to_silence_in_one_block() {
        let plan = overlay_plan();
        let (mut old, mut out) = settled(&plan, Out::with_overlay(0.5));
        close(out.program[0], 0.5, 1e-6);
        let mut muted = plan.clone();
        muted.overlay.mute = 0.0;
        let mut graph = build_graph(&muted, &slots(), &[]);
        graph.adopt(&mut old);
        out.run(&mut graph, &silence());
        assert!(out.program[0] > 0.49, "starts at the old level: {}", out.program[0]);
        assert!(out.program[958].abs() < 0.01);
        out.run(&mut graph, &silence());
        assert!(out.program.iter().all(|sample| sample.to_bits() == 0), "exact zeros");
    }

    #[test]
    fn the_overlay_sends_pick_the_program_and_the_monitor() {
        let mut plan = overlay_plan();
        plan.overlay.program_send = 0.0;
        plan.overlay.monitor_send = 1.0;
        let (_graph, out) = settled(&plan, Out::with_overlay(0.25));
        assert!(
            out.program.iter().all(|sample| sample.to_bits() == 0),
            "off the program"
        );
        close(out.monitor[0], 0.25, 1e-6);
        plan.overlay.program_send = 1.0;
        let (_graph, out) = settled(&plan, Out::with_overlay(0.25));
        close(out.program[0], 0.25, 1e-6);
        close(out.monitor[0], 0.25, 1e-6);
    }

    #[test]
    fn the_overlay_sends_follow_monitoring_and_solo_of_the_document() {
        let route = |edit: &dyn Fn(&mut serde_json::Value)| {
            let mut doc = fixture();
            edit(crate::testing::mixer(&mut doc));
            let plan = MixPlan::from_view(&view(&doc, 1)).expect("plan");
            (plan.overlay.program_send, plan.overlay.monitor_send)
        };
        // The fixture's bus is solo, with `monitor-and-output`.
        assert_eq!(route(&|_| {}), (1.0, 1.0));
        assert_eq!(
            route(&|mixer| mixer["overlay"]["monitoring"] = "off".into()),
            (1.0, 1.0)
        );
        assert_eq!(
            route(&|mixer| {
                mixer["overlay"]["solo"] = false.into();
                mixer["overlay"]["monitoring"] = "off".into();
            }),
            (1.0, 0.0)
        );
        // A channel with solo takes a bus without solo off the monitor.
        assert_eq!(
            route(&|mixer| {
                mixer["overlay"]["solo"] = false.into();
                mixer["channels"][0]["solo"] = true.into();
            }),
            (1.0, 0.0)
        );
        assert_eq!(
            route(&|mixer| mixer["overlay"]["monitoring"] = "monitor".into()),
            (0.0, 1.0)
        );
    }

    #[test]
    fn a_compressor_on_the_overlay_reports_under_the_overlay_chain() {
        let plan = MixPlan::from_view(&view(&fixture_with_effects(), 1)).expect("plan");
        let graph = build_graph(&plan, &slots(), &[]);
        let overlay: Vec<_> = graph
            .reductions()
            .into_iter()
            .filter(|meter| meter.chain == Chain::Overlay)
            .collect();
        assert_eq!(overlay.len(), 1);
        assert_eq!(
            overlay[0].effect_id,
            EffectId::from("00000000-0000-4000-8000-000000000015")
        );
    }

    #[test]
    fn the_overlay_compressor_works_on_the_voices() {
        let mut plan = overlay_plan();
        plan.overlay.effects = vec![compressor_plan(-20.0, 20.0)];
        let mut graph = build_graph(&plan, &slots(), &[]);
        let mut out = Out::with_overlay(0.5);
        for _ in 0..60 {
            out.run(&mut graph, &silence());
        }
        // 0.5 is 14 dB over the threshold. Chrome's compressor adds make-up gain by itself, so
        // the level falls by less than the reduction, but it falls.
        assert!(out.program[958] < 0.45, "{}", out.program[958]);
        let cells = graph.reductions();
        assert!(cells[0].cell.load() < -5.0, "{}", cells[0].cell.load());
    }

    #[test]
    fn the_overlay_passes_the_master_volume_mute_and_effects() {
        let mut plan = overlay_plan();
        plan.master.volume = 0.5;
        let (_graph, out) = settled(&plan, Out::with_overlay(0.5));
        close(out.program[0], 0.25, 1e-6);
        plan.master.volume = 1.0;
        plan.master.effects = vec![compressor_plan(-20.0, 20.0)];
        let mut graph = build_graph(&plan, &slots(), &[]);
        let mut out = Out::with_overlay(0.5);
        for _ in 0..60 {
            out.run(&mut graph, &silence());
        }
        assert!(
            out.program[958] < 0.45,
            "the master compressor works on it: {}",
            out.program[958]
        );
        plan.master.effects.clear();
        plan.master.mute = 0.0;
        let (_graph, out) = settled(&plan, Out::with_overlay(0.5));
        assert!(
            out.program.iter().all(|sample| sample.to_bits() == 0),
            "the master mute"
        );
        assert!(out.monitor.iter().all(|sample| sample.to_bits() == 0));
    }

    #[test]
    fn the_overlay_is_added_to_the_channels_before_the_clip() {
        let mut plan = host_plan();
        plan.overlay.effects.clear();
        plan.overlay.fader = 1.0;
        plan.overlay.mute = 1.0;
        plan.overlay.program_send = 1.0;
        let all = inputs(input(1, 0.5, 0.5), InputBlock::EMPTY);
        let mut graph = build_graph(&plan, &slots(), &[]);
        let mut out = Out::with_overlay(0.9);
        out.run(&mut graph, &all);
        out.run(&mut graph, &all);
        // 0.9 and the host's 0.5 at -3 dB add to more than full scale, and the clamp comes after.
        assert!(out.program.iter().all(|sample| sample.to_bits() == 1.0_f32.to_bits()));
    }

    #[test]
    fn the_overlay_meter_reads_the_bus_after_the_mute() {
        use crate::meter::MeterBoard;
        let plan = overlay_plan();
        let board = MeterBoard::for_plan(&plan, None);
        let mut graph = build_graph(&plan, &slots(), &[]);
        graph.connect_meters(&board);
        let mut out = Out::with_overlay(0.5);
        out.run(&mut graph, &silence());
        out.run(&mut graph, &silence());
        let levels = board.take(0, 0, 0);
        assert!(
            (levels.overlay.peak_db + 6.02).abs() < 0.1,
            "{}",
            levels.overlay.peak_db
        );
        assert!(levels.master.peak_db > -7.0, "the master hears it too");
    }

    #[test]
    fn a_swap_keeps_the_overlay_compressor_state() {
        let mut plan = overlay_plan();
        plan.overlay.effects = vec![compressor_plan(-20.0, 20.0)];
        let mut old = build_graph(&plan, &slots(), &[]);
        let mut out = Out::with_overlay(0.5);
        for _ in 0..60 {
            out.run(&mut old, &silence());
        }
        let before = out.program.clone();
        let mut graph = build_graph(&plan, &slots(), &[]);
        graph.adopt(&mut old);
        out.run(&mut graph, &silence());
        assert!(
            out.program
                .iter()
                .zip(&before)
                .all(|(after, before)| (after - before).abs() < 1e-4),
            "the compressor goes on where it was"
        );
    }

    // --- Step K: delays for effects and syncOffsetMs -----------------------------------------

    fn limiter_plan(lookahead_ms: f64) -> EffectPlan {
        EffectPlan {
            id: EffectId::from("limiter"),
            params: EffectParams::Limiter(bridge_project::Limiter {
                ceiling_db: -1.0,
                release_ms: 80.0,
                lookahead_ms,
            }),
        }
    }

    /// Both channels of the fixture with plain gains, both on the program and the monitor. The
    /// host has no effects. The guest has a compressor that does nothing and a 5 ms limiter, which
    /// delay it by 288 + 240 frames.
    fn two_plan() -> MixPlan {
        let mut plan = MixPlan::from_view(&view(&fixture(), 1)).expect("plan");
        plan.master.effects.clear();
        plan.overlay.effects.clear();
        plan.master.volume = 1.0;
        plan.master.mute = 1.0;
        for channel in &mut plan.channels {
            channel.effects.clear();
            channel.trim = 1.0;
            channel.fader = 1.0;
            channel.pan = 0.0;
            channel.mute = 1.0;
            channel.program_send = 1.0;
            channel.monitor_send = 1.0;
            channel.sync_offset_ms = 0.0;
        }
        plan.channels[1].effects = vec![compressor_plan(0.0, 1.0), limiter_plan(5.0)];
        plan
    }

    /// Input blocks: a mono impulse of 0.5 at `host` and `guest` frames, or silence.
    fn impulses(host: Option<usize>, guest: Option<usize>) -> Vec<InputBlock> {
        let one = |at: Option<usize>| {
            let mut block = input(1, 0.0, 0.0);
            if let Some(at) = at {
                block.samples[at] = 0.5;
            }
            block
        };
        inputs(one(host), one(guest))
    }

    /// Runs `blocks` blocks, with the impulses in block `at`. Returns the frames with sound in
    /// the program and in the monitor.
    fn heard(
        graph: &mut MixGraph,
        blocks: usize,
        at: usize,
        host: Option<usize>,
        guest: Option<usize>,
    ) -> (Vec<usize>, Vec<usize>) {
        let mut out = Out::new();
        let (mut program, mut monitor) = (Vec::new(), Vec::new());
        for block in 0..blocks {
            let all = if block == at {
                impulses(host, guest)
            } else {
                impulses(None, None)
            };
            out.run(graph, &all);
            for (frame, (pair, mon)) in out
                .program
                .as_chunks::<2>()
                .0
                .iter()
                .zip(out.monitor.as_chunks::<2>().0)
                .enumerate()
            {
                if pair[0] != 0.0 || pair[1] != 0.0 {
                    program.push(block * BLOCK_FRAMES + frame);
                }
                if mon[0] != 0.0 || mon[1] != 0.0 {
                    monitor.push(block * BLOCK_FRAMES + frame);
                }
            }
        }
        (program, monitor)
    }

    #[test]
    fn channels_with_other_effects_come_out_at_the_same_sample() {
        let plan = two_plan();
        let mut graph = build_graph(&plan, &slots(), &[]);
        assert_eq!(graph.latency_frames(), 528);
        // Fed at the same sample, both leave 528 frames later: one frame has sound, not two.
        let (program, monitor) = heard(&mut graph, 8, 3, Some(100), Some(100));
        assert_eq!(program, [3 * BLOCK_FRAMES + 100 + 528]);
        // The monitor is not delayed: the host (no effects) is heard at once, the guest through
        // its own effects as it always was.
        assert_eq!(monitor, [3 * BLOCK_FRAMES + 100, 3 * BLOCK_FRAMES + 100 + 528]);
    }

    #[test]
    fn sync_offset_moves_the_program_exactly_and_not_the_monitor() {
        let mut plan = two_plan();
        plan.channels[1].effects.clear();
        let base = {
            let mut graph = build_graph(&plan, &slots(), &[]);
            assert_eq!(graph.latency_frames(), 0);
            heard(&mut graph, 40, 3, Some(100), None)
        };
        plan.channels[0].sync_offset_ms = 200.0;
        let mut graph = build_graph(&plan, &slots(), &[]);
        assert_eq!(graph.latency_frames(), 0, "the offset is not latency");
        let moved = heard(&mut graph, 40, 3, Some(100), None);
        assert_eq!(base.0, [3 * BLOCK_FRAMES + 100]);
        assert_eq!(moved.0, [3 * BLOCK_FRAMES + 100 + 9_600]);
        assert_eq!(moved.1, base.1, "the monitor is the same");
        // 1000 ms is the most; more is cut to it.
        plan.channels[0].sync_offset_ms = 5_000.0;
        let mut graph = build_graph(&plan, &slots(), &[]);
        let (program, _) = heard(&mut graph, 140, 3, Some(100), None);
        assert_eq!(program, [3 * BLOCK_FRAMES + 100 + 48_000]);
    }

    #[test]
    fn a_negative_offset_plays_as_zero() {
        let mut plan = two_plan();
        let all = impulses(Some(100), Some(7));
        let mut zero = build_graph(&plan, &slots(), &[]);
        let mut negative = {
            plan.channels[0].sync_offset_ms = -100.0;
            plan.channels[1].sync_offset_ms = f64::NAN;
            build_graph(&plan, &slots(), &[])
        };
        let (mut a, mut b) = (Out::new(), Out::new());
        for block in 0..6 {
            let silent = impulses(None, None);
            let inputs = if block == 2 { &all } else { &silent };
            a.run(&mut zero, inputs);
            b.run(&mut negative, inputs);
            assert_eq!(a.program, b.program);
            assert_eq!(a.monitor, b.monitor);
        }
    }

    #[test]
    fn the_overlay_chain_counts_as_a_channel_in_the_alignment() {
        let mut plan = two_plan();
        plan.channels[1].effects.clear();
        plan.overlay.effects = vec![limiter_plan(10.0)];
        plan.master.effects = vec![limiter_plan(2.0)];
        let mut graph = build_graph(&plan, &slots(), &[]);
        // The overlay's 480 frames count with the channels', the master's 96 come after them.
        assert_eq!(graph.latency_frames(), 480 + 96);
        // A voice waits the 1472 frames of a captured sound's way to the bus, plus what the
        // chains of the channels add, less what the overlay's own chain adds.
        assert_eq!(graph.voice_wait_frames(), 1_472);
        plan.channels[0].effects = vec![compressor_plan(0.0, 1.0)];
        graph = build_graph(&plan, &slots(), &[]);
        assert_eq!(graph.latency_frames(), 480 + 96);
        assert_eq!(graph.voice_wait_frames(), 1_472);
        plan.overlay.effects.clear();
        graph = build_graph(&plan, &slots(), &[]);
        assert_eq!(graph.latency_frames(), 288 + 96);
        assert_eq!(graph.voice_wait_frames(), 1_472 + 288);
        // The channel without effects is delayed by the 288 the host chain has.
        let (program, _) = heard(&mut graph, 8, 3, None, Some(100));
        assert_eq!(program, [3 * BLOCK_FRAMES + 100 + 288 + 96]);
    }

    /// A 100 Hz sine into both channels, `blocks` blocks from block `from`.
    fn sine_inputs(block: usize) -> Vec<InputBlock> {
        let mut one = input(1, 0.0, 0.0);
        for (frame, sample) in one.samples[..BLOCK_FRAMES].iter_mut().enumerate() {
            #[expect(clippy::cast_precision_loss, reason = "small")]
            let n = (block * BLOCK_FRAMES + frame) as f64;
            #[expect(clippy::cast_possible_truncation, reason = "a sample is f32")]
            let value = (0.5 * (2.0 * std::f64::consts::PI * 100.0 * n / 48_000.0).sin()) as f32;
            *sample = value;
        }
        inputs(one, InputBlock::EMPTY)
    }

    fn largest_step(samples: &[f32]) -> f32 {
        samples
            .windows(2)
            .map(|pair| (pair[1] - pair[0]).abs())
            .fold(0.0, f32::max)
    }

    #[test]
    fn changing_the_offset_makes_no_step() {
        for offset_ms in [200.0, 203.0, 207.5] {
            let mut plan = two_plan();
            plan.channels[1].effects.clear();
            let mut old = build_graph(&plan, &slots(), &[]);
            let mut out = Out::new();
            let mut left = Vec::new();
            let mut block = 0;
            for _ in 0..30 {
                out.run(&mut old, &sine_inputs(block));
                left.extend(out.program.iter().step_by(2));
                block += 1;
            }
            let steady = largest_step(&left);
            plan.channels[0].sync_offset_ms = offset_ms;
            let mut graph = build_graph(&plan, &slots(), &old.channel_ids());
            graph.adopt(&mut old);
            left.clear();
            for _ in 0..80 {
                out.run(&mut graph, &sine_inputs(block));
                left.extend(out.program.iter().step_by(2));
                block += 1;
            }
            // The first 200 ms are the delay line reading its own silence: the signal goes to
            // zero over the crossfade. The step stays within twice the sine's own.
            assert!(
                largest_step(&left) <= steady * 2.0,
                "{offset_ms} ms: largest step {} against {steady}",
                largest_step(&left)
            );
        }
    }

    #[test]
    fn a_swap_every_block_changes_nothing() {
        let mut plan = two_plan();
        plan.channels[0].sync_offset_ms = 37.0;
        plan.overlay.effects = vec![limiter_plan(5.0)];
        let mut straight = build_graph(&plan, &slots(), &[]);
        let mut swapped = build_graph(&plan, &slots(), &[]);
        let (mut a, mut b) = (Out::new(), Out::new());
        for block in 0..120 {
            let mut all = sine_inputs(block);
            all[1] = all[0].clone();
            a.run(&mut straight, &all);
            let mut next = build_graph(&plan, &slots(), &swapped.channel_ids());
            next.adopt(&mut swapped);
            swapped = next;
            b.run(&mut swapped, &all);
            let same = |x: &[f32], y: &[f32]| x.iter().zip(y).all(|(x, y)| x.to_bits() == y.to_bits());
            assert!(same(&a.program, &b.program), "program, block {block}");
            assert!(same(&a.monitor, &b.monitor), "monitor, block {block}");
        }
    }

    #[test]
    fn a_swap_with_a_new_offset_and_a_new_latency_allocates_nothing() {
        use crate::test_alloc::assert_no_alloc;
        let mut plan = two_plan();
        let mut old = build_graph(&plan, &slots(), &[]);
        let mut out = Out::new();
        for block in 0..30 {
            out.run(&mut old, &sine_inputs(block));
        }
        // The guest loses its effects (so the host is delayed less), the host gets an offset.
        plan.channels[1].effects.clear();
        plan.channels[0].sync_offset_ms = 120.0;
        let mut next = build_graph(&plan, &slots(), &old.channel_ids());
        let blocks: Vec<Vec<InputBlock>> = (30..90)
            .map(|block| {
                let mut all = sine_inputs(block);
                all[1] = all[0].clone();
                all
            })
            .collect();
        assert_no_alloc(|| {
            next.adopt(&mut old);
            for all in &blocks {
                out.run(&mut next, all);
            }
        });
        // The ring went to the new graph; the old one holds the empty line.
        assert!(next.channels.iter().all(|channel| channel.delay.can_delay()));
        assert!(old.channels.iter().all(|channel| !channel.delay.can_delay()));
    }

    #[test]
    fn the_meter_reads_before_the_delay() {
        use crate::meter::MeterBoard;
        let mut plan = two_plan();
        plan.channels[0].sync_offset_ms = 500.0;
        let board = MeterBoard::for_plan(&plan, None);
        let mut graph = build_graph(&plan, &slots(), &[]);
        graph.connect_meters(&board);
        let mut out = Out::new();
        for block in 0..3 {
            let mut all = sine_inputs(block);
            all[1] = InputBlock::EMPTY;
            out.run(&mut graph, &all);
        }
        let levels = board.take(0, 0, 0);
        assert!(levels.channels[0].peak_db > -12.0, "{:?}", levels.channels[0]);
        assert!(
            out.program.iter().all(|sample| *sample == 0.0),
            "the program is still silent"
        );
    }
}
