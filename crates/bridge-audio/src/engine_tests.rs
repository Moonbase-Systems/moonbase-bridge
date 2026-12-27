//! The mixer on a virtual clock: sessions, control, mixer core and a writer like step E's, all
//! driven from one loop, so minutes of audio run in milliseconds.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use bridge_contract::{AudioLevels, SourceId, source_error_code};
use bridge_platform::{
    AudioFormat, AudioKey, AudioManager, AudioReader, AudioSink, AudioWriter, FakeAudioSessions, FakeScript,
    FakeSignal, LiveError, LoopbackState, PageSound, VideoKey, scene_page_key, scene_video_key, test_tone_key,
    test_tone_script,
};
use bridge_project::Rate;
use bridge_session::ProgramView;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::block::MAX_INPUTS;
use crate::control::{AudioReports, Control};
use crate::engine::{MixCounters, MixerCore, MonitorPort, QUEUE_CAPACITY};
use crate::mixer::{AudioSourceEvent, MixStats, run_guarded};
use crate::pcm::{IDLE_KEEP_FRAMES, PROGRAM_RESERVE_FRAMES, PcmBus, PcmSubscription, samples_for_tick};
use crate::plan::Chain;
use crate::sound::SoundRate;
use crate::test_alloc::assert_no_alloc;
use crate::testing::{
    HOST_SOURCE, PAGE_ELEMENT, PAGE_SOURCE, VIDEO_ELEMENT, VIDEO_ELEMENT_2, VIDEO_SOURCE, empty, fixture,
    fixture_with_effects, mixer, set_visible, show_video_again, view, with_many_videos, with_page, with_video,
};
use crate::voices::{AudioClip, Voice, VoiceCommand, VoiceLink, VoiceSettings, voice_bank};

/// The media clock when the harness starts.
const START_NS: u64 = 1_000_000_000;
const MS: u64 = 1_000_000;
const SECOND: u64 = 1_000_000_000;

fn mic(name: &str) -> AudioKey {
    AudioKey::Input {
        endpoint: name.to_owned(),
    }
}

/// The step E writer of a 30 fps stream.
struct Writer {
    subscription: PcmSubscription,
    rate: Rate,
    start_ns: u64,
    tick: u64,
    next_ns: u64,
    filled: u64,
    dropped: u64,
}

/// A monitor ring: the writer the mixer takes and the reader of the monitor.
fn monitor_ring() -> (Box<AudioWriter>, AudioReader) {
    let (sink, live) = AudioSink::new();
    let writer = sink.start(AudioFormat::new(48_000, 2).expect("format"));
    (Box::new(writer), live.take_reader().expect("reader"))
}

/// What the monitor thread holds: the queue pair to the mixer, and the ring being read.
struct MonitorSide {
    rings: rtrb::Producer<Option<Box<AudioWriter>>>,
    garbage: rtrb::Consumer<Box<AudioWriter>>,
    /// The reader of the attached ring and what it has read. `None` for a ring nobody reads.
    tap: Option<(AudioReader, Vec<f32>)>,
}

struct Harness {
    monitor: MonitorSide,
    fake: FakeAudioSessions,
    manager: Arc<AudioManager>,
    control: Control,
    core: MixerCore,
    bus: PcmBus,
    /// The recorder's bus: the mixer fills it in every test, and nobody reads it unless asked.
    record: PcmBus,
    stats: MixStats,
    events: mpsc::UnboundedReceiver<AudioSourceEvent>,
    doc: Value,
    revision: u64,
    view: ProgramView,
    view_changed: bool,
    now: u64,
    next_wake: u64,
    next_control: u64,
    writer: Option<Writer>,
    clock: Arc<AtomicU64>,
    base: Instant,
    jitter: Option<u64>,
    /// What system audio reports, as the session does.
    loopback: LoopbackState,
    /// Whether web pages have sound.
    pages: PageSound,
    /// The desk's ends of the voice queues, and the slot and generation of the next voice.
    voices: VoiceLink,
    next_voice: (usize, u64),
}

impl Harness {
    /// The fixture with the guest channel unmuted.
    fn new() -> Self {
        let mut doc = fixture();
        mixer(&mut doc)["channels"][1]["muted"] = json!(false);
        Self::with_doc(doc)
    }

    fn with_doc(doc: Value) -> Self {
        Self::build(doc, None)
    }

    /// The diagnostic tone on top of `doc`, played by a manual fake.
    fn with_tone(doc: Value) -> Self {
        Self::build(doc, Some(test_tone_key()))
    }

    fn build(doc: Value, test_tone: Option<AudioKey>) -> Self {
        let fake = FakeAudioSessions::manual();
        if test_tone.is_some() {
            fake.script(test_tone_key(), test_tone_script());
        }
        let base = Instant::now();
        let clock = Arc::new(AtomicU64::new(0));
        let manager = Arc::new(AudioManager::with_clock(
            Box::new(fake.clone()),
            Duration::from_secs(10),
            Duration::from_secs(2),
            Box::new({
                let clock = Arc::clone(&clock);
                move || base + Duration::from_nanos(clock.load(Ordering::Relaxed))
            }),
        ));
        let bus = PcmBus::new();
        let stats = MixStats::default();
        let counters: Arc<MixCounters> = Arc::clone(&stats.counters);
        let (command_tx, command_rx) = rtrb::RingBuffer::new(QUEUE_CAPACITY);
        let (garbage_tx, garbage_rx) = rtrb::RingBuffer::new(QUEUE_CAPACITY);
        let producer = bus.take_producer().expect("producer");
        let record = PcmBus::new();
        let record_producer = record.take_producer().expect("record producer");
        let (voice_bank_in, voices) = voice_bank();
        let (sound_tx, sound_rx) = rtrb::RingBuffer::new(crate::sound::QUEUE_BLOCKS);
        let (rings_tx, rings_rx) = rtrb::RingBuffer::new(4);
        let (monitor_garbage_tx, monitor_garbage_rx) = rtrb::RingBuffer::new(4);
        let mut core = MixerCore::new(
            command_rx,
            garbage_tx,
            producer,
            Arc::clone(&counters),
            test_tone.as_ref().map(|_| MAX_INPUTS - 1),
        )
        .with_monitor(MonitorPort {
            rings: rings_rx,
            garbage: monitor_garbage_tx,
        })
        .with_voices(voice_bank_in)
        .with_record(record_producer)
        .with_sound(sound_tx);
        core.tap = Some(Vec::new());
        let (events_tx, events) = mpsc::unbounded_channel();
        let loopback = LoopbackState::default();
        let pages = PageSound::default();
        let control = Control::new(
            Arc::clone(&manager),
            command_tx,
            garbage_rx,
            counters,
            bus.clone(),
            AudioReports::new(Some(events_tx)),
            stats.clone(),
        )
        .with_sound_queue(sound_rx)
        .with_test_tone(test_tone)
        .with_loopback(loopback.clone())
        .with_pages(pages.clone())
        .with_record(Some(record.clone()));
        core.run_due(START_NS);
        Self {
            monitor: MonitorSide {
                rings: rings_tx,
                garbage: monitor_garbage_rx,
                tap: None,
            },
            fake,
            manager,
            control,
            core,
            bus,
            record,
            stats,
            events,
            view: view(&doc, 1),
            doc,
            revision: 1,
            view_changed: true,
            now: START_NS,
            next_wake: START_NS + 10 * MS,
            next_control: START_NS,
            writer: None,
            clock,
            base,
            jitter: None,
            loopback,
            pages,
            voices,
            next_voice: (0, 0),
        }
    }

    /// Starts a voice in the next free slot. Returns its slot and generation.
    fn play(&mut self, clip: &Arc<AudioClip>, settings: &VoiceSettings) -> (usize, u64) {
        let (slot, generation) = (self.next_voice.0, self.next_voice.1 + 1);
        self.next_voice = (slot + 1, generation);
        let voice = Box::new(Voice::new(Arc::clone(clip), settings, generation));
        self.voices
            .commands
            .push(VoiceCommand::Start { slot, voice })
            .expect("room in the queue");
        (slot, generation)
    }

    fn stop_voice(&mut self, (slot, generation): (usize, u64)) {
        self.voices
            .commands
            .push(VoiceCommand::Stop { slot, generation })
            .expect("room in the queue");
    }

    /// The voices that ended since the last call, as (slot, generation, aborted).
    fn ended_voices(&mut self) -> Vec<(usize, u64, bool)> {
        let mut ended = Vec::new();
        while let Ok(done) = self.voices.finished.pop() {
            ended.push((done.slot, done.generation, done.aborted));
        }
        ended
    }

    /// Hands the mixer a ring, and returns its reader, which stays with the caller.
    fn new_monitor_ring(&mut self) -> AudioReader {
        let (writer, reader) = monitor_ring();
        self.monitor.rings.push(Some(writer)).expect("room in the queue");
        reader
    }

    /// Attaches a ring that the harness reads after every wake-up. What the monitor heard is in
    /// [`Harness::monitor_sound`].
    fn attach_monitor(&mut self) {
        let reader = self.new_monitor_ring();
        self.monitor.tap = Some((reader, Vec::new()));
    }

    /// Everything the attached ring gave, interleaved stereo, one block per 960 samples.
    fn monitor_sound(&self) -> &[f32] {
        &self.monitor.tap.as_ref().expect("an attached monitor").1
    }

    fn drain_monitor(&mut self) {
        while self.monitor.garbage.pop().is_ok() {}
        if let Some((reader, heard)) = self.monitor.tap.as_mut() {
            let mut block = [0.0_f32; 960];
            loop {
                let frames = reader.read(&mut block);
                if frames == 0 {
                    break;
                }
                heard.extend_from_slice(&block[..frames * 2]);
            }
        }
    }

    fn interval(&mut self) -> u64 {
        match &mut self.jitter {
            // 1 to 25 ms from a small generator.
            Some(state) => {
                *state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                (1 + (*state >> 33) % 25) * MS
            }
            None => 10 * MS,
        }
    }

    /// Changes the document, as `project.update` does, and bumps the revision.
    fn edit(&mut self, change: impl FnOnce(&mut Value)) {
        change(&mut self.doc);
        self.revision += 1;
        self.view = view(&self.doc, self.revision);
        self.view_changed = true;
    }

    fn start_writer(&mut self) {
        let rate = Rate { num: 30, den: 1 };
        let subscription = self
            .bus
            .subscribe(PROGRAM_RESERVE_FRAMES, samples_for_tick(rate, 0))
            .expect("subscription");
        self.writer = Some(Writer {
            subscription,
            rate,
            start_ns: self.now,
            tick: 0,
            next_ns: self.now,
            filled: 0,
            dropped: 0,
        });
    }

    fn filled(&self) -> u64 {
        self.writer.as_ref().map_or(0, |writer| writer.filled)
    }

    fn dropped(&self) -> u64 {
        self.writer.as_ref().map_or(0, |writer| writer.dropped)
    }

    /// Runs the loop until the virtual time `until`: device pumps, sweeps, control passes every
    /// 50 ms, mixer wake-ups and writer ticks, in time order.
    fn run_until(&mut self, until: u64) {
        loop {
            let writer_next = self.writer.as_ref().map_or(u64::MAX, |writer| writer.next_ns);
            let next = self
                .next_wake
                .min(self.next_control)
                .min(writer_next)
                .min(until)
                .max(self.now);
            self.now = next;
            self.clock.store(next - START_NS, Ordering::Relaxed);
            self.fake.pump(next);
            self.manager.sweep(self.base + Duration::from_nanos(next - START_NS));
            if next >= self.next_control {
                let changed = std::mem::take(&mut self.view_changed);
                self.control.tick(&self.view, changed);
                self.next_control = next + 50 * MS;
            }
            if next >= self.next_wake {
                run_guarded(&mut self.core, &self.stats.counters, next);
                self.drain_monitor();
                self.next_wake = next + self.interval();
            }
            if let Some(writer) = self.writer.as_mut() {
                while writer.next_ns <= next {
                    let frames = samples_for_tick(writer.rate, writer.tick);
                    let mut out = vec![0.0; frames * 2];
                    let read = writer.subscription.read(&mut out);
                    writer.filled += read.filled as u64;
                    writer.dropped += read.dropped as u64;
                    writer.tick += 1;
                    writer.next_ns = writer.start_ns
                        + u64::try_from(
                            u128::from(writer.tick) * 1_000_000_000 * u128::from(writer.rate.den)
                                / u128::from(writer.rate.num),
                        )
                        .expect("fits");
                }
            }
            if next >= until {
                return;
            }
        }
    }

    fn run(&mut self, seconds: f64) {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a short test duration"
        )]
        let ns = (seconds * 1e9) as u64;
        self.run_until(self.now + ns);
    }

    /// The program of `from` to `to` seconds after the start, interleaved stereo.
    fn program(&self, from: f64, to: f64) -> &[f32] {
        let tap = self.core.tap.as_ref().expect("tap");
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "block numbers")]
        let (first, last) = (
            (from * 100.0).round() as usize * 960,
            ((to * 100.0).round() as usize * 960).min(tap.len()),
        );
        &tap[first..last]
    }

    fn events(&mut self) -> Vec<AudioSourceEvent> {
        let mut events = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            events.push(event);
        }
        events
    }

    fn input_stats(&self, source: &str) -> Arc<crate::drift::InputStats> {
        let sources = self.stats.sources.lock().expect("sources");
        let (_, stats) = sources
            .iter()
            .find(|(id, _)| id == &SourceId::from(source))
            .expect("stats of the source");
        Arc::clone(stats)
    }

    /// Seconds after the start of the first block from `from` on that has sound.
    fn sound_returns_at(&self, from: f64) -> Option<f64> {
        let tap = self.core.tap.as_ref()?;
        #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "block numbers")]
        let first = (from * 100.0).round() as usize;
        tap.as_chunks::<960>()
            .0
            .iter()
            .enumerate()
            .skip(first)
            .find(|(_, block)| block.iter().any(|sample| *sample != 0.0))
            .map(|(index, _)| f64::from(u32::try_from(index).expect("block number")) / 100.0)
    }
}

fn silent(samples: &[f32]) -> bool {
    samples.iter().all(|sample| *sample == 0.0)
}

fn left(samples: &[f32]) -> impl Iterator<Item = f32> + '_ {
    samples.iter().copied().step_by(2)
}

fn right(samples: &[f32]) -> impl Iterator<Item = f32> + '_ {
    samples.iter().copied().skip(1).step_by(2)
}

fn rms(channel: impl Iterator<Item = f32>) -> f64 {
    let (sum, count) = channel.fold((0.0_f64, 0_u32), |(sum, count), sample| {
        (f64::from(sample).mul_add(f64::from(sample), sum), count + 1)
    });
    (sum / f64::from(count)).sqrt()
}

fn assert_close(value: f64, expected: f64, relative: f64) {
    assert!(
        (value / expected - 1.0).abs() <= relative,
        "{value} is not {expected} within {relative}"
    );
}

fn device_lost() -> LiveError {
    LiveError {
        code: source_error_code::DEVICE_LOST,
        message: "the microphone was unplugged".to_owned(),
    }
}

#[test]
fn blocks_follow_the_clock_not_the_wake_ups() {
    let mut harness = Harness::new();
    harness.run(1.0);
    harness.start_writer();
    harness.jitter = Some(7);
    harness.run(59.0);
    // One last wake-up on the minute, as the thread's next one would be.
    run_guarded(&mut harness.core, &harness.stats.counters, harness.now);
    assert_eq!(harness.stats.blocks(), 6000);
    assert_eq!(harness.stats.late_blocks(), 0);
    assert_eq!((harness.filled(), harness.dropped()), (0, 0));
    assert_eq!(harness.stats.pcm_overflow_frames(), 0);
}

#[test]
fn a_long_stall_skips_and_counts_late_blocks() {
    let mut harness = Harness::new();
    harness.run(2.0);
    let before = harness.stats.blocks();
    assert_eq!(before, 200);
    // The mixer thread does not run for 500 ms.
    harness.next_wake = harness.now + 500 * MS;
    harness.run(0.5);
    harness.run(0.1);
    // 50 blocks were due; only the newest was made.
    assert_eq!(harness.stats.late_blocks(), 49);
    assert_eq!(harness.stats.blocks() + harness.stats.late_blocks(), 260);
}

#[test]
fn two_sources_from_one_session_open_it_once() {
    let mut doc = fixture();
    let channels = &mut mixer(&mut doc)["channels"];
    channels[0]["pan"] = json!(-1);
    channels[1].as_object_mut().expect("channel").extend(
        [
            ("muted", json!(false)),
            ("pan", json!(1)),
            ("faderDb", json!(0)),
            ("trimDb", json!(0)),
        ]
        .map(|(key, value)| (key.to_owned(), value)),
    );
    doc["project"]["sources"][1]["deviceId"] = json!("mic-1");
    let mut harness = Harness::with_doc(doc);
    harness.run(3.0);
    assert_eq!(harness.fake.opens(), 1);
    let program = harness.program(1.0, 3.0);
    // The master volume of the fixture is 0.8.
    assert_close(rms(left(program)), 0.353_55 * 0.8, 0.02);
    assert_close(rms(right(program)), 0.353_55 * 0.8, 0.02);
}

#[test]
fn a_source_that_disappears_is_silent_and_comes_back() {
    let mut harness = Harness::with_doc(fixture());
    harness.run(1.0);
    harness.start_writer();
    harness.run(4.0);
    assert!(!silent(harness.program(4.0, 5.0)), "the mic plays");
    assert_eq!(harness.events(), vec![]);
    harness.fake.fail(&mic("mic-1"), &device_lost());
    harness.run(5.0);
    assert!(silent(harness.program(5.05, 7.0)), "silent while the device is gone");
    let back = harness.sound_returns_at(7.0).expect("the sound returns");
    assert!(back <= 7.1, "back at {back} s");
    let events = harness.events();
    assert_eq!(events.len(), 2, "{events:?}");
    match (&events[0], &events[1]) {
        (AudioSourceEvent::Error(error), AudioSourceEvent::Recovered(recovered)) => {
            assert_eq!(error.code, source_error_code::DEVICE_LOST);
            assert_eq!(error.source_id, SourceId::from(HOST_SOURCE));
            assert_eq!(recovered.source_id, SourceId::from(HOST_SOURCE));
        }
        other => panic!("unexpected events {other:?}"),
    }
    assert_eq!(harness.filled(), 0, "the program kept flowing");
    assert_eq!(harness.fake.opens(), 3, "mic-1 once more");
}

#[test]
fn a_gap_in_packets_is_silence_without_an_error() {
    let mut harness = Harness::with_doc(fixture());
    harness
        .fake
        .gap(&mic("mic-1"), START_NS + 4 * SECOND, START_NS + 5 * SECOND);
    harness.run(8.0);
    assert!(silent(harness.program(4.1, 5.0)));
    let back = harness.sound_returns_at(5.0).expect("the sound returns");
    assert!(back <= 5.1, "back at {back} s");
    assert_eq!(harness.events(), vec![]);
    assert_eq!(harness.fake.opens(), 2, "no reopen for a gap");
}

#[test]
fn a_document_change_during_play_has_no_gap() {
    let mut harness = Harness::with_doc(fixture());
    harness.run(1.0);
    harness.start_writer();
    harness.run(9.0);
    harness.edit(|doc| {
        let mixer = mixer(doc);
        mixer["channels"][0]["faderDb"] = json!(-6);
        let mut channel = mixer["channels"][1].clone();
        channel["id"] = json!("new-channel");
        channel["sourceIds"] = json!(["new-source"]);
        channel["global"] = json!(true);
        channel["muted"] = json!(false);
        mixer["channels"].as_array_mut().expect("channels").push(channel);
        doc["project"]["sources"].as_array_mut().expect("sources").push(json!({
            "id": "new-source",
            "name": "Third mic",
            "type": "audio",
            "deviceId": "mic-3",
        }));
    });
    harness.run(5.0);
    assert_eq!((harness.filled(), harness.dropped()), (0, 0));
    assert_eq!(harness.fake.opens(), 3);
    let around = harness.program(9.5, 11.0);
    let jump = left(around)
        .zip(left(around).skip(1))
        .map(|(a, b)| (b - a).abs())
        .fold(0.0_f32, f32::max);
    assert!(jump < 0.05, "a jump of {jump} between two samples");
    // The new channel plays and the fader of the host went down.
    assert!(!silent(harness.program(12.0, 13.0)));
    assert_eq!(harness.input_stats(HOST_SOURCE).underruns(), 0);
    assert_eq!(harness.input_stats(HOST_SOURCE).overflows(), 0);
}

#[test]
fn changing_a_source_device_opens_the_new_one_and_closes_the_old_after_the_linger_time() {
    let mut harness = Harness::new();
    harness.run(3.0);
    assert_eq!(harness.fake.opens(), 2);
    harness.edit(|doc| doc["project"]["sources"][0]["deviceId"] = json!("mic-4"));
    harness.run(1.0);
    assert_eq!(harness.fake.opens(), 3);
    harness.run(8.0);
    assert_eq!(harness.fake.closes(), 0, "inside the linger time");
    harness.run(2.0);
    assert_eq!(harness.fake.closes(), 1);
    assert!(!silent(harness.program(13.0, 14.0)), "the new device plays");
}

#[test]
fn unloading_the_document_keeps_silent_blocks_flowing() {
    let mut harness = Harness::new();
    harness.run(1.0);
    harness.start_writer();
    harness.run(2.0);
    assert!(!silent(harness.program(2.0, 3.0)));
    harness.view = ProgramView::default();
    harness.view_changed = true;
    harness.run(1.0);
    let blocks = harness.stats.blocks();
    assert!(silent(harness.program(3.2, 4.0)));
    harness.run(9.0);
    assert_eq!(harness.fake.closes(), 0, "inside the linger time");
    harness.run(2.0);
    assert_eq!(harness.fake.closes(), 2);
    assert!(harness.stats.blocks() > blocks + 1000);
    assert_eq!(harness.filled(), 0);
}

#[test]
fn a_browser_tab_source_reports_unsupported_once_per_revision() {
    let mut harness = Harness::new();
    harness.edit(|doc| doc["project"]["sources"][0]["deviceId"] = json!("moonbase:browser-tab"));
    harness.run(3.0);
    let events = harness.events();
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(matches!(&events[0], AudioSourceEvent::Error(error)
        if error.code == source_error_code::UNSUPPORTED && error.source_id == SourceId::from(HOST_SOURCE)));
    harness.run(3.0);
    assert_eq!(harness.events(), vec![], "not again for the same revision");
    assert_eq!(harness.fake.opens(), 1, "only the guest mic opens");
    harness.edit(|doc| mixer(doc)["master"]["volume"] = json!(0.5));
    harness.run(1.0);
    assert_eq!(harness.events().len(), 1, "once more for the new revision");
}

#[test]
fn a_file_without_sha256_reports_asset_missing() {
    let mut harness = Harness::new();
    harness.edit(|doc| {
        let project = &mut doc["project"];
        project["assets"].as_array_mut().expect("assets").push(json!({
            "id": "audio-asset",
            "name": "intro.wav",
            "type": "audio",
            "location": { "kind": "storageKey", "key": "assets/intro.wav" },
            "availability": "available",
            "metadata": { "mimeType": "audio/wav" },
        }));
        let source = project["sources"][0].as_object_mut().expect("source");
        source.remove("deviceId");
        source.insert("assetId".to_owned(), json!("audio-asset"));
    });
    harness.run(2.0);
    let events = harness.events();
    assert_eq!(events.len(), 1, "{events:?}");
    match &events[0] {
        AudioSourceEvent::Error(error) => {
            assert_eq!(error.code, source_error_code::ASSET_MISSING);
            assert_eq!(error.asset_id.as_deref(), Some("audio-asset"));
        }
        other @ AudioSourceEvent::Recovered(_) => panic!("unexpected {other:?}"),
    }
}

/// The host source reads the audio asset `audio-asset`, whose digest is in the document.
fn file_source(harness: &mut Harness) -> AudioKey {
    let sha256 = "ab".repeat(32);
    harness.edit(|doc| {
        let project = &mut doc["project"];
        project["assets"].as_array_mut().expect("assets").push(json!({
            "id": "audio-asset",
            "name": "intro.wav",
            "type": "audio",
            "location": { "kind": "storageKey", "key": "assets/intro.wav" },
            "availability": "available",
            "metadata": { "mimeType": "audio/wav", "sha256": "ab".repeat(32) },
        }));
        let source = project["sources"][0].as_object_mut().expect("source");
        source.remove("deviceId");
        source.insert("assetId".to_owned(), json!("audio-asset"));
    });
    AudioKey::File { sha256 }
}

#[test]
fn a_file_that_is_not_in_the_cache_reports_its_asset_and_recovers_when_it_arrives() {
    let mut harness = Harness::new();
    let key = file_source(&mut harness);
    let missing = LiveError {
        code: source_error_code::ASSET_MISSING,
        message: "the audio file is not in the Bridge cache".to_owned(),
    };
    harness.fake.set_open_error(&key, Some(missing));
    harness.run(1.0);
    let events = harness.events();
    assert_eq!(events.len(), 1, "{events:?}");
    match &events[0] {
        AudioSourceEvent::Error(error) => {
            assert_eq!(error.code, source_error_code::ASSET_MISSING);
            assert_eq!(error.source_id, SourceId::from(HOST_SOURCE));
            assert_eq!(
                error.asset_id.as_deref(),
                Some("audio-asset"),
                "the file source names its asset"
            );
        }
        other @ AudioSourceEvent::Recovered(_) => panic!("unexpected {other:?}"),
    }
    // The upload finishes: the next retry opens the session and the source recovers.
    harness.fake.set_open_error(&key, None);
    harness.run(4.0);
    assert!(
        matches!(harness.events().as_slice(), [AudioSourceEvent::Recovered(_)]),
        "the source plays again"
    );
}

#[test]
fn no_audio_sources_mean_no_sessions_and_no_events() {
    let mut harness = Harness::with_doc(empty());
    harness.run(1.0);
    harness.start_writer();
    harness.run(9.0);
    assert_eq!(harness.fake.opens(), 0);
    assert_eq!(harness.events(), vec![]);
    assert_eq!(harness.stats.blocks(), 1000);
    assert!(silent(harness.program(0.0, 10.0)));
    assert_eq!((harness.filled(), harness.dropped()), (0, 0));
    assert!(harness.stats.sources().is_empty());
}

#[test]
fn a_panic_in_the_mixer_restarts_from_the_plan() {
    let mut harness = Harness::with_doc(fixture());
    harness.run(3.0);
    assert!(!silent(harness.program(2.0, 3.0)));
    harness.core.panic_next = true;
    harness.run(0.02);
    assert_eq!(harness.stats.panics(), 1);
    harness.run(2.0);
    assert!(
        harness.sound_returns_at(3.1).is_some_and(|at| at < 3.4),
        "the sine returns after the next control pass"
    );
    assert_eq!(harness.stats.panics(), 1);
    assert!(!silent(harness.program(4.0, 5.0)));
}

#[test]
fn the_mix_does_not_allocate() {
    let mut doc = fixture_with_effects();
    mixer(&mut doc)["channels"][1]["muted"] = json!(false);
    let mut harness = Harness::with_doc(doc);
    harness.core.tap = None;
    harness.fake.script(
        mic("mic-2"),
        FakeScript {
            format: AudioFormat::new(44_100, 2).expect("format"),
            ..FakeScript::default()
        },
    );
    // Both channels are heard too, and nobody empties the queue inside the window: it fills, and
    // blocks are dropped.
    harness.stats.sound().hear(&[HOST_CHANNEL.into(), GUEST_CHANNEL.into()]);
    harness.run(3.0);
    // Two voices play through the window: a loop that is stopped inside it, and a clip that ends
    // inside it. Their commands arrive from outside the window, as the desk sends them.
    let looped = harness.play(
        &sine_clip(4_800),
        &VoiceSettings {
            looping: true,
            ..voice()
        },
    );
    harness.play(&sine_clip(48_000), &voice());
    // Queue a graph and an input replacement, and keep the mixer from taking them yet.
    harness.fake.fail(&mic("mic-2"), &device_lost());
    // The edit also drops the EQ of the host channel, so a crossfade runs inside the window.
    harness.edit(|doc| {
        mixer(doc)["channels"][0]["faderDb"] = json!(-3);
        mixer(doc)["channels"][0]["effects"]
            .as_array_mut()
            .expect("effects")
            .remove(1);
        // Step K: the host channel is delayed by 120 ms. The other has 40 ms in the fixture.
        mixer(doc)["channels"][0]["syncOffsetMs"] = json!(120);
    });
    let mut time = harness.now;
    let mut queued = false;
    while !queued {
        time += 10 * MS;
        harness.now = time;
        harness.clock.store(time - START_NS, Ordering::Relaxed);
        harness.fake.pump(time);
        harness
            .manager
            .sweep(harness.base + Duration::from_nanos(time - START_NS));
        let changed = std::mem::take(&mut harness.view_changed);
        harness.control.tick(&harness.view, changed);
        // The new reader of mic-2 comes 2 s after the failure.
        queued = harness.fake.opens() == 3 && time > harness.next_control;
        harness.next_control = time;
        assert!(time <= START_NS + 20 * SECOND, "the session did not reopen");
    }
    harness.control.tick(&harness.view, false);
    // A second graph in the same wake-up: the compressor goes, so the longest chain is shorter
    // and every channel's delay changes, and the offsets change again while the first
    // crossfade runs.
    harness.edit(|doc| {
        mixer(doc)["channels"][0]["effects"]
            .as_array_mut()
            .expect("effects")
            .remove(2);
        mixer(doc)["channels"][0]["syncOffsetMs"] = json!(300);
        mixer(doc)["channels"][1]["syncOffsetMs"] = json!(-50);
    });
    harness.control.tick(&harness.view, true);
    assert!(harness.core.queued_commands() >= 3, "two graphs and an input wait");
    let first = harness.core.next_due_ns();
    let mut time = first.max(time);
    for block in 0..1000 {
        time += 10 * MS;
        harness.fake.pump(time);
        match block {
            300 => harness.stop_voice(looped),
            500 => {
                harness.play(&sine_clip(48_000), &voice());
            }
            _ => {}
        }
        assert_no_alloc(|| harness.core.run_due(time));
    }
    assert_eq!(
        harness.core.queued_commands(),
        0,
        "the mixer took them inside the window"
    );
    let ended = harness.ended_voices();
    assert!(
        ended.contains(&(looped.0, looped.1, false)) && ended.len() == 3,
        "the loop was stopped and both clips ended inside the window: {ended:?}"
    );
    assert!(harness.stats.blocks() > 1000);
    assert_eq!(harness.stats.panics(), 0);
    let levels = harness.stats.take_levels().expect("the meters ran inside the window");
    assert!(levels.overlay.peak_db > -60.0, "the overlay bus carried the voices");
}

#[test]
fn compressor_reduction_is_readable() {
    let mut harness = Harness::with_doc(fixture_with_effects());
    harness.run(2.0);
    let reductions = harness.stats.reductions();
    assert_eq!(
        reductions.len(),
        2,
        "the compressor of the host channel and that of the overlay bus: {reductions:?}"
    );
    assert_eq!(
        reductions[0].chain,
        Chain::Channel("00000000-0000-4000-8000-000000000005".into())
    );
    assert_eq!(reductions[0].effect_id, "00000000-0000-4000-8000-000000000012".into());
    assert!(
        reductions[0].db.is_finite() && reductions[0].db < -0.5,
        "{}",
        reductions[0].db
    );
    assert_eq!(reductions[1].chain, Chain::Overlay);
    assert_eq!(reductions[1].effect_id, "00000000-0000-4000-8000-000000000015".into());
    assert!(
        reductions[1].db.abs() < 0.05,
        "no voice, no reduction: {}",
        reductions[1].db
    );
    harness.view = ProgramView::default();
    harness.view_changed = true;
    harness.run(1.0);
    assert!(harness.stats.reductions().is_empty());
}

/// Sign changes of a channel.
fn zero_crossings(channel: impl Iterator<Item = f32>) -> usize {
    let samples: Vec<f32> = channel.collect();
    samples
        .windows(2)
        .filter(|pair| (pair[0] < 0.0) != (pair[1] < 0.0))
        .count()
}

/// The RMS of a sine at the test tone's amplitude, 0.25 / sqrt(2).
const TONE_RMS: f64 = 0.176_78;

#[test]
fn the_test_tone_plays_without_a_document() {
    let mut harness = Harness::with_tone(empty());
    harness.view = ProgramView::default();
    harness.run(1.0);
    harness.start_writer();
    harness.run(2.0);
    let program = harness.program(2.0, 3.0);
    assert_close(rms(left(program)), TONE_RMS, 0.01);
    assert_close(rms(right(program)), TONE_RMS, 0.01);
    assert!(zero_crossings(left(program)).abs_diff(2000) <= 2);
    assert_eq!(harness.fake.opens(), 1);
    assert_eq!(harness.events(), vec![]);
    assert_eq!(harness.filled(), 0);
}

#[test]
fn the_test_tone_ignores_routing_and_master_mute() {
    let mut doc = fixture();
    let mixer = mixer(&mut doc);
    mixer["master"]["muted"] = json!(true);
    for channel in mixer["channels"].as_array_mut().expect("channels") {
        channel["muted"] = json!(true);
    }
    let mut harness = Harness::with_tone(doc);
    harness.run(3.0);
    let program = harness.program(2.0, 3.0);
    assert_close(rms(left(program)), TONE_RMS, 0.01);
    assert_close(rms(right(program)), TONE_RMS, 0.01);
}

#[test]
fn the_test_tone_takes_the_last_slot() {
    let mut doc = empty();
    let ids: Vec<String> = (0..32).map(|number| format!("source-{number}")).collect();
    doc["project"]["sources"] = Value::Array(
        ids.iter()
            .enumerate()
            .map(|(number, id)| json!({"id": id, "name": id, "type": "audio", "deviceId": format!("mic-{number}")}))
            .collect(),
    );
    let mut channel = fixture()["project"]["audioMixer"]["channels"][1].clone();
    channel["id"] = json!("many");
    channel["sourceIds"] = json!(ids);
    channel["global"] = json!(true);
    channel["muted"] = json!(false);
    mixer(&mut doc)["channels"] = json!([channel]);
    let mut harness = Harness::with_tone(doc);
    harness.run(1.0);
    assert_eq!(harness.fake.opens(), 32, "31 sources and the tone");
    assert!(harness.control.slots_full_logged());
}

#[test]
fn mixer_threads_start_and_stop() {
    use crate::mixer::{Mixer, MixerConfig};

    let fake = FakeAudioSessions::real_time();
    let sessions = Arc::new(AudioManager::spawn(Box::new(fake)).expect("sessions"));
    let bus = PcmBus::new();
    let (view_tx, view_rx) = tokio::sync::watch::channel(view(&fixture(), 1));
    let mixer = Mixer::spawn(MixerConfig {
        view: view_rx,
        live: tokio::sync::watch::channel(bridge_session::LiveMix::default()).1,
        sessions,
        pcm: bus.clone(),
        record: None,
        events: None,
        test_tone: None,
        monitor: None,
        loopback: bridge_platform::LoopbackState::default(),
        voices: None,
        pages: bridge_platform::PageSound::default(),
        attended: None,
    })
    .expect("mixer");
    assert!(bus.mixer_running());
    assert!(
        Mixer::spawn(MixerConfig {
            view: view_tx.subscribe(),
            live: tokio::sync::watch::channel(bridge_session::LiveMix::default()).1,
            sessions: Arc::new(AudioManager::manual(
                Box::new(FakeAudioSessions::manual()),
                Duration::ZERO,
                Duration::ZERO
            )),
            pcm: bus.clone(),
            record: None,
            events: None,
            test_tone: None,
            monitor: None,
            loopback: bridge_platform::LoopbackState::default(),
            voices: None,
            pages: bridge_platform::PageSound::default(),
            attended: None,
        })
        .is_err(),
        "one mixer per bus"
    );
    let mut subscription = bus.subscribe(960, 480).expect("subscription");
    let started = Instant::now();
    while mixer.stats().blocks() < 40 && started.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(mixer.stats().blocks() >= 40, "{} blocks", mixer.stats().blocks());
    assert!(subscription.available_frames() >= 20 * 480);
    // The next frame was captured before now, by about the frames in the bus and the path.
    let next = subscription.next_capture_ns().expect("capture time");
    let ahead = bridge_platform::MediaClock::now_ns().saturating_sub(next) / MS;
    assert!((30..=1000).contains(&ahead), "the next frame is {ahead} ms old");
    let mut out = vec![0.0; 480 * 2];
    assert_eq!(subscription.read(&mut out).filled, 0);
    let stopping = Instant::now();
    drop(mixer);
    assert!(
        stopping.elapsed() < Duration::from_secs(1),
        "stopping took {:?}",
        stopping.elapsed()
    );
    assert!(!bus.mixer_running());
    drop(view_tx);
}

#[test]
fn an_unattended_mixer_lets_go_of_its_sources_and_takes_them_back() {
    use crate::mixer::{Mixer, MixerConfig};

    let fake = FakeAudioSessions::real_time();
    // No linger time: a source that nobody holds closes at the next sweep.
    let sessions = Arc::new(AudioManager::manual(
        Box::new(fake),
        Duration::ZERO,
        Duration::from_secs(2),
    ));
    let bus = PcmBus::new();
    let (_view_tx, view_rx) = tokio::sync::watch::channel(view(&fixture(), 1));
    let (attended_tx, attended) = tokio::sync::watch::channel(true);
    let mixer = Mixer::spawn(MixerConfig {
        view: view_rx,
        live: tokio::sync::watch::channel(bridge_session::LiveMix::default()).1,
        sessions: Arc::clone(&sessions),
        pcm: bus,
        record: None,
        events: None,
        test_tone: None,
        monitor: None,
        loopback: bridge_platform::LoopbackState::default(),
        voices: None,
        pages: bridge_platform::PageSound::default(),
        attended: Some(attended),
    })
    .expect("mixer");
    let wait_for_sources = |open: bool| {
        let started = Instant::now();
        while sessions.sessions().is_empty() == open {
            assert!(started.elapsed() < Duration::from_secs(5), "sources open: {}", !open);
            sessions.sweep(Instant::now());
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    wait_for_sources(true);
    attended_tx.send_replace(false);
    wait_for_sources(false);
    // The mix goes on as silence, so an output that starts now finds its sound.
    let blocks = mixer.stats().blocks();
    let started = Instant::now();
    while mixer.stats().blocks() < blocks + 10 {
        assert!(started.elapsed() < Duration::from_secs(5), "the mixer stopped");
        std::thread::sleep(Duration::from_millis(20));
    }
    attended_tx.send_replace(true);
    wait_for_sources(true);
}

#[test]
fn the_monitor_thread_starts_plays_and_stops_with_the_mixer() {
    use crate::mixer::{Mixer, MixerConfig};
    use crate::monitor::MonitorConfig;
    use bridge_contract::MonitorState;
    use bridge_platform::FakeOutputs;

    let outputs = FakeOutputs::manual();
    let (events_tx, mut events) = mpsc::unbounded_channel();
    let sessions = Arc::new(AudioManager::spawn(Box::new(FakeAudioSessions::real_time())).expect("sessions"));
    let (view_tx, view_rx) = tokio::sync::watch::channel(view(&fixture(), 1));
    let mixer = Mixer::spawn(MixerConfig {
        view: view_rx,
        live: tokio::sync::watch::channel(bridge_session::LiveMix::default()).1,
        sessions,
        pcm: PcmBus::new(),
        record: None,
        events: None,
        test_tone: None,
        monitor: Some(MonitorConfig {
            outputs: Box::new(outputs.clone()),
            devices: None,
            clients: Arc::new(|| 1),
            events: Some(events_tx),
        }),
        loopback: bridge_platform::LoopbackState::default(),
        voices: None,
        pages: bridge_platform::PageSound::default(),
        attended: None,
    })
    .expect("mixer");
    let stats = mixer.stats().monitor().expect("a mixer with a monitor");
    let started = Instant::now();
    while stats.state() != MonitorState::Playing && started.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(stats.state(), MonitorState::Playing);
    assert_eq!(events.try_recv().expect("starting").state, MonitorState::Starting);
    assert_eq!(events.try_recv().expect("playing").state, MonitorState::Playing);
    assert_eq!(outputs.opens().len(), 1);
    let stopping = Instant::now();
    drop(mixer);
    assert!(
        stopping.elapsed() < Duration::from_secs(1),
        "stopping took {:?}",
        stopping.elapsed()
    );
    assert_eq!(outputs.closes(), 1, "the output closed with the mixer");
    drop(view_tx);
    assert!(
        Harness::new().stats.monitor().is_none(),
        "a mixer without a monitor has no monitor stats"
    );
}

const HOST_CHANNEL: &str = "00000000-0000-4000-8000-000000000005";
const GUEST_CHANNEL: &str = "00000000-0000-4000-8000-000000000008";

fn channel(levels: &AudioLevels, id: &str) -> (f64, f64) {
    let found = levels
        .channels
        .iter()
        .find(|level| level.channel_id == id)
        .unwrap_or_else(|| panic!("no reading for {id}"));
    (found.peak_db, found.rms_db)
}

fn assert_db(actual: (f64, f64), expected: (f64, f64), tolerance: f64) {
    assert!(
        (actual.0 - expected.0).abs() <= tolerance && (actual.1 - expected.1).abs() <= tolerance,
        "{actual:?} is not {expected:?} within {tolerance} dB"
    );
}

#[test]
fn meters_read_channels_and_master_after_the_mute() {
    let mut harness = Harness::with_doc(fixture());
    harness.run(2.0);
    let _ = harness.stats.take_levels();
    harness.run(0.1);
    let levels = harness.stats.take_levels().expect("levels");
    assert_eq!(levels.channels.len(), 2, "channels in mixer order");
    assert_eq!(levels.channels[0].channel_id, HOST_CHANNEL);
    assert_db(channel(&levels, HOST_CHANNEL), (-9.03, -12.04), 0.1);
    assert_db(channel(&levels, GUEST_CHANNEL), (-60.0, -60.0), 0.0);
    assert_db((levels.master.peak_db, levels.master.rms_db), (-10.97, -13.98), 0.1);
    assert_db((levels.overlay.peak_db, levels.overlay.rms_db), (-60.0, -60.0), 0.0);
    assert!(levels.reductions.is_empty());
}

#[test]
fn a_channel_outside_the_program_scene_keeps_its_meter_and_leaves_the_master() {
    let mut harness = Harness::with_doc(fixture());
    harness.edit(|doc| doc["project"]["scenes"][0]["elements"][0]["visibility"] = json!(false));
    harness.run(2.0);
    let _ = harness.stats.take_levels();
    harness.run(0.1);
    let levels = harness.stats.take_levels().expect("levels");
    assert_db(channel(&levels, HOST_CHANNEL), (-9.03, -12.04), 0.1);
    assert_db((levels.master.peak_db, levels.master.rms_db), (-60.0, -60.0), 0.0);
}

#[test]
fn a_fader_drag_leaves_the_meter_steady() {
    let mut harness = Harness::with_doc(fixture());
    harness.run(2.0);
    let _ = harness.stats.take_levels();
    for step in 0..10 {
        harness.edit(|doc| mixer(doc)["master"]["volume"] = json!(0.8 - f64::from(step) * 0.01));
        harness.run(0.02);
        let levels = harness.stats.take_levels().expect("levels");
        let (_, rms) = channel(&levels, HOST_CHANNEL);
        assert!((rms + 12.04).abs() < 0.2, "step {step}: host RMS {rms}");
    }
}

/// The values of one `mixer.set` over the document of `harness`, sent as the control thread does
/// between two passes.
fn set_live(harness: &mut Harness, live: &mut bridge_session::LiveMix, payload: Value) {
    let set = serde_json::from_value(payload).expect("payload");
    let loaded = harness.view.project.clone().expect("a document");
    live.set(&loaded.project.audio_mixer, &set)
        .expect("a strip that has it");
    harness.control.take_live(live.clone());
    harness.control.send_levels(&harness.view);
}

#[test]
fn a_live_fader_plays_without_a_new_graph_and_the_document_takes_over() {
    let mut harness = Harness::with_doc(fixture());
    harness.run(1.0);
    let plain = rms(left(harness.program(0.9, 1.0)));
    let mut live = bridge_session::LiveMix::default();
    assert_eq!(harness.core.queued_commands(), 0);

    let down = json!({ "target": "channel", "channelId": HOST_CHANNEL, "faderDb": -20.0 });
    set_live(&mut harness, &mut live, down);
    assert_eq!(harness.core.queued_commands(), 1, "one strip changed");
    harness.run(0.1);
    // The first block after it is the 10 ms ramp, the second one is quiet.
    let tap = harness.core.tap.as_ref().expect("tap");
    let last_loud = tap
        .as_chunks::<960>()
        .0
        .iter()
        .rposition(|block| rms(left(block)) > plain * 0.15)
        .expect("a loud block");
    assert!(
        (99..=101).contains(&last_loud),
        "the fader came down in block {last_loud}"
    );
    assert_close(rms(left(harness.program(1.04, 1.08))), plain * 0.1, 0.02);

    let same = json!({ "target": "channel", "channelId": HOST_CHANNEL, "faderDb": -20.0 });
    set_live(&mut harness, &mut live, same);
    assert_eq!(harness.core.queued_commands(), 0, "nothing changed");

    let half = json!({ "target": "master", "volume": 0.4 });
    set_live(&mut harness, &mut live, half);
    harness.run(0.2);
    assert_close(rms(left(harness.program(1.18, 1.28))), plain * 0.1 * 0.5, 0.02);

    // Another edit builds a new graph. The live values are in it.
    harness.edit(|doc| mixer(doc)["channels"][0]["name"] = json!("Anna"));
    harness.run(0.3);
    assert_close(rms(left(harness.program(1.35, 1.58))), plain * 0.1 * 0.5, 0.02);

    // The document gets the values, and the live ones go.
    harness.edit(|doc| {
        mixer(doc)["channels"][0]["faderDb"] = json!(-20.0);
        mixer(doc)["master"]["volume"] = json!(0.4);
    });
    harness.control.take_live(bridge_session::LiveMix::default());
    harness.run(0.4);
    assert_close(rms(left(harness.program(1.65, 1.98))), plain * 0.1 * 0.5, 0.02);
    assert_eq!(harness.stats.late_blocks(), 0);
}

fn live(levels: &AudioLevels, id: &str) -> bool {
    levels
        .channels
        .iter()
        .find(|channel| channel.channel_id == id)
        .expect("channel")
        .live
}

#[test]
fn a_channel_is_live_while_its_input_delivers_packets_and_not_200_ms_after() {
    let mut harness = Harness::with_doc(fixture());
    harness.run(2.0);
    let levels = harness.stats.take_levels().expect("levels");
    assert!(live(&levels, HOST_CHANNEL), "the microphone delivers");
    harness.fake.fail(&mic("mic-1"), &device_lost());
    harness.run(0.1);
    assert!(
        live(&harness.stats.take_levels().expect("levels"), HOST_CHANNEL),
        "packets came 100 ms ago"
    );
    harness.run(0.3);
    assert!(
        !live(&harness.stats.take_levels().expect("levels"), HOST_CHANNEL),
        "no packet for 300 ms"
    );
}

#[test]
fn an_input_of_silent_packets_is_live() {
    // A film that plays a quiet passage, or has a track of zeros, still delivers its packets.
    let mut harness = Harness::with_doc(fixture());
    harness.fake.script(
        mic("mic-1"),
        FakeScript {
            signal: FakeSignal::Silence,
            ..FakeScript::default()
        },
    );
    harness.run(2.0);
    let levels = harness.stats.take_levels().expect("levels");
    assert_db(channel(&levels, HOST_CHANNEL), (-60.0, -60.0), 0.0);
    assert!(live(&levels, HOST_CHANNEL));
}

#[test]
fn a_lost_microphone_reads_silence_within_100_ms() {
    let mut harness = Harness::with_doc(fixture());
    harness.run(2.0);
    harness.fake.fail(&mic("mic-1"), &device_lost());
    harness.run(0.1);
    let _ = harness.stats.take_levels();
    harness.run(0.05);
    let levels = harness.stats.take_levels().expect("levels");
    assert_db(channel(&levels, HOST_CHANNEL), (-60.0, -60.0), 0.0);
}

#[test]
fn levels_need_a_document_and_a_new_block() {
    let mut harness = Harness::with_doc(fixture());
    harness.run(1.0);
    assert!(harness.stats.take_levels().is_some());
    assert!(harness.stats.take_levels().is_none(), "no block since the last call");
    harness.view = ProgramView::default();
    harness.view_changed = true;
    harness.run(1.0);
    assert!(harness.stats.take_levels().is_none(), "no document");
}

#[test]
fn levels_return_after_a_panic() {
    let mut harness = Harness::with_doc(fixture());
    harness.run(3.0);
    harness.core.panic_next = true;
    harness.run(0.02);
    harness.run(2.0);
    let _ = harness.stats.take_levels();
    harness.run(0.1);
    let levels = harness.stats.take_levels().expect("levels");
    assert_db(channel(&levels, HOST_CHANNEL), (-9.03, -12.04), 0.1);
}

#[test]
fn a_compressor_reports_its_reduction_with_the_levels() {
    let mut doc = fixture_with_effects();
    // A threshold and ratio that the sine of the fake microphone surely passes.
    mixer(&mut doc)["channels"][0]["effects"][3]["parameters"]["thresholdDb"] = json!(-18);
    mixer(&mut doc)["channels"][0]["effects"][3]["parameters"]["ratio"] = json!(3);
    let mut harness = Harness::with_doc(doc);
    harness.run(2.0);
    let levels = harness.stats.take_levels().expect("levels");
    // The host channel's compressor, then the overlay bus's, which hears no voice.
    assert_eq!(levels.reductions.len(), 2, "{:?}", levels.reductions);
    assert_eq!(levels.reductions[0].effect_id, "00000000-0000-4000-8000-000000000012");
    assert!(levels.reductions[0].db < -0.5, "{}", levels.reductions[0].db);
    assert!(levels.reductions[0].db.is_finite());
    assert_eq!(levels.reductions[1].effect_id, "00000000-0000-4000-8000-000000000015");
    assert!(levels.reductions[1].db.abs() < 0.05, "{}", levels.reductions[1].db);
}

#[test]
fn a_silent_input_has_no_reduction() {
    let mut harness = Harness::with_doc(fixture_with_effects());
    harness.run(2.0);
    let sounding = harness.stats.take_levels().expect("levels");
    assert!(sounding.reductions[0].db < -0.5, "the sine is compressed first");
    // The device is back 2 s after the failure, so the compressor hears silence for a while.
    harness.fake.fail(&mic("mic-1"), &device_lost());
    harness.run(1.5);
    let levels = harness.stats.take_levels().expect("levels");
    assert_eq!(levels.reductions.len(), 2);
    assert!(levels.reductions[0].db > -0.05, "{}", levels.reductions[0].db);
}

// --- The monitor ---------------------------------------------------------------------------

/// The host channel's `monitoring`, and a harness whose monitor ring the test reads.
fn monitored(mode: &str) -> Harness {
    let mut doc = fixture();
    mixer(&mut doc)["channels"][0]["monitoring"] = json!(mode);
    let mut harness = Harness::with_doc(doc);
    harness.attach_monitor();
    harness
}

/// The monitor from `from` to `to` seconds after the start.
fn monitor_between(harness: &Harness, from: f64, to: f64) -> &[f32] {
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "block numbers")]
    let (first, last) = (
        (from * 100.0).round() as usize * 960,
        ((to * 100.0).round() as usize * 960).min(harness.monitor_sound().len()),
    );
    &harness.monitor_sound()[first..last]
}

#[test]
fn the_monitor_gets_what_the_sends_say() {
    for (mode, program, monitor) in [
        ("off", true, false),
        ("monitor", false, true),
        ("monitor-and-output", true, true),
    ] {
        let mut harness = monitored(mode);
        harness.run(3.0);
        assert_eq!(!silent(harness.program(1.0, 3.0)), program, "{mode}: program");
        assert_eq!(!silent(monitor_between(&harness, 1.0, 3.0)), monitor, "{mode}: monitor");
    }
}

#[test]
fn the_monitor_is_before_the_master() {
    let mut doc = fixture();
    mixer(&mut doc)["channels"][0]["monitoring"] = json!("monitor-and-output");
    mixer(&mut doc)["master"]["muted"] = json!(true);
    let mut harness = Harness::with_doc(doc);
    harness.attach_monitor();
    harness.run(3.0);
    assert!(
        silent(harness.program(1.0, 3.0)),
        "the master mute silences the program"
    );
    // The host mic is a 440 Hz sine of 0.5; the channel is at unity gain and centred.
    let heard = rms(left(monitor_between(&harness, 1.0, 3.0)));
    assert!(heard > 0.2, "the monitor still plays: {heard}");
    let mut loud = fixture();
    mixer(&mut loud)["channels"][0]["monitoring"] = json!("monitor-and-output");
    mixer(&mut loud)["master"]["volume"] = json!(0.1);
    let mut quiet = Harness::with_doc(loud);
    quiet.attach_monitor();
    quiet.run(3.0);
    assert_close(rms(left(monitor_between(&quiet, 1.0, 3.0))), heard, 0.001);
}

#[test]
fn solo_isolates_the_monitor_and_leaves_the_program_alone() {
    let quieter = FakeScript {
        signal: FakeSignal::Sine {
            hz: 440.0,
            amplitude: 0.25,
        },
        ..FakeScript::default()
    };
    let level = |solo: bool, host_muted: bool| {
        let mut doc = fixture();
        let channels = &mut mixer(&mut doc)["channels"];
        for index in 0..2 {
            channels[index]["monitoring"] = json!("monitor-and-output");
            channels[index]["muted"] = json!(index == 0 && host_muted);
        }
        channels[1]["solo"] = json!(solo);
        let mut harness = Harness::with_doc(doc);
        harness.fake.script(mic("mic-2"), quieter.clone());
        harness.attach_monitor();
        harness.run(3.0);
        (
            rms(left(harness.program(1.0, 3.0))),
            rms(left(monitor_between(&harness, 1.0, 3.0))),
        )
    };
    let both = level(false, false);
    let guest_alone = level(false, true);
    let guest_solo = level(true, false);
    assert!(
        both.1 > guest_alone.1 * 1.5,
        "the host adds to the monitor: {both:?} {guest_alone:?}"
    );
    assert_close(guest_solo.0, both.0, 0.001);
    assert_close(guest_solo.1, guest_alone.1, 0.001);
}

#[test]
fn unloading_the_document_silences_the_monitor_at_once() {
    let mut harness = monitored("monitor-and-output");
    harness.run(3.0);
    assert!(!silent(monitor_between(&harness, 2.0, 3.0)));
    harness.view = ProgramView::default();
    harness.view_changed = true;
    harness.run(1.0);
    assert!(
        silent(monitor_between(&harness, 3.1, 4.0)),
        "no block of the old mix is repeated"
    );
    assert_eq!(harness.monitor_sound().len(), 400 * 960, "the ring kept flowing");
}

#[test]
fn nan_and_a_loud_gain_leave_the_monitor_finite_and_inside_full_scale() {
    for (signal, fader_db) in [
        (FakeSignal::Constant(f32::NAN), 0.0),
        (FakeSignal::Constant(f32::INFINITY), 0.0),
        (FakeSignal::Constant(0.9), 6.0),
    ] {
        let mut doc = fixture();
        mixer(&mut doc)["channels"][0]["monitoring"] = json!("monitor-and-output");
        mixer(&mut doc)["channels"][0]["faderDb"] = json!(fader_db);
        let mut harness = Harness::with_doc(doc);
        harness.fake.script(
            mic("mic-1"),
            FakeScript {
                signal,
                ..FakeScript::default()
            },
        );
        harness.attach_monitor();
        harness.run(2.0);
        let heard = harness.monitor_sound();
        assert!(!heard.is_empty());
        assert!(
            heard.iter().all(|sample| sample.is_finite() && sample.abs() <= 1.0),
            "{signal:?} at {fader_db} dB"
        );
        if fader_db > 0.0 {
            assert!(
                heard.iter().any(|sample| (sample.abs() - 1.0).abs() < f32::EPSILON),
                "the loud signal reaches full scale and stops there"
            );
        }
    }
}

/// The program of 3 s with the monitor in one of four states, as bits.
fn program_with_monitor(state: &str) -> (Vec<u32>, u64, u64) {
    let mut doc = fixture_with_effects();
    mixer(&mut doc)["channels"][0]["monitoring"] = json!("monitor-and-output");
    let mut harness = Harness::with_doc(doc);
    match state {
        "none" => {}
        "playing" => harness.attach_monitor(),
        "never read" => {
            // The reader lives to the end of the function: the ring fills and drops.
            let reader = harness.new_monitor_ring();
            harness.run(3.0);
            let dropped = reader.dropped_frames();
            return (
                harness
                    .program(0.5, 2.9)
                    .iter()
                    .map(|sample| sample.to_bits())
                    .collect(),
                harness.stats.blocks(),
                dropped,
            );
        }
        "abandoned" => drop(harness.new_monitor_ring()),
        other => panic!("{other}"),
    }
    harness.run(3.0);
    (
        harness
            .program(0.5, 2.9)
            .iter()
            .map(|sample| sample.to_bits())
            .collect(),
        harness.stats.blocks(),
        0,
    )
}

#[test]
fn the_program_does_not_depend_on_the_monitor() {
    let (reference, blocks, _) = program_with_monitor("none");
    assert!(reference.iter().any(|bits| *bits != 0));
    for state in ["playing", "never read", "abandoned"] {
        let (program, other_blocks, _) = program_with_monitor(state);
        assert!(program == reference, "{state}: the program changed");
        assert_eq!(other_blocks, blocks, "{state}: blocks");
    }
}

#[test]
fn a_full_monitor_ring_drops_frames_and_counts_them() {
    let (_, blocks, dropped) = program_with_monitor("never read");
    // The ring holds 1 s; the mixer made 300 blocks, 200 of which did not fit.
    assert_eq!(blocks, 300);
    assert!(dropped >= 190 * 480, "{dropped} frames dropped");
}

#[test]
fn the_mix_does_not_allocate_with_a_monitor() {
    let mut doc = fixture_with_effects();
    mixer(&mut doc)["channels"][0]["monitoring"] = json!("monitor-and-output");
    let mut harness = Harness::with_doc(doc);
    harness.core.tap = None;
    harness.run(1.0);
    // Rings nobody reads: each fills inside the window and then drops frames.
    let (first, first_reader) = monitor_ring();
    let (second_writer, second_reader) = monitor_ring();
    let mut second = Some(second_writer);
    harness.monitor.rings.push(Some(first)).expect("room in the queue");
    harness.play(
        &sine_clip(4_800),
        &VoiceSettings {
            looping: true,
            ..voice()
        },
    );
    let mut time = harness.now;
    for block in 0..1500_u32 {
        time += 10 * MS;
        harness.fake.pump(time);
        match block {
            // A swap in the window: the old writer leaves through the garbage queue.
            400 => harness
                .monitor
                .rings
                .push(Some(second.take().expect("once")))
                .expect("room"),
            // And the monitor stops.
            1000 => harness.monitor.rings.push(None).expect("room"),
            _ => {}
        }
        assert_no_alloc(|| harness.core.run_due(time));
        while harness.monitor.garbage.pop().is_ok() {}
    }
    assert!(first_reader.dropped_frames() > 0, "the first ring was full");
    assert!(harness.ended_voices().is_empty(), "the loop plays on");
    assert!(second_reader.dropped_frames() > 0, "the second ring was full");
    assert_eq!(harness.stats.panics(), 0);
}

// --- Step K: a voice meets the picture of its moment -----------------------------------------

/// Starts a voice and returns the capture time the bus gives its first sound, and the start of
/// the block that took the start, which is the moment the voice was started at.
fn voice_capture_and_start(doc: Value) -> (i128, i128) {
    let mut harness = Harness::with_doc(doc);
    harness.core.tap = None;
    harness.run(1.0);
    let mut subscription = harness.bus.subscribe(0, 0).expect("subscription");
    next_voice_capture_and_start(&mut harness, &mut subscription)
}

/// The same for a mix that already plays, which `subscription` reads in step.
fn next_voice_capture_and_start(harness: &mut Harness, subscription: &mut PcmSubscription) -> (i128, i128) {
    // The block that takes the start ends at `next_due_ns`.
    let started = harness.core.next_due_ns() - crate::block::BLOCK_NS;
    harness.play(&constant_clip(48_000, 0.2), &voice());
    let mut out = vec![0.0; 480 * 2];
    let mut at = harness.now;
    for _ in 0..200 {
        at += 10 * MS;
        harness.run_until(at);
        let capture = subscription.next_capture_ns().expect("capture time");
        let read = subscription.read(&mut out);
        assert_eq!((read.filled, read.dropped), (0, 0), "the bus ran in step");
        if let Some(frame) = left(&out).position(|sample| sample != 0.0) {
            let ns = i128::from(capture) + i128::try_from(frame).expect("frame") * 1_000_000_000 / 48_000;
            return (ns, i128::from(started));
        }
    }
    panic!("the voice never sounded");
}

#[test]
fn a_voice_comes_out_of_the_bus_where_the_bus_says_it_was_started() {
    // Without effects: the wait is the 1472 frames of a captured sound's way.
    let (capture, started) = voice_capture_and_start({
        let mut doc = fixture();
        for channel in mixer(&mut doc)["channels"].as_array_mut().expect("channels") {
            channel["muted"] = json!(true);
        }
        mixer(&mut doc)["overlay"]["faderDb"] = json!(0);
        doc
    });
    assert!((capture - started).abs() <= 21_000, "{} ns off", capture - started);
}

#[test]
fn a_voice_meets_the_picture_through_channel_overlay_and_master_effects() {
    // The fixture's host channel has a compressor and a limiter (528 frames), the overlay bus a
    // compressor (288) and the master a limiter (240).
    let (capture, started) = voice_capture_and_start(voices_only());
    assert!((capture - started).abs() <= 21_000, "{} ns off", capture - started);
    // A longer overlay chain: the voice waits less, the sound arrives at the same time.
    let mut doc = voices_only();
    mixer(&mut doc)["overlay"]["effects"] = json!([
        { "id": "00000000-0000-4000-8000-0000000000a1", "name": "Limiter", "type": "limiter", "enabled": true,
          "parameters": { "ceilingDb": -1, "releaseMs": 80, "lookaheadMs": 20 } }
    ]);
    let (capture, started) = voice_capture_and_start(doc);
    assert!((capture - started).abs() <= 21_000, "{} ns off", capture - started);
    // No effect on any channel, only a master limiter.
    let mut doc = voices_only();
    for channel in mixer(&mut doc)["channels"].as_array_mut().expect("channels") {
        channel["effects"] = json!([]);
    }
    mixer(&mut doc)["overlay"]["effects"] = json!([]);
    let (capture, started) = voice_capture_and_start(doc);
    assert!((capture - started).abs() <= 21_000, "{} ns off", capture - started);
}

/// The fixture with both channels muted, the overlay fader at 0 dB and no effects at all.
fn voices_only_without_effects() -> Value {
    let mut doc = fixture();
    for channel in mixer(&mut doc)["channels"].as_array_mut().expect("channels") {
        channel["muted"] = json!(true);
    }
    mixer(&mut doc)["overlay"]["faderDb"] = json!(0);
    doc
}

#[test]
fn a_stop_is_heard_with_the_picture_of_its_moment() {
    // With the 528 frames of the host channel and the 240 of the master, and without effects. The
    // overlay compressor would hide the first frame of the fade.
    let mut with_effects = voices_only();
    mixer(&mut with_effects)["overlay"]["effects"] = json!([]);
    for doc in [voices_only_without_effects(), with_effects] {
        let mut harness = Harness::with_doc(doc);
        harness.core.tap = None;
        harness.run(1.0);
        let mut subscription = harness.bus.subscribe(0, 0).expect("subscription");
        let voice = harness.play(&constant_clip(480_000, 0.2), &voice());
        let mut out = vec![0.0; 480 * 2];
        let mut at = harness.now;
        for _ in 0..50 {
            at += 10 * MS;
            harness.run_until(at);
            subscription.read(&mut out);
        }
        let level = out[0];
        assert!(level > 0.1, "the voice sounds: {level}");
        let stopped = i128::from(harness.core.next_due_ns() - crate::block::BLOCK_NS);
        harness.stop_voice(voice);
        let mut fades = None;
        for _ in 0..20 {
            at += 10 * MS;
            harness.run_until(at);
            let capture = subscription.next_capture_ns().expect("capture time");
            subscription.read(&mut out);
            if let Some(frame) = left(&out).position(|sample| sample < level - 1e-5) {
                fades = Some(i128::from(capture) + i128::try_from(frame).expect("frame") * 1_000_000_000 / 48_000);
                break;
            }
        }
        let fades = fades.expect("the voice fades");
        assert!((fades - stopped).abs() <= 21_000, "{} ns off", fades - stopped);
        harness.run(0.2);
        assert_eq!(harness.ended_voices(), vec![(voice.0, voice.1, false)]);
    }
}

#[test]
fn a_restart_of_a_sound_leaves_no_silence_on_the_program() {
    for doc in [voices_only_without_effects(), voices_only()] {
        let mut harness = Harness::with_doc(doc);
        harness.run(0.2);
        let old = harness.play(&constant_clip(480_000, 0.2), &voice());
        harness.run(0.3);
        // What Studio sends for a restart.
        harness.stop_voice(old);
        harness.play(&constant_clip(480_000, 0.2), &voice());
        harness.run(0.5);
        let mut gap = 0;
        let mut longest = 0;
        for sample in left(harness.program(0.4, 0.95)) {
            gap = if sample.abs() < 0.01 { gap + 1 } else { 0 };
            longest = longest.max(gap);
        }
        assert!(longest <= 480, "{longest} silent frames");
        assert_eq!(harness.ended_voices(), vec![(old.0, old.1, false)]);
    }
}

/// A limiter with this lookahead.
fn limiter(id: u32, lookahead_ms: u64) -> Value {
    json!({ "id": format!("00000000-0000-4000-8000-{id:012}"), "name": "Limiter", "type": "limiter", "enabled": true,
        "parameters": { "ceilingDb": -1, "releaseMs": 80, "lookaheadMs": lookahead_ms } })
}

/// The writer lines the picture up while somebody drags a slider. The graph is swapped every 50 ms
/// then, the delay lines get a new delay in the middle of a crossfade, and the bus must still say
/// when each sample was captured.
#[test]
fn a_dragged_lookahead_keeps_the_capture_time_true() {
    let capture_ns = |frames: usize| i128::try_from(frames).expect("frames") * 1_000_000_000 / 48_000;
    let mut harness = Harness::with_doc(voices_only());
    harness.core.tap = None;
    harness.run(1.0);
    let mut subscription = harness.bus.subscribe(0, 0).expect("subscription");
    let mut out = vec![0.0; 480 * 2];
    let mut latencies = HashSet::new();
    let mut last = None;
    for step in 0..52_u64 {
        // The master's limiter delays the whole mix, the host channel's the other channels. Every
        // fifth step is swapped in, so neither period is a multiple of five.
        harness.edit(|doc| {
            mixer(doc)["master"]["effects"] = json!([limiter(1, 1 + step % 19)]);
            mixer(doc)["channels"][0]["effects"] = json!([limiter(2, 1 + step % 13)]);
        });
        harness.run_until(harness.now + 10 * MS);
        let latency = subscription.latency_frames();
        let capture = i128::from(subscription.next_capture_ns().expect("capture time"));
        if let Some((capture_before, latency_before)) = last {
            let moved = i128::from(10 * MS) - (capture_ns(latency) - capture_ns(latency_before));
            assert_eq!(capture - capture_before, moved, "step {step}");
        }
        last = Some((capture, latency));
        latencies.insert(latency);
        let read = subscription.read(&mut out);
        assert_eq!((read.filled, read.dropped), (0, 0), "step {step}");
    }
    assert!(latencies.len() >= 7, "the drag changed the latency: {latencies:?}");

    // The last document: 14 ms on the master and 13 ms on the host channel.
    for _ in 0..10 {
        harness.run_until(harness.now + 10 * MS);
        subscription.read(&mut out);
    }
    assert_eq!(subscription.latency_frames(), 1_472 + 624 + 672);
    let (capture, started) = next_voice_capture_and_start(&mut harness, &mut subscription);
    assert!((capture - started).abs() <= 21_000, "{} ns off", capture - started);
}

#[test]
fn a_chain_of_60_ms_keeps_the_capture_time_true_and_the_bus_full() {
    let mut doc = voices_only();
    let channel = &mut mixer(&mut doc)["channels"][0]["effects"];
    let compressor = channel
        .as_array()
        .and_then(|effects| effects.iter().find(|effect| effect["type"] == "compressor"))
        .cloned()
        .expect("compressor");
    *channel = json!([compressor, limiter(1, 20), limiter(2, 20)]);
    mixer(&mut doc)["master"]["effects"] = json!([limiter(3, 20)]);

    let (capture, started) = voice_capture_and_start(doc.clone());
    assert!((capture - started).abs() <= 21_000, "{} ns off", capture - started);

    let mut harness = Harness::with_doc(doc);
    harness.run(1.0);
    harness.start_writer();
    harness.run(10.0);
    let latency = harness
        .writer
        .as_ref()
        .map(|writer| writer.subscription.latency_frames());
    assert_eq!(latency, Some(1_472 + 288 + 960 + 960 + 960));
    assert_eq!((harness.filled(), harness.dropped()), (0, 0));
}

#[test]
fn the_bus_knows_the_latency_of_the_graph_that_plays() {
    let mut harness = Harness::with_doc(fixture());
    harness.run(1.0);
    let subscription = harness.bus.subscribe(0, 0).expect("subscription");
    assert_eq!(subscription.latency_frames(), 1_472, "no effects");
    drop(subscription);
    // The host channel has a compressor and a 5 ms limiter, the master a 5 ms limiter.
    harness.edit(|doc| *doc = fixture_with_effects());
    harness.run(0.5);
    let subscription = harness.bus.subscribe(0, 0).expect("subscription");
    assert_eq!(subscription.latency_frames(), 1_472 + 288 + 240 + 240);
    drop(subscription);
    // Without a document nothing delays the sound.
    harness.view = ProgramView::default();
    harness.view_changed = true;
    harness.run(0.5);
    let subscription = harness.bus.subscribe(0, 0).expect("subscription");
    assert_eq!(subscription.latency_frames(), 1_472);
}

// --- The recorder's bus (stage 10, R1) ---------------------------------------------------------

/// Reads everything `subscription` holds. The count equals what is there, so nothing is dropped.
fn drain(subscription: &mut PcmSubscription) -> Vec<f32> {
    let mut out = vec![0.0; subscription.available_frames() * 2];
    let read = subscription.read(&mut out);
    assert_eq!((read.filled, read.dropped), (0, 0));
    out
}

#[test]
fn both_buses_get_the_same_samples_and_times() {
    let mut harness = Harness::new();
    harness.run(1.0);
    let mut stream = harness.bus.subscribe(0, 0).expect("stream subscription");
    let mut record = harness.record.subscribe(0, 0).expect("record subscription");
    let first_block = usize::try_from(harness.stats.blocks()).expect("blocks");
    harness.run(1.0);
    assert_eq!(stream.next_capture_ns(), record.next_capture_ns());
    assert_eq!(stream.latency_frames(), record.latency_frames());
    let (stream, record) = (drain(&mut stream), drain(&mut record));
    assert!(record.len() >= 90 * 960, "{} samples", record.len());
    assert!(!silent(&record), "the bus carries sound");
    assert_eq!(stream, record);
    let tap = harness.core.tap.as_ref().expect("tap");
    assert_eq!(record[..], tap[first_block * 960..first_block * 960 + record.len()]);
}

#[test]
fn an_unread_record_bus_costs_the_stream_nothing() {
    let mut harness = Harness::new();
    harness.run(1.0);
    harness.start_writer();
    let record = harness.record.subscribe(0, 0).expect("record subscription");
    harness.run(3.0);
    assert!(record.available_frames() > 0);
    assert_eq!((harness.filled(), harness.dropped()), (0, 0));
    assert_eq!(harness.stats.pcm_overflow_frames(), 0, "the stream's bus lost nothing");
    assert!(
        harness.stats.record_overflow_frames() > 1_000,
        "the full record bus was counted on its own"
    );
}

#[test]
fn an_unread_stream_bus_costs_the_recorder_nothing() {
    let mut harness = Harness::new();
    harness.run(1.0);
    let stream = harness.bus.subscribe(0, 0).expect("stream subscription");
    let mut record = harness.record.subscribe(0, 0).expect("record subscription");
    let first_block = usize::try_from(harness.stats.blocks()).expect("blocks");
    let mut heard = Vec::new();
    for _ in 0..30 {
        harness.run(0.1);
        heard.extend(drain(&mut record));
    }
    assert!(stream.available_frames() > 0);
    assert_eq!(
        harness.stats.record_overflow_frames(),
        0,
        "the recorder's bus lost nothing"
    );
    assert!(
        harness.stats.pcm_overflow_frames() > 1_000,
        "the full stream bus was counted"
    );
    assert!(heard.len() >= 290 * 960, "{} samples", heard.len());
    let tap = harness.core.tap.as_ref().expect("tap");
    assert_eq!(heard[..], tap[first_block * 960..first_block * 960 + heard.len()]);
}

#[test]
fn the_record_bus_knows_the_latency_of_the_graph_that_plays() {
    let mut harness = Harness::with_doc(fixture());
    harness.run(1.0);
    assert_eq!(
        harness.record.subscribe(0, 0).expect("subscription").latency_frames(),
        1_472
    );
    harness.edit(|doc| *doc = fixture_with_effects());
    harness.run(0.5);
    assert_eq!(
        harness.record.subscribe(0, 0).expect("subscription").latency_frames(),
        1_472 + 288 + 240 + 240
    );
    harness.view = ProgramView::default();
    harness.view_changed = true;
    harness.run(0.5);
    assert_eq!(
        harness.record.subscribe(0, 0).expect("subscription").latency_frames(),
        1_472
    );
}

#[test]
fn both_idle_buses_are_trimmed() {
    let mut harness = Harness::new();
    harness.run(3.0);
    // With a reserve of 40_000 nothing is skipped, so what a subscription finds is what the bus kept.
    for bus in [&harness.bus, &harness.record] {
        let kept = bus.subscribe(40_000, 0).expect("subscription").available_frames();
        assert!((1..=IDLE_KEEP_FRAMES + 6 * 480).contains(&kept), "{kept} frames kept");
    }
}

#[test]
fn a_mixer_fills_the_record_bus_and_gives_it_back() {
    use crate::mixer::{Mixer, MixerConfig};

    let config = |view, record: Option<PcmBus>, pcm: PcmBus| MixerConfig {
        view,
        live: tokio::sync::watch::channel(bridge_session::LiveMix::default()).1,
        sessions: Arc::new(AudioManager::manual(
            Box::new(FakeAudioSessions::manual()),
            Duration::ZERO,
            Duration::ZERO,
        )),
        pcm,
        record,
        events: None,
        test_tone: None,
        monitor: None,
        loopback: bridge_platform::LoopbackState::default(),
        voices: None,
        pages: bridge_platform::PageSound::default(),
        attended: None,
    };
    let (view_tx, view_rx) = tokio::sync::watch::channel(view(&fixture(), 1));
    let (bus, record) = (PcmBus::new(), PcmBus::new());
    let taken = record.take_producer().expect("producer");
    assert!(
        Mixer::spawn(config(view_rx.clone(), Some(record.clone()), bus.clone())).is_err(),
        "one mixer per record bus"
    );
    assert!(!bus.mixer_running(), "the stream's bus came back");
    drop(taken);
    let mixer = Mixer::spawn(config(view_rx, Some(record.clone()), bus.clone())).expect("mixer");
    assert!(bus.mixer_running() && record.mixer_running());
    let subscription = record.subscribe(960, 480).expect("subscription");
    let started = Instant::now();
    while mixer.stats().blocks() < 40 && started.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(subscription.available_frames() >= 20 * 480);
    drop(mixer);
    assert!(!bus.mixer_running() && !record.mixer_running());
    drop(view_tx);
}

// --- System audio (stage 9, I) ---------------------------------------------------------------

/// The host channel reads `system` instead of its microphone, in `mode`.
fn system_channel(mode: &str) -> Harness {
    let mut doc = fixture();
    mixer(&mut doc)["channels"][0]["monitoring"] = json!(mode);
    doc["project"]["sources"][0]["deviceId"] = json!("system");
    let mut harness = Harness::with_doc(doc);
    harness.attach_monitor();
    harness
}

#[test]
fn a_minute_without_system_packets_is_silence_without_an_error() {
    let mut harness = system_channel("monitor-and-output");
    harness
        .fake
        .gap(&AudioKey::System, START_NS + 2 * SECOND, START_NS + 62 * SECOND);
    harness.run(65.0);
    assert!(silent(harness.program(2.2, 62.0)), "the program is silent");
    assert!(silent(monitor_between(&harness, 2.2, 62.0)), "the monitor is silent");
    assert_eq!(harness.events(), vec![], "no source.error for silence");
    let back = harness.sound_returns_at(62.0).expect("the sound returns");
    assert!(back <= 62.2, "back at {back} s");
}

#[test]
fn plain_loopback_takes_system_audio_out_of_the_monitor_and_keeps_it_on_the_program() {
    let mut harness = system_channel("monitor-and-output");
    harness.run(2.0);
    assert!(
        !silent(monitor_between(&harness, 1.0, 2.0)),
        "process loopback: in the monitor"
    );
    assert!(!silent(harness.program(1.0, 2.0)));
    // The fallback starts: the control sees it at its next pass and rebuilds the graph.
    harness.loopback.set_endpoint(Some("speakers-1".to_owned()));
    harness.run(2.0);
    assert!(
        silent(monitor_between(&harness, 3.0, 4.0)),
        "fallback: out of the monitor"
    );
    assert!(!silent(harness.program(3.0, 4.0)), "fallback: still on the program");
    // Process loopback again.
    harness.loopback.set_endpoint(None);
    harness.run(2.0);
    assert!(!silent(monitor_between(&harness, 5.0, 6.0)), "back in the monitor");
    assert!(!silent(harness.program(5.0, 6.0)));
}

#[test]
fn a_fallback_leaves_channels_without_system_audio_in_the_monitor() {
    let mut doc = fixture();
    mixer(&mut doc)["channels"][0]["monitoring"] = json!("monitor-and-output");
    let mut harness = Harness::with_doc(doc);
    harness.attach_monitor();
    harness.loopback.set_endpoint(Some("speakers-1".to_owned()));
    harness.run(3.0);
    assert!(
        !silent(monitor_between(&harness, 1.0, 3.0)),
        "a microphone channel keeps its monitor"
    );
}

// --- Overlay voices (stage 9, J) ---------------------------------------------------------------

fn voice() -> VoiceSettings {
    VoiceSettings {
        volume_db: 0.0,
        muted: false,
        looping: false,
        playback_rate: 1.0,
        start_sec: 0.0,
        end_sec: None,
    }
}

/// A stereo clip of 440 Hz at 0.7.
fn sine_clip(frames: usize) -> Arc<AudioClip> {
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        reason = "a test signal"
    )]
    let samples: Vec<f32> = (0..frames)
        .flat_map(|frame| {
            let value = (0.7 * (std::f64::consts::TAU * 440.0 * frame as f64 / 48_000.0).sin()) as f32;
            [value, value]
        })
        .collect();
    Arc::new(AudioClip {
        channels: 2,
        samples: samples.into(),
    })
}

fn constant_clip(frames: usize, value: f32) -> Arc<AudioClip> {
    Arc::new(AudioClip {
        channels: 1,
        samples: vec![value; frames].into(),
    })
}

/// The fixture with its effects, both channels muted so that only voices sound, and the overlay
/// fader at 0 dB.
fn voices_only() -> Value {
    let mut doc = fixture_with_effects();
    for channel in mixer(&mut doc)["channels"].as_array_mut().expect("channels") {
        channel["muted"] = json!(true);
    }
    mixer(&mut doc)["overlay"]["faderDb"] = json!(0);
    doc
}

fn bits(samples: &[f32]) -> Vec<u32> {
    samples.iter().map(|sample| sample.to_bits()).collect()
}

#[test]
fn a_voice_reaches_the_program_after_the_master_and_the_monitor_before_it() {
    let mut doc = fixture();
    for channel in mixer(&mut doc)["channels"].as_array_mut().expect("channels") {
        channel["muted"] = json!(true);
    }
    mixer(&mut doc)["overlay"]["faderDb"] = json!(0);
    let mut harness = Harness::with_doc(doc);
    harness.attach_monitor();
    harness.run(0.5);
    assert!(silent(harness.program(0.2, 0.5)), "nothing plays before the voice");
    harness.play(&constant_clip(48_000, 0.5), &voice());
    harness.run(0.5);
    // The master volume of the fixture is 0.8 and the monitor does not pass the master.
    let program = harness.program(0.8, 0.95);
    assert!(
        left(program).all(|sample| (sample - 0.4).abs() < 1e-6),
        "program {:?}",
        &program[..4]
    );
    assert!(right(program).all(|sample| (sample - 0.4).abs() < 1e-6));
    let monitor = &harness.monitor_sound()[80 * 960..95 * 960];
    assert!(
        left(monitor).all(|sample| (sample - 0.5).abs() < 1e-6),
        "monitor {:?}",
        &monitor[..4]
    );
}

#[test]
fn voices_keep_time_without_a_document() {
    let mut harness = Harness::with_doc(voices_only());
    harness.run(0.2);
    harness.view = ProgramView::default();
    harness.view_changed = true;
    harness.run(0.2);
    // 0.3 s of sound, played while nothing is loaded.
    harness.play(&constant_clip(14_400, 0.5), &voice());
    harness.run(0.2);
    assert!(harness.ended_voices().is_empty(), "0.2 s of 0.3 s");
    harness.run(0.2);
    assert_eq!(
        harness.ended_voices(),
        vec![(0, 1, false)],
        "it ended on time, not aborted"
    );
    assert!(silent(harness.program(0.6, 0.8)), "nothing is heard without a graph");
    // The document comes back and a new voice is heard.
    harness.edit(|_| {});
    harness.run(0.3);
    harness.play(&constant_clip(48_000, 0.5), &voice());
    harness.run(0.3);
    assert!(!silent(harness.program(1.2, 1.3)));
}

#[test]
fn a_hundred_graph_swaps_and_scene_switches_leave_a_voice_untouched() {
    fn run(swaps: bool) -> Vec<u32> {
        let mut harness = Harness::with_doc(voices_only());
        harness.run(0.2);
        harness.play(
            &sine_clip(4_800),
            &VoiceSettings {
                looping: true,
                ..voice()
            },
        );
        for swap in 0..100_u32 {
            if swaps {
                harness.edit(|doc| mixer(doc)["channels"][0]["faderDb"] = json!(f64::from(swap % 7) - 3.0));
                if swap % 2 == 1 {
                    harness.view.scene_id = None;
                }
            }
            harness.run(0.03);
        }
        assert!(harness.ended_voices().is_empty());
        bits(harness.program(0.3, 3.1)).clone()
    }
    let still = run(false);
    let swapped = run(true);
    assert!(still.len() > 100_000);
    assert_eq!(still, swapped, "the voice and the overlay bus did not notice");
}

#[test]
fn a_panic_aborts_the_voices_and_the_next_voice_plays() {
    let mut harness = Harness::with_doc(voices_only());
    let first = harness.play(&constant_clip(480_000, 0.5), &voice());
    let second = harness.play(
        &sine_clip(480_000),
        &VoiceSettings {
            looping: true,
            ..voice()
        },
    );
    harness.run(1.0);
    assert!(!silent(harness.program(0.5, 1.0)));
    harness.core.panic_next = true;
    harness.run(0.02);
    assert_eq!(harness.stats.panics(), 1);
    let mut ended = harness.ended_voices();
    ended.sort_unstable();
    assert_eq!(ended, vec![(first.0, first.1, true), (second.0, second.1, true)]);
    harness.run(1.0);
    assert!(silent(harness.program(1.2, 2.0)), "both are over");
    harness.play(&constant_clip(48_000, 0.5), &voice());
    harness.run(0.5);
    assert!(!silent(harness.program(2.1, 2.4)), "the next voice plays");
    assert_eq!(harness.stats.panics(), 1);
}

#[test]
fn the_overlay_level_reads_a_voice_after_the_fader() {
    // Without the compressor of the fixture, which adds make-up gain.
    let mut doc = voices_only();
    mixer(&mut doc)["overlay"]["effects"] = json!([]);
    let mut harness = Harness::with_doc(doc);
    harness.run(0.5);
    let quiet = harness.stats.take_levels().expect("levels");
    assert_db((quiet.overlay.peak_db, quiet.overlay.rms_db), (-60.0, -60.0), 0.0);
    harness.play(&constant_clip(480_000, 0.5), &voice());
    harness.run(1.0);
    let levels = harness.stats.take_levels().expect("levels");
    assert_db((levels.overlay.peak_db, levels.overlay.rms_db), (-6.02, -6.02), 0.1);
    harness.edit(|doc| mixer(doc)["overlay"]["faderDb"] = json!(-6));
    harness.run(0.2);
    // The peak holds the highest value since the last reading, which includes the ramp.
    harness.stats.take_levels().expect("levels");
    harness.run(0.5);
    let levels = harness.stats.take_levels().expect("levels");
    assert_db((levels.overlay.peak_db, levels.overlay.rms_db), (-12.04, -12.04), 0.1);
}

#[test]
fn a_stopped_voice_fades_out_on_the_program() {
    let mut harness = Harness::with_doc(voices_only());
    harness.run(0.2);
    let voice = harness.play(&constant_clip(480_000, 0.5), &voice());
    harness.run(0.5);
    harness.stop_voice(voice);
    harness.run(0.5);
    assert_eq!(harness.ended_voices(), vec![(voice.0, voice.1, false)]);
    let program = harness.program(0.9, 1.0);
    assert!(silent(program));
}

// --- Video layers ----------------------------------------------------------------------------

/// The keys of the video sessions that are open.
fn video_keys(harness: &Harness) -> Vec<VideoKey> {
    harness
        .manager
        .sessions()
        .into_iter()
        .filter_map(|(key, _)| match key {
            AudioKey::Video(key) => Some(key),
            _ => None,
        })
        .collect()
}

/// What the renderer plays for `source` in the Program scene of the harness.
fn picture_key(harness: &Harness, source: &str) -> Option<VideoKey> {
    let loaded = harness.view.project.as_ref()?;
    let scene = harness.view.scene()?;
    scene_video_key(&loaded.project, scene, &SourceId::from(source))?.ok()
}

#[test]
fn the_sound_of_a_video_layer_is_the_sound_of_its_picture() {
    let mut doc = fixture();
    with_video(&mut doc, 0);
    let mut harness = Harness::with_doc(doc);
    harness.run(1.0);
    let wanted = picture_key(&harness, VIDEO_SOURCE).expect("a picture");
    assert!(wanted.sound, "the channel asks for the sound");
    assert_eq!(
        video_keys(&harness),
        [wanted],
        "the same key as the picture, with its sound on"
    );
    assert_eq!(harness.fake.opens(), 3, "two microphones and the video");
    // The video has no meter of its own: it is a source of the channel.
    assert_eq!(harness.events(), vec![]);
}

#[test]
fn two_elements_of_one_source_open_one_session_and_play_the_first() {
    let mut doc = fixture();
    with_video(&mut doc, 0);
    show_video_again(&mut doc);
    let mut harness = Harness::with_doc(doc);
    harness.run(1.0);
    let wanted = picture_key(&harness, VIDEO_SOURCE).expect("a picture");
    assert_eq!(video_keys(&harness), [wanted]);
    // The first element: the other one starts the file at 3 s.
    harness.edit(|doc| set_visible(doc, VIDEO_ELEMENT, false));
    harness.run(1.0);
    let second = picture_key(&harness, VIDEO_SOURCE).expect("a picture");
    assert_eq!(second.start_ms, 3000, "the visible element is the second");
    harness.edit(|doc| set_visible(doc, VIDEO_ELEMENT_2, false));
    // The session of the key that went lingers 10 s, then closes.
    harness.run(13.0);
    assert_eq!(video_keys(&harness), []);
}

#[test]
fn a_hidden_video_layer_has_no_session_and_a_shown_one_gets_it() {
    let mut doc = fixture();
    with_video(&mut doc, 0);
    set_visible(&mut doc, VIDEO_ELEMENT, false);
    let mut harness = Harness::with_doc(doc);
    harness.run(1.0);
    assert_eq!(video_keys(&harness), []);
    assert_eq!(harness.fake.opens(), 2, "only the microphones");
    assert_eq!(harness.events(), vec![], "nothing to report");
    harness.edit(|doc| set_visible(doc, VIDEO_ELEMENT, true));
    harness.run(1.0);
    assert_eq!(video_keys(&harness).len(), 1);
}

#[test]
fn a_video_layer_on_another_scene_is_silent() {
    let mut doc = fixture();
    with_video(&mut doc, 0);
    // Program shows a second scene that has no video.
    let mut second = doc["project"]["scenes"][0].clone();
    second["id"] = json!("scene-without-video");
    second["elements"] = json!([]);
    doc["project"]["scenes"].as_array_mut().expect("scenes").push(second);
    let mut harness = Harness::with_doc(doc);
    harness.view.scene_id = Some(bridge_contract::SceneId::from("scene-without-video"));
    harness.run(1.0);
    assert_eq!(video_keys(&harness), []);
}

#[test]
fn a_video_without_a_file_is_silent_and_the_picture_reports_it() {
    let mut doc = fixture();
    with_video(&mut doc, 0);
    doc["project"]["assets"]
        .as_array_mut()
        .expect("assets")
        .last_mut()
        .expect("asset")["metadata"]
        .as_object_mut()
        .expect("metadata")
        .remove("sha256");
    let mut harness = Harness::with_doc(doc);
    harness.run(3.0);
    assert_eq!(video_keys(&harness), []);
    assert_eq!(
        harness.events(),
        vec![],
        "the renderer reports the picture, not the mix"
    );
}

#[test]
fn an_error_of_the_picture_is_neither_reported_nor_cleared_by_the_mix() {
    let mut doc = fixture();
    with_video(&mut doc, 0);
    let mut harness = Harness::with_doc(doc);
    let key = AudioKey::Video(picture_key(&harness, VIDEO_SOURCE).expect("a picture"));
    harness.fake.set_open_error(&key, Some(device_lost()));
    harness.run(3.0);
    assert_eq!(harness.events(), vec![], "a failed video sound is not a source error");
    harness.fake.set_open_error(&key, None);
    harness.run(4.0);
    assert_eq!(harness.events(), vec![], "and its recovery is not one either");
    assert_eq!(video_keys(&harness).len(), 1, "it plays again");
}

/// What a video decoder says on the sink of the film's sound when its file or its stream fails.
fn missing_film() -> LiveError {
    LiveError {
        code: source_error_code::ASSET_MISSING,
        message: "the video file is not in the Bridge cache".to_owned(),
    }
}

#[test]
fn a_film_whose_decoder_fails_is_reported_by_the_mix_once_and_its_recovery_too() {
    let mut doc = fixture();
    with_video(&mut doc, 0);
    let mut harness = Harness::with_doc(doc);
    let key = AudioKey::Video(picture_key(&harness, VIDEO_SOURCE).expect("a picture"));
    harness.fake.set_open_error(&key, Some(missing_film()));
    harness.run(6.0);
    let events = harness.events();
    assert_eq!(events.len(), 1, "once per cause and revision: {events:?}");
    match &events[0] {
        AudioSourceEvent::Error(error) => {
            assert_eq!(error.source_id, SourceId::from(VIDEO_SOURCE));
            assert_eq!(error.code, source_error_code::ASSET_MISSING);
        }
        other @ AudioSourceEvent::Recovered(_) => panic!("{other:?}"),
    }
    // The file arrives, the decoder plays and says so with its first packet.
    harness.fake.set_open_error(&key, None);
    harness.run(6.0);
    let events = harness.events();
    assert!(
        matches!(events.as_slice(), [AudioSourceEvent::Recovered(recovered)] if recovered.source_id == SourceId::from(VIDEO_SOURCE)),
        "{events:?}"
    );
}

#[test]
fn a_web_page_is_heard_while_the_program_scene_shows_it_and_pages_have_sound() {
    let open = |harness: &Harness| -> Vec<AudioKey> {
        let keys = harness.manager.sessions().into_iter().map(|(key, _)| key);
        keys.filter(|key| matches!(key, AudioKey::Page(_))).collect()
    };
    let mut doc = fixture();
    with_page(&mut doc, 0);
    let mut harness = Harness::with_doc(doc);
    harness.run(1.0);
    assert_eq!(open(&harness), [], "no engine that hands sound over");

    // The engine arrives while Bridge runs, and the document does not change.
    harness.pages.turn_on(9473);
    harness.run(1.0);
    let loaded = harness.view.project.as_ref().expect("a project");
    let scene = harness.view.scene().expect("a scene");
    let picture = scene_page_key(&loaded.project, scene, &SourceId::from(PAGE_SOURCE), 9473)
        .expect("shown")
        .expect("a key");
    assert_eq!(open(&harness), [AudioKey::Page(picture)], "the page the renderer draws");
    assert_eq!(harness.events(), vec![]);

    harness.edit(|doc| set_visible(doc, PAGE_ELEMENT, false));
    // The session lingers 10 s, then closes.
    harness.run(13.0);
    assert_eq!(open(&harness), []);
    assert_eq!(harness.events(), vec![], "nothing to report");
}

#[test]
fn forty_video_layers_leave_the_microphone_its_slot() {
    let mut doc = fixture();
    with_many_videos(&mut doc, 40);
    let mut harness = Harness::with_doc(doc);
    harness.run(1.0);
    let opened: Vec<AudioKey> = harness.manager.sessions().into_iter().map(|(key, _)| key).collect();
    assert!(opened.contains(&mic("mic-1")), "the host microphone has a session");
    assert!(opened.contains(&mic("mic-2")), "the guest microphone has a session");
    // Every slot is taken: the microphones and the videos that fit.
    assert_eq!(opened.len(), MAX_INPUTS, "{opened:?}");
    assert_eq!(video_keys(&harness).len(), MAX_INPUTS - 2);
    assert!(harness.control.slots_full_logged());
    assert!(
        harness
            .stats
            .sources()
            .iter()
            .any(|source| source.source_id == SourceId::from(HOST_SOURCE)),
        "its level is measured"
    );
}

#[test]
fn a_film_channel_reports_the_position_of_the_sound_at_the_ear_and_only_while_the_run_is_set() {
    let mut doc = fixture();
    with_video(&mut doc, 0);
    let mut harness = Harness::with_doc(doc);
    // The media clock counts from its first reading: it must be older than the latency.
    let _ = bridge_platform::MediaClock::now_ns();
    std::thread::sleep(std::time::Duration::from_millis(150));
    harness.run(2.0);
    let film_clock = harness
        .manager
        .sessions()
        .into_iter()
        .find_map(|(key, live)| matches!(key, AudioKey::Video(_)).then(|| live.film_clock().clone()))
        .expect("the film's session");
    let _ = harness.stats.take_levels();
    harness.run(0.1);
    let levels = harness.stats.take_levels().expect("levels");
    let host = |levels: &AudioLevels| {
        levels
            .channels
            .iter()
            .find(|channel| channel.channel_id == HOST_CHANNEL)
            .expect("channel")
            .position_ms
    };
    assert_eq!(host(&levels), None, "no run: no position");
    // The run started at time 0 of the media clock, without end. The test's blocks run on virtual
    // time, and the position reads the real media clock, so only the shape counts here: the
    // position is the clock now minus a latency of 50 ms or more.
    film_clock.set(bridge_platform::FilmRun {
        start_ns: 0,
        seek_ns: 0,
        period_ns: None,
        from_ns: 0,
        to_ns: u64::MAX,
    });
    harness.run(0.1);
    let before = bridge_platform::MediaClock::now_ns();
    let levels = harness.stats.take_levels().expect("levels");
    let after = bridge_platform::MediaClock::now_ns();
    let position = host(&levels).expect("a film position");
    // Without a monitor the latency is 50 ms, the mix adds 30.7 ms, and the host has effects only
    // in the effects fixture.
    #[expect(clippy::cast_precision_loss, reason = "a few seconds in nanoseconds")]
    let low = (before as f64 / 1e6) - 50.0 - 31.0;
    #[expect(clippy::cast_precision_loss, reason = "a few seconds in nanoseconds")]
    let high = (after as f64 / 1e6) - 50.0 - 30.0;
    assert!(
        position >= low - 0.5 && position <= high + 0.5,
        "{position} not in {low}..{high}"
    );
    film_clock.clear();
    harness.run(0.1);
    assert_eq!(host(&harness.stats.take_levels().expect("levels")), None);
}

// --- The sound of single channels ---

/// Level of 16 bit samples in dB.
fn heard_db(samples: &[i16]) -> f64 {
    let sum: f64 = samples.iter().map(|&s| (f64::from(s) / 32_768.0).powi(2)).sum();
    #[expect(clippy::cast_precision_loss, reason = "a few seconds of samples")]
    let count = samples.len() as f64;
    10.0 * (sum / count).log10()
}

/// What the channel `id` sounded like from index `from` at 48 kHz.
fn heard(harness: &mut Harness, id: &str, from: u64) -> crate::sound::SoundChunk {
    harness.control.take_sound();
    harness.stats.sound().read(&id.into(), Some(from), SoundRate::Hz48000)
}

fn end_of(harness: &Harness) -> u64 {
    harness.stats.blocks() * 480
}

/// The newest `samples` of the host channel.
fn heard_back(harness: &mut Harness, samples: u64) -> crate::sound::SoundChunk {
    let from = end_of(harness) - samples;
    heard(harness, HOST_CHANNEL, from)
}

#[test]
fn a_heard_channel_is_3_db_above_its_centred_meter_and_the_pan_does_not_move_it() {
    let mut harness = Harness::with_doc(fixture());
    harness.stats.sound().hear(&[HOST_CHANNEL.into()]);
    harness.run(2.0);
    let _ = harness.stats.take_levels();
    harness.run(0.1);
    let levels = harness.stats.take_levels().expect("levels");
    let (_, meter) = channel(&levels, HOST_CHANNEL);
    let chunk = heard_back(&mut harness, 48_000);
    assert_eq!(chunk.next, end_of(&harness));
    let centre = heard_db(&chunk.samples);
    assert!((centre - meter - 3.01).abs() < 0.05, "heard {centre}, meter {meter}");

    harness.edit(|doc| mixer(doc)["channels"][0]["pan"] = json!(1));
    harness.run(1.0);
    let right = heard_back(&mut harness, 24_000);
    assert!((heard_db(&right.samples) - centre).abs() < 0.05);
}

#[test]
fn a_muted_channel_is_heard_as_silence_and_not_at_all_when_not_asked_for() {
    let mut harness = Harness::with_doc(fixture());
    harness.run(1.0);
    assert!(heard(&mut harness, HOST_CHANNEL, 0).samples.is_empty(), "nobody asked");
    harness.stats.sound().hear(&[HOST_CHANNEL.into(), GUEST_CHANNEL.into()]);
    harness.run(1.0);
    let guest = heard(&mut harness, GUEST_CHANNEL, 0);
    assert!(
        !guest.samples.is_empty() && guest.samples.iter().all(|&s| s == 0),
        "muted in the fixture"
    );
    let host = heard(&mut harness, HOST_CHANNEL, 0);
    assert!(host.first >= 48_000, "heard from the asking on: {}", host.first);
    assert_eq!(host.next, guest.next, "one clock");
    assert!(host.samples.iter().any(|&s| s != 0));

    harness.stats.sound().hear(&[]);
    harness.run(0.2);
    assert!(
        heard(&mut harness, HOST_CHANNEL, 0).samples.is_empty(),
        "the history goes with the asking"
    );
}

#[test]
fn a_change_of_the_document_and_of_the_heard_channels_leaves_no_gap() {
    let mut harness = Harness::with_doc(fixture());
    harness.stats.sound().hear(&[HOST_CHANNEL.into()]);
    harness.run(1.0);
    let first = heard(&mut harness, HOST_CHANNEL, 0);
    for step in 0..20 {
        harness.edit(|doc| mixer(doc)["master"]["volume"] = json!(0.8 - f64::from(step) * 0.01));
        if step == 10 {
            harness.stats.sound().hear(&[GUEST_CHANNEL.into(), HOST_CHANNEL.into()]);
        }
        harness.run(0.05);
    }
    let rest = heard(&mut harness, HOST_CHANNEL, first.next);
    assert_eq!((rest.first, rest.next), (first.next, end_of(&harness)));
}

#[test]
fn blocks_the_mixer_skips_show_as_a_gap_in_the_indices() {
    let mut harness = Harness::with_doc(fixture());
    harness.stats.sound().hear(&[HOST_CHANNEL.into()]);
    harness.run(1.0);
    let before = heard(&mut harness, HOST_CHANNEL, 0);
    harness.next_wake = harness.now + 500 * MS;
    harness.run(0.5);
    harness.run(0.1);
    let after = heard(&mut harness, HOST_CHANNEL, before.next);
    assert!(
        after.first >= before.next + 40 * 480,
        "{} after {}",
        after.first,
        before.next
    );
}

#[test]
fn a_compressor_makes_a_channel_stereo_and_its_centred_meter_reads_what_is_heard() {
    let mut harness = Harness::with_doc(fixture_with_effects());
    harness.stats.sound().hear(&[HOST_CHANNEL.into()]);
    harness.run(5.0);
    let _ = harness.stats.take_levels();
    harness.run(0.1);
    let levels = harness.stats.take_levels().expect("levels");
    let (_, meter) = channel(&levels, HOST_CHANNEL);
    let sound = heard_db(&heard_back(&mut harness, 4_800).samples);
    assert!((sound - meter).abs() < 0.2, "heard {sound}, meter {meter}");
}
