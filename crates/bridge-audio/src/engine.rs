//! The state of the mixer thread: due blocks from the media clock, input compensators, the
//! graph, and the push into the `PcmBus`.
//!
//! [`MixerCore::run_due`] is the only real-time entry point. It allocates nothing, takes no lock
//! and logs nothing. New graphs and inputs arrive through an `rtrb` queue and the old ones leave
//! through another, so they are built and freed on the control thread.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use bridge_platform::AudioWriter;

use crate::block::{BLOCK_FRAMES, BLOCK_NS, CHANNELS, InputBlock, MAX_CATCH_UP, MAX_INPUTS};
use crate::drift::DriftCompensator;
use crate::graph::{Levels, MixGraph, Strip, Taps};
use crate::pcm::{BASE_LATENCY_FRAMES, PcmProducer};
use crate::sound::SoundBlock;
use crate::voices::VoiceBank;

/// Capacity of both queues.
pub(crate) const QUEUE_CAPACITY: usize = 64;

/// From the control thread to the mixer.
#[derive(Debug)]
pub(crate) enum Command {
    /// The graph to play, or none.
    Graph(Option<Box<MixGraph>>),
    /// The compensator of a session slot, or none.
    Input {
        slot: usize,
        input: Option<Box<DriftCompensator>>,
    },
    /// New gains of one strip of the graph queued last. Nothing is built and nothing is freed.
    Levels { strip: Strip, levels: Levels },
    /// Which channels of that graph are copied out.
    Taps(Taps),
}

/// From the mixer back to the control thread, to be freed there.
#[derive(Debug)]
#[expect(dead_code, reason = "held only so that it is dropped on the control thread")]
pub(crate) enum Garbage {
    Graph(Box<MixGraph>),
    Input(Box<DriftCompensator>),
}

/// The monitor's ring, handed to the mixer by the monitor thread. The command queue above has one
/// producer, the control thread, so the monitor has a pair of its own.
#[derive(Debug)]
pub(crate) struct MonitorPort {
    /// The writer of the ring to fill, or `None` to stop writing. Capacity 4.
    pub(crate) rings: rtrb::Consumer<Option<Box<AudioWriter>>>,
    /// The writer the mixer let go of, to be freed on the monitor thread. Capacity 4.
    pub(crate) garbage: rtrb::Producer<Box<AudioWriter>>,
}

/// What the mixer counts and the control thread reads.
#[derive(Debug, Default)]
pub(crate) struct MixCounters {
    pub(crate) blocks: AtomicU64,
    /// The nominal end of the newest block on the media clock: what "now" is for a reading of the
    /// meters, in a mixer that runs on virtual time too.
    pub(crate) now_ns: AtomicU64,
    pub(crate) late_blocks: AtomicU64,
    pub(crate) pcm_overflow_frames: AtomicU64,
    /// Like `pcm_overflow_frames`, for the recorder's bus.
    pub(crate) record_overflow_frames: AtomicU64,
    pub(crate) panics: AtomicU64,
    /// The mixer lost its graph after a panic: the control thread builds and sends it again.
    pub(crate) rebuild: AtomicBool,
}

pub(crate) struct MixerCore {
    commands: rtrb::Consumer<Command>,
    garbage: rtrb::Producer<Garbage>,
    graph: Option<Box<MixGraph>>,
    inputs: Vec<Option<Box<DriftCompensator>>>,
    blocks: Vec<InputBlock>,
    program: Vec<f32>,
    monitor: Vec<f32>,
    pcm: PcmProducer,
    /// The recorder's bus. It gets the same blocks as `pcm`, and what it loses is counted apart.
    record: Option<PcmProducer>,
    /// The queue of the heard channels. Full means a block is dropped, never waited for.
    sound: Option<rtrb::Producer<SoundBlock>>,
    start_ns: Option<u64>,
    produced: u64,
    counters: Arc<MixCounters>,
    /// The slot of the diagnostic tone, added to the program after the master.
    tone_slot: Option<usize>,
    monitor_port: Option<MonitorPort>,
    /// The overlay voices. They keep time in every block, also while no graph plays them.
    voices: Option<VoiceBank>,
    /// Frames a voice waits after its start, from the graph that plays.
    voice_wait: usize,
    /// What the overlay bus gets while there are no voices.
    silence: Vec<f32>,
    /// The ring of the monitor mix. Full means frames are dropped, never waited for.
    monitor_writer: Option<Box<AudioWriter>>,
    /// Makes the next `run_due` panic, for the test of the panic guard.
    #[cfg(test)]
    pub(crate) panic_next: bool,
    /// Every block of the program, when a test wants to look at the sound.
    #[cfg(test)]
    pub(crate) tap: Option<Vec<f32>>,
}

impl std::fmt::Debug for MixerCore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MixerCore")
            .field("produced", &self.produced)
            .finish_non_exhaustive()
    }
}

impl MixerCore {
    pub(crate) fn new(
        commands: rtrb::Consumer<Command>,
        garbage: rtrb::Producer<Garbage>,
        pcm: PcmProducer,
        counters: Arc<MixCounters>,
        tone_slot: Option<usize>,
    ) -> Self {
        Self {
            commands,
            garbage,
            graph: None,
            inputs: (0..MAX_INPUTS).map(|_| None).collect(),
            blocks: vec![InputBlock::EMPTY; MAX_INPUTS],
            program: vec![0.0; BLOCK_FRAMES * CHANNELS],
            monitor: vec![0.0; BLOCK_FRAMES * CHANNELS],
            pcm,
            record: None,
            sound: None,
            start_ns: None,
            produced: 0,
            counters,
            tone_slot,
            monitor_port: None,
            voices: None,
            voice_wait: BASE_LATENCY_FRAMES,
            silence: vec![0.0; BLOCK_FRAMES * CHANNELS],
            monitor_writer: None,
            #[cfg(test)]
            panic_next: false,
            #[cfg(test)]
            tap: None,
        }
    }

    /// Lets the monitor thread hand rings to this mixer.
    pub(crate) fn with_monitor(mut self, port: MonitorPort) -> Self {
        self.monitor_port = Some(port);
        self
    }

    /// Gives the mixer a second bus for the recorder. It gets every block the first one gets.
    pub(crate) fn with_record(mut self, record: PcmProducer) -> Self {
        self.record = Some(record);
        self
    }

    /// Gives the mixer the queue for the sound of single channels.
    pub(crate) fn with_sound(mut self, sound: rtrb::Producer<SoundBlock>) -> Self {
        self.sound = Some(sound);
        self
    }

    /// Gives the mixer the overlay voices.
    pub(crate) fn with_voices(mut self, bank: VoiceBank) -> Self {
        self.voices = Some(bank);
        self
    }

    /// Makes every block that is due at `now_ns` on the media clock. A late wake-up changes when
    /// blocks are made, not how many.
    pub(crate) fn run_due(&mut self, now_ns: u64) {
        #[cfg(test)]
        assert!(!std::mem::take(&mut self.panic_next), "a test makes the mixer panic");
        self.drain_commands();
        self.swap_monitor_ring();
        let start = *self.start_ns.get_or_insert(now_ns);
        let due = now_ns.saturating_sub(start) / BLOCK_NS;
        if due.saturating_sub(self.produced) > MAX_CATCH_UP {
            // Far behind: the missing blocks are not made. The writer fills them with silence.
            self.counters
                .late_blocks
                .fetch_add(due - self.produced - 1, Ordering::Relaxed);
            self.produced = due - 1;
        }
        while self.produced < due {
            let block_end = start + (self.produced + 1) * BLOCK_NS;
            self.make_block(block_end);
            self.counters.now_ns.store(block_end, Ordering::Relaxed);
            self.produced += 1;
            self.counters.blocks.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Commands waiting for the next `run_due`.
    #[cfg(test)]
    pub(crate) fn queued_commands(&self) -> usize {
        self.commands.slots()
    }

    /// The nominal end of the next block on the media clock. Zero before the first `run_due`.
    pub(crate) fn next_due_ns(&self) -> u64 {
        self.start_ns.map_or(0, |start| start + (self.produced + 1) * BLOCK_NS)
    }

    fn make_block(&mut self, block_end_ns: u64) {
        for (input, block) in self.inputs.iter_mut().zip(&mut self.blocks) {
            match input {
                Some(compensator) => {
                    compensator.render(block_end_ns, &mut block.samples);
                    block.channels = compensator.channels();
                }
                None => block.channels = 0,
            }
        }
        // The voices play on whether or not there is a graph: without one they are not heard, but
        // they keep their time.
        let overlay = match self.voices.as_mut() {
            Some(bank) => bank.render(self.voice_wait),
            None => &self.silence,
        };
        if let Some(graph) = self.graph.as_mut() {
            graph.process(&self.blocks, overlay, &mut self.program, &mut self.monitor);
            if let Some(queue) = self.sound.as_mut() {
                let number = self.produced;
                graph.heard(|tap, samples| {
                    let _ = queue.push(SoundBlock { tap, number, samples });
                });
            }
        } else {
            // Nothing is loaded: the monitor must not repeat its last block.
            self.program.fill(0.0);
            self.monitor.fill(0.0);
        }
        self.add_test_tone();
        #[cfg(test)]
        if let Some(tap) = self.tap.as_mut() {
            tap.extend_from_slice(&self.program);
        }
        let lost = self.pcm.push(&self.program, block_end_ns);
        if lost > 0 {
            self.counters
                .pcm_overflow_frames
                .fetch_add(lost as u64, Ordering::Relaxed);
        }
        if let Some(record) = self.record.as_mut() {
            let lost = record.push(&self.program, block_end_ns);
            if lost > 0 {
                self.counters
                    .record_overflow_frames
                    .fetch_add(lost as u64, Ordering::Relaxed);
            }
        }
        self.push_monitor(block_end_ns);
    }

    /// Sends the monitor mix to its ring, clamped like the program. A full ring drops frames.
    fn push_monitor(&mut self, block_end_ns: u64) {
        let Some(writer) = self.monitor_writer.as_mut() else {
            return;
        };
        for sample in &mut self.monitor {
            *sample = if sample.is_nan() { 0.0 } else { sample.clamp(-1.0, 1.0) };
        }
        writer.write(&self.monitor, Some(block_end_ns.saturating_sub(BLOCK_NS)));
    }

    /// Takes the newest ring the monitor thread sent, as long as the garbage queue has room for
    /// the writer that leaves.
    fn swap_monitor_ring(&mut self) {
        let Some(port) = self.monitor_port.as_mut() else {
            return;
        };
        while port.garbage.slots() > 0 {
            let Ok(next) = port.rings.pop() else {
                return;
            };
            if let Some(old) = std::mem::replace(&mut self.monitor_writer, next) {
                let _ = port.garbage.push(old);
            }
        }
    }

    /// Adds the diagnostic tone to the program, after the master, and clamps the sum.
    fn add_test_tone(&mut self) {
        let Some(block) = self.tone_slot.and_then(|slot| self.blocks.get(slot)) else {
            return;
        };
        if block.channels == 0 {
            return;
        }
        let stereo = block.channels > 1;
        for (index, frame) in self.program.as_chunks_mut::<CHANNELS>().0.iter_mut().enumerate() {
            let (left, right) = if stereo {
                (block.samples[index * 2], block.samples[index * 2 + 1])
            } else {
                (block.samples[index], block.samples[index])
            };
            frame[0] = (frame[0] + left).clamp(-1.0, 1.0);
            frame[1] = (frame[1] + right).clamp(-1.0, 1.0);
        }
    }

    /// Tells both buses how late a sample is when it reaches them.
    fn set_latency_frames(&self, frames: usize) {
        self.pcm.set_latency_frames(frames);
        if let Some(record) = self.record.as_ref() {
            record.set_latency_frames(frames);
        }
    }

    /// Applies what the control thread queued, as long as the garbage queue has room for what
    /// that replaces.
    fn drain_commands(&mut self) {
        while self.garbage.slots() > 0 {
            let Ok(command) = self.commands.pop() else {
                return;
            };
            match command {
                Command::Graph(Some(mut new)) => {
                    if let Some(old) = self.graph.as_mut() {
                        new.adopt(old);
                    }
                    // What the reader of the bus needs to know the capture time of a frame.
                    self.set_latency_frames(BASE_LATENCY_FRAMES + new.latency_frames());
                    self.voice_wait = new.voice_wait_frames();
                    if let Some(old) = self.graph.replace(new) {
                        let _ = self.garbage.push(Garbage::Graph(old));
                    }
                }
                Command::Graph(None) => {
                    self.set_latency_frames(BASE_LATENCY_FRAMES);
                    self.voice_wait = BASE_LATENCY_FRAMES;
                    if let Some(old) = self.graph.take() {
                        let _ = self.garbage.push(Garbage::Graph(old));
                    }
                }
                Command::Levels { strip, levels } => {
                    if let Some(graph) = self.graph.as_mut() {
                        graph.set_levels(strip, levels);
                    }
                }
                Command::Taps(taps) => {
                    if let Some(graph) = self.graph.as_mut() {
                        graph.set_taps(&taps);
                    }
                }
                Command::Input { slot, input } => {
                    if let Some(place) = self.inputs.get_mut(slot)
                        && let Some(old) = std::mem::replace(place, input)
                    {
                        let _ = self.garbage.push(Garbage::Input(old));
                    }
                }
            }
        }
    }

    /// After a caught panic: every compensator starts again, the graph goes to the garbage, and
    /// the control thread is asked to send it again from the mix plan (D14).
    pub(crate) fn recover_after_panic(&mut self) {
        for input in self.inputs.iter_mut().flatten() {
            input.reset();
        }
        // The desk hears that every voice stopped, so what Studio shows is true.
        if let Some(bank) = self.voices.as_mut() {
            bank.abort_all();
        }
        self.set_latency_frames(BASE_LATENCY_FRAMES);
        self.voice_wait = BASE_LATENCY_FRAMES;
        if let Some(old) = self.graph.take() {
            // Dropped here when the queue is full. This path is rare, and not real-time.
            let _ = self.garbage.push(Garbage::Graph(old));
        }
        self.counters.rebuild.store(true, Ordering::Relaxed);
    }
}
