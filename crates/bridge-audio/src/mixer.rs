//! The mixer: its threads and the handle the rest of Bridge holds.
//!
//! Five thread names belong to the program mix: `audio-mix` (this module, real time),
//! `audio-control` (this module, builds graphs and logs), `audio-monitor` (this module, opens the
//! headphone output), `audio-sessions` (the `AudioManager`) and, in tests, `audio-fake`.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use bridge_contract::{AudioLevels, EffectReduction, SourceError, SourceId, SourceRecovered};
use bridge_platform::{AudioKey, AudioManager, LoopbackState, MediaClock, PageSound, pro_audio_thread};
use bridge_project::EffectId;
use bridge_session::{LiveMix, ProgramView};
use tokio::sync::{mpsc, watch};

use crate::block::MAX_INPUTS;
use crate::control::{AudioReports, Control};
use crate::drift::InputStats;
use crate::engine::{MixCounters, MixerCore, QUEUE_CAPACITY};
use crate::graph::ReductionMeter;
use crate::meter::MeterBoard;
use crate::monitor::{MonitorConfig, MonitorControl, MonitorStats, UNKNOWN_LATENCY_NS};
use crate::pcm::{PcmBus, PcmProducer};
use crate::plan::Chain;
use crate::sound::{ChannelSound, QUEUE_BLOCKS};
use crate::voices::VoiceBank;

/// How often the control thread looks at the view and the sessions.
const CONTROL_INTERVAL: Duration = Duration::from_millis(50);
/// How often the control thread looks for live values between two passes: one block.
const LIVE_INTERVAL: Duration = Duration::from_millis(10);
/// How often the monitor thread looks at the view, the clients and its output.
const MONITOR_INTERVAL: Duration = Duration::from_millis(50);
/// The shortest nap of the mixer thread.
const MIN_SLEEP: Duration = Duration::from_millis(1);

/// What the mixer tells Studio about audio sources, as `source.error` and `source.recovered`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioSourceEvent {
    /// A source cannot play.
    Error(SourceError),
    /// A source that failed plays again.
    Recovered(SourceRecovered),
}

/// What the mixer needs.
#[derive(Debug)]
pub struct MixerConfig {
    /// What Program shows.
    pub view: watch::Receiver<ProgramView>,
    /// What `mixer.set` changed over the document.
    pub live: watch::Receiver<LiveMix>,
    /// Audio capture sessions.
    pub sessions: Arc<AudioManager>,
    /// Where the program mix goes.
    pub pcm: PcmBus,
    /// A second bus with the same mix and the same capture times, for the recorder. It has its
    /// own reader and its own overflow count, so neither side can hold the other back. `None`:
    /// no recorder.
    pub record: Option<PcmBus>,
    /// Where source problems go.
    pub events: Option<mpsc::UnboundedSender<AudioSourceEvent>>,
    /// Diagnostic tone added to the program after the master, regardless of the document
    /// (`--audio-test-tone`).
    pub test_tone: Option<AudioKey>,
    /// The headphone monitor Bridge plays. `None`: the browser plays it.
    pub monitor: Option<MonitorConfig>,
    /// Where system audio reports a fallback on plain loopback (the same state the session
    /// factory was given). Channels with system audio then leave the monitor.
    pub loopback: LoopbackState,
    /// The overlay voices, from the overlay desk. `None`: the overlay bus plays silence.
    pub voices: Option<VoiceBank>,
    /// Whether web pages have sound.
    pub pages: PageSound,
    /// Whether anybody needs the sound: a Studio is connected, or a stream or a recording is on.
    /// While it is `false` the mixer lets go of every source, so no microphone stays open. `None`:
    /// always.
    pub attended: Option<watch::Receiver<bool>>,
}

/// The sources with a session and how their rings do.
pub(crate) type SourceList = Vec<(SourceId, Arc<InputStats>)>;

/// Counters of the running mixer. Clones share them.
#[derive(Debug, Clone, Default)]
pub struct MixStats {
    pub(crate) counters: Arc<MixCounters>,
    pub(crate) sources: Arc<Mutex<SourceList>>,
    /// Where the compressors of the running graph publish their reduction. Only the control thread
    /// and readers lock it; the mixer only stores into the cells.
    pub(crate) reductions: Arc<Mutex<Vec<ReductionMeter>>>,
    /// The level cells of the running graph. Like `reductions`, locked only by the control thread
    /// and the reader, never by the mixer.
    pub(crate) meters: Arc<Mutex<Option<MeterBoard>>>,
    /// Blocks made when [`Self::take_levels`] last ran.
    levels_at: Arc<AtomicU64>,
    /// The sound of single channels, for who asked to hear them.
    pub(crate) sound: ChannelSound,
    /// Set once by [`Mixer::spawn`] when the mixer has a monitor.
    monitor: Arc<OnceLock<MonitorStats>>,
}

/// How one source's ring is doing.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceMixStats {
    /// The source.
    pub source_id: SourceId,
    /// Measured device clock offset against the media clock, in ppm. Positive: the device is faster.
    pub drift_ppm: f64,
    /// Smoothed level of the source's ring, in milliseconds.
    pub buffer_ms: f64,
}

/// The gain reduction of one compressor.
#[derive(Debug, Clone, PartialEq)]
pub struct CompressorReduction {
    /// The chain the compressor is in.
    pub chain: Chain,
    /// The compressor.
    pub effect_id: EffectId,
    /// Reduction now, in dB, 0 or less.
    pub db: f64,
}

impl MixStats {
    /// The counters of the monitor. `None` when this mixer has none.
    pub fn monitor(&self) -> Option<MonitorStats> {
        self.monitor.get().cloned()
    }

    /// The sound of single channels: say which with [`ChannelSound::hear`], then read them.
    pub fn sound(&self) -> ChannelSound {
        self.sound.clone()
    }

    /// Blocks made.
    pub fn blocks(&self) -> u64 {
        self.counters.blocks.load(Ordering::Relaxed)
    }

    /// Blocks skipped because the mixer woke up far too late.
    pub fn late_blocks(&self) -> u64 {
        self.counters.late_blocks.load(Ordering::Relaxed)
    }

    /// Panics the mixer caught and recovered from.
    pub fn panics(&self) -> u64 {
        self.counters.panics.load(Ordering::Relaxed)
    }

    /// Frames of the program that did not fit into the `PcmBus`.
    pub fn pcm_overflow_frames(&self) -> u64 {
        self.counters.pcm_overflow_frames.load(Ordering::Relaxed)
    }

    /// Frames of the program that did not fit into the recorder's `PcmBus`.
    pub fn record_overflow_frames(&self) -> u64 {
        self.counters.record_overflow_frames.load(Ordering::Relaxed)
    }

    /// The gain reduction of every compressor in the running graph. Empty without a document.
    pub fn reductions(&self) -> Vec<CompressorReduction> {
        let meters = self
            .reductions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        meters
            .iter()
            .map(|meter| CompressorReduction {
                chain: meter.chain.clone(),
                effect_id: meter.effect_id.clone(),
                db: f64::from(meter.cell.load()),
            })
            .collect()
    }

    /// The meters since the last call, which resets the peaks, so one caller only. `None` without
    /// a document, and when the mixer made no block since the last call. The compressor
    /// reductions are those of [`Self::reductions`], the overlay bus's included.
    pub fn take_levels(&self) -> Option<AudioLevels> {
        let blocks = self.blocks();
        if self.levels_at.swap(blocks, Ordering::Relaxed) == blocks {
            return None;
        }
        let mut levels = self
            .meters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()?
            .take(
                self.counters.now_ns.load(Ordering::Relaxed),
                MediaClock::now_ns(),
                self.monitor()
                    .map_or(UNKNOWN_LATENCY_NS, |monitor| monitor.latency_ns()),
            );
        levels.reductions = self
            .reductions()
            .into_iter()
            .map(|reduction| EffectReduction {
                effect_id: reduction.effect_id.to_string(),
                db: reduction.db,
            })
            .collect();
        Some(levels)
    }

    /// Drift and reserve of every source that has a session.
    pub fn sources(&self) -> Vec<SourceMixStats> {
        let sources = self.sources.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        sources
            .iter()
            .map(|(source_id, stats)| SourceMixStats {
                source_id: source_id.clone(),
                drift_ppm: stats.drift_ppm(),
                buffer_ms: stats.buffer_ms(),
            })
            .collect()
    }
}

/// The running mixer. Dropping it stops its threads and waits for them.
#[derive(Debug)]
pub struct Mixer {
    stop: Arc<AtomicBool>,
    mix: Option<JoinHandle<()>>,
    control: Option<JoinHandle<()>>,
    monitor: Option<JoinHandle<()>>,
    stats: MixStats,
}

/// One pass of the mixer thread, guarded: a panic is counted and the mixer starts again from the
/// plan (D14).
pub(crate) fn run_guarded(core: &mut MixerCore, counters: &MixCounters, now_ns: u64) {
    if catch_unwind(AssertUnwindSafe(|| core.run_due(now_ns))).is_err() {
        counters.panics.fetch_add(1, Ordering::Relaxed);
        core.recover_after_panic();
    }
}

/// The mixer's end of the recorder's bus.
fn take_record_producer(bus: &PcmBus) -> std::io::Result<PcmProducer> {
    bus.take_producer()
        .ok_or_else(|| std::io::Error::other("the recorder's PcmBus already has a mixer"))
}

impl Mixer {
    /// Starts `audio-mix`, `audio-control` and, with a monitor, `audio-monitor`. An error when the bus already has a mixer.
    pub fn spawn(config: MixerConfig) -> std::io::Result<Self> {
        let MixerConfig {
            mut view,
            mut live,
            sessions,
            pcm,
            record,
            events,
            test_tone,
            monitor,
            loopback,
            voices,
            pages,
            attended,
        } = config;
        let monitor_view = view.clone();
        let producer = pcm
            .take_producer()
            .ok_or_else(|| std::io::Error::other("the PcmBus already has a mixer"))?;
        let record_producer = record.as_ref().map(take_record_producer).transpose()?;
        let stats = MixStats::default();
        let counters = Arc::clone(&stats.counters);
        let (command_tx, command_rx) = rtrb::RingBuffer::new(QUEUE_CAPACITY);
        let (garbage_tx, garbage_rx) = rtrb::RingBuffer::new(QUEUE_CAPACITY);
        let (sound_tx, sound_rx) = rtrb::RingBuffer::new(QUEUE_BLOCKS);
        let tone_slot = test_tone.as_ref().map(|_| MAX_INPUTS - 1);
        let (monitor, monitor_port) = match monitor {
            Some(config) => {
                let (control, port, monitor_stats) = MonitorControl::new(config, loopback.clone());
                let _ = stats.monitor.set(monitor_stats);
                (Some(control), Some(port))
            }
            None => (None, None),
        };
        let mut core =
            MixerCore::new(command_rx, garbage_tx, producer, Arc::clone(&counters), tone_slot).with_sound(sound_tx);
        if let Some(port) = monitor_port {
            core = core.with_monitor(port);
        }
        if let Some(producer) = record_producer {
            core = core.with_record(producer);
        }
        if let Some(bank) = voices {
            core = core.with_voices(bank);
        }
        let mut control = Control::new(
            sessions,
            command_tx,
            garbage_rx,
            Arc::clone(&counters),
            pcm,
            AudioReports::new(events),
            stats.clone(),
        )
        .with_sound_queue(sound_rx)
        .with_test_tone(test_tone)
        .with_loopback(loopback)
        .with_pages(pages)
        .with_record(record);
        let stop = Arc::new(AtomicBool::new(false));
        let mix = {
            let stop = Arc::clone(&stop);
            thread::Builder::new().name("audio-mix".to_owned()).spawn(move || {
                let _priority = pro_audio_thread();
                while !stop.load(Ordering::Relaxed) {
                    run_guarded(&mut core, &counters, MediaClock::now_ns());
                    let wait = Duration::from_nanos(core.next_due_ns().saturating_sub(MediaClock::now_ns()));
                    thread::sleep(wait.max(MIN_SLEEP));
                }
            })?
        };
        let control = {
            let stop = Arc::clone(&stop);
            thread::Builder::new().name("audio-control".to_owned()).spawn(move || {
                run_control(&mut control, &mut view, &mut live, attended.as_ref(), &stop);
            })?
        };
        let monitor = monitor
            .map(|mut monitor| {
                let mut view = monitor_view;
                let stop = Arc::clone(&stop);
                thread::Builder::new().name("audio-monitor".to_owned()).spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        let current = view.borrow_and_update().clone();
                        monitor.tick(&current, MediaClock::now_ns());
                        thread::sleep(MONITOR_INTERVAL);
                    }
                })
            })
            .transpose()?;
        Ok(Self {
            stop,
            mix: Some(mix),
            control: Some(control),
            monitor,
            stats,
        })
    }

    /// The counters of this mixer.
    pub fn stats(&self) -> &MixStats {
        &self.stats
    }
}

/// The loop of the control thread: a pass every [`CONTROL_INTERVAL`], and the live values between
/// two passes.
fn run_control(
    control: &mut Control,
    view: &mut watch::Receiver<ProgramView>,
    live: &mut watch::Receiver<LiveMix>,
    attended: Option<&watch::Receiver<bool>>,
    stop: &AtomicBool,
) {
    let mut first = true;
    let mut was_attended = true;
    while !stop.load(Ordering::Relaxed) {
        // The live values before the view: a document is sent before the live values it
        // replaces go, so the old document is never played without them.
        control.take_live(live.borrow_and_update().clone());
        let changed = view.has_changed().unwrap_or(false);
        let mut current = view.borrow_and_update().clone();
        let is_attended = attended.is_none_or(|attended| *attended.borrow());
        if !is_attended {
            // As before the first document: no graph, and no source is held.
            current = ProgramView::default();
        }
        let turned = std::mem::replace(&mut was_attended, is_attended) != is_attended;
        control.tick(&current, changed || first || turned);
        control.send_levels(&current);
        first = false;
        let next = Instant::now() + CONTROL_INTERVAL;
        while !stop.load(Ordering::Relaxed) {
            let left = next.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            thread::sleep(left.min(LIVE_INTERVAL));
            control.take_sound();
            if live.has_changed().unwrap_or(false) && !view.has_changed().unwrap_or(false) {
                control.take_live(live.borrow_and_update().clone());
                control.send_levels(&current);
            }
        }
    }
}

impl Drop for Mixer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for handle in [self.mix.take(), self.control.take(), self.monitor.take()]
            .into_iter()
            .flatten()
        {
            let _ = handle.join();
        }
    }
}
