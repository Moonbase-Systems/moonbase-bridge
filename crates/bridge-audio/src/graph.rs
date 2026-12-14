//! The mix graph: channels in Studio's order, then the master (D8).
//!
//! A graph is built off the mixer thread from a [`MixPlan`] and swapped in at a block boundary.
//! `process` allocates nothing: every buffer is made in `build_graph`.

use std::collections::HashMap;

use bridge_contract::SourceId;
use bridge_project::ChannelId;

use crate::block::{BLOCK_FRAMES, CHANNELS, InputBlock};
use crate::effects::{EffectChain, build_chain};
use crate::pan::{PanGains, pan_mono, pan_stereo};
use crate::plan::{ChannelPlan, MixPlan};
use crate::ramp::Ramp;

/// Plan values are f64; the mixer works in f32.
#[expect(clippy::cast_possible_truncation, reason = "gains and pans fit f32")]
fn gain(value: f64) -> f32 {
    value as f32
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
    fader: Ramp,
    pan: Ramp,
    pan_gains: PanGains,
    mute: Ramp,
    program_send: Ramp,
    monitor_send: Ramp,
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
            fader: Ramp::new(gain(plan.fader)),
            pan: Ramp::new(gain(plan.pan)),
            pan_gains: PanGains::new(gain(plan.pan)),
            mute,
            program_send: Ramp::new(gain(plan.program_send)),
            monitor_send: Ramp::new(gain(plan.monitor_send)),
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
    }

    fn process(&mut self, inputs: &[InputBlock], program: &mut [f32], monitor: &mut [f32]) {
        let width = self.sum_inputs(inputs);
        let used = BLOCK_FRAMES * width;
        self.trim.apply(&mut self.sum[..used], width);
        self.effects.process(&mut self.sum[..used], width);
        self.fader.apply(&mut self.sum[..used], width);
        self.pan_into(width);
        self.mute.apply(&mut self.out, CHANNELS);
        // Step G: meter tap here (post-mute, pre-send), D10.
        // Step K: program delay line for syncOffsetMs > 0 here.
        self.program_send.add_scaled(&self.out, program, CHANNELS);
        self.monitor_send.add_scaled(&self.out, monitor, CHANNELS);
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
}

/// The master bus: effects → volume → mute.
#[derive(Debug)]
struct MasterStrip {
    effects: EffectChain,
    volume: Ramp,
    mute: Ramp,
}

/// Every channel and the master.
#[derive(Debug)]
pub(crate) struct MixGraph {
    channels: Vec<ChannelStrip>,
    master: MasterStrip,
}

/// Builds the graph for `plan`. Off the mixer thread: this allocates. Ramps start at their
/// targets, except that a channel not in `previous` fades in over 10 ms.
pub(crate) fn build_graph(plan: &MixPlan, slot_of: &HashMap<SourceId, usize>, previous: &[ChannelId]) -> MixGraph {
    MixGraph {
        channels: plan
            .channels
            .iter()
            .map(|channel| ChannelStrip::new(channel, slot_of, previous))
            .collect(),
        master: MasterStrip {
            effects: build_chain(&plan.master.effects),
            volume: Ramp::new(gain(plan.master.volume)),
            mute: Ramp::new(gain(plan.master.mute)),
        },
    }
}

impl MixGraph {
    /// The channels, for the control thread to keep for the next build.
    pub(crate) fn channel_ids(&self) -> Vec<ChannelId> {
        self.channels.iter().map(|channel| channel.id.clone()).collect()
    }

    /// At a swap, on the mixer thread: ramps start at the old graph's values and run to the new
    /// targets, and effects carry their state. The master always carries.
    pub(crate) fn adopt(&mut self, old: &mut Self) {
        for channel in self.channels.iter_mut().filter(|channel| channel.carried) {
            if let Some(before) = old.channels.iter_mut().find(|before| before.id == channel.id) {
                channel.adopt(before);
            }
        }
        self.master.volume.start_at(old.master.volume.current());
        self.master.mute.start_at(old.master.mute.current());
        self.master.effects.carry_from(&mut old.master.effects);
    }

    /// One block. `program` and `monitor` are `BLOCK_FRAMES` interleaved stereo frames, overwritten.
    pub(crate) fn process(&mut self, inputs: &[InputBlock], program: &mut [f32], monitor: &mut [f32]) {
        program.fill(0.0);
        monitor.fill(0.0);
        for channel in &mut self.channels {
            channel.process(inputs, program, monitor);
        }
        // Step J: the overlay bus (fader, mute, sends) adds here.
        self.master.effects.process(program, CHANNELS);
        self.master.volume.apply(program, CHANNELS);
        self.master.mute.apply(program, CHANNELS);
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
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::gain::db_to_gain;
    use crate::plan::{MixPlan, SourcePlan};
    use crate::testing::{GUEST_SOURCE, HOST_SOURCE, fixture, view};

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
    }

    impl Out {
        fn new() -> Self {
            Self {
                program: vec![0.0; 960],
                monitor: vec![0.0; 960],
            }
        }

        fn run(&mut self, graph: &mut MixGraph, inputs: &[InputBlock]) {
            graph.process(inputs, &mut self.program, &mut self.monitor);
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

    #[test]
    fn effects_are_bypassed() {
        let with = MixPlan::from_view(&view(&fixture(), 1)).expect("plan");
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
        for _ in 0..3 {
            a.run(&mut first, &all);
            b.run(&mut second, &all);
            assert_eq!(a.program, b.program);
            assert_eq!(a.monitor, b.monitor);
        }
    }
}
