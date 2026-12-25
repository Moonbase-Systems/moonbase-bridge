//! The headphone monitor Bridge plays (stage 9, step H).
//!
//! The mixer pushes the monitor sum of each 10 ms block into a ring on the media clock. An output
//! device asks for audio on its own clock. A [`DriftCompensator`] in the output's feed reads the
//! ring and keeps a reserve of 20 ms between the two clocks, the same way an input does.
//!
//! Three threads are involved. `audio-mix` only writes the ring. `audio-monitor` (this module)
//! decides which output to open, opens it (which may take a while, so it has a thread of its own),
//! and hands rings to the mixer through a queue pair. The device thread of the output (`audio-output`
//! in `bridge-platform`) runs [`MonitorFeed`], which never allocates, locks or logs.
//!
//! Nothing here can change the program: the mixer never waits for the ring or the output.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

use bridge_contract::{Device, DeviceKind, MonitorState, MonitorStatePayload, source_error_code};
use bridge_platform::{
    AudioFormat, AudioOutput, AudioOutputFactory, AudioReader, AudioSink, AudioWriter, FeedBuilder, LiveError,
    LiveStatus, LoopbackState, OutputFeed, OutputTarget,
};
use bridge_session::ProgramView;
use tokio::sync::{mpsc, watch};
use tracing::{info, warn};

use crate::block::{CHANNELS, SAMPLE_RATE};
use crate::drift::{CompensatorSpec, DriftCompensator, InputStats};
use crate::engine::MonitorPort;

/// Capacity of the queue pair between the monitor thread and the mixer.
pub(crate) const PORT_CAPACITY: usize = 4;
/// Without a connected Studio for this long, the monitor closes.
const HOLD_NS: u64 = 10_000_000_000;
/// A failed output is tried again after this long.
const RETRY_NS: u64 = 2_000_000_000;

/// The resampler's 32 frames at 48 kHz, in milliseconds.
const RESAMPLER_MS: f64 = 0.7;
/// What the audio engine of the system adds between the buffer and the ear. Not measured here.
const ENGINE_NS: u64 = 10_000_000;
/// The latency to the ear assumed while the monitor does not play: about what it is when it does.
pub(crate) const UNKNOWN_LATENCY_NS: u64 = 50_000_000;

/// What the monitor needs from the rest of Bridge.
pub struct MonitorConfig {
    /// Opens the output.
    pub outputs: Box<dyn AudioOutputFactory>,
    /// The device list, for the id of the default output. `None`: a moved default is not followed.
    pub devices: Option<watch::Receiver<Vec<Device>>>,
    /// How many Studio tabs are connected.
    pub clients: Arc<dyn Fn() -> usize + Send + Sync>,
    /// Where `monitor.state` changes go.
    pub events: Option<mpsc::UnboundedSender<MonitorStatePayload>>,
}

impl std::fmt::Debug for MonitorConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("MonitorConfig").finish_non_exhaustive()
    }
}

/// What the feed and the control thread publish, and anybody may read.
#[derive(Debug)]
struct Shared {
    input: Arc<InputStats>,
    dropped_frames: AtomicU64,
    padding_ms: AtomicU64,
    state: AtomicU8,
}

/// Counters of the monitor. Clones share them. They count from the start of the mixer, over every
/// output the monitor opened.
#[derive(Debug, Clone)]
pub struct MonitorStats {
    shared: Arc<Shared>,
}

impl MonitorStats {
    fn new() -> Self {
        Self {
            shared: Arc::new(Shared {
                input: Arc::new(InputStats::default()),
                dropped_frames: AtomicU64::new(0),
                padding_ms: AtomicU64::new(0.0_f64.to_bits()),
                state: AtomicU8::new(encode(MonitorState::Idle)),
            }),
        }
    }

    /// Times the output asked for audio that the mixer had not written yet.
    pub fn underruns(&self) -> u64 {
        self.shared.input.underruns()
    }

    /// Times the ring held too much and was skipped down.
    pub fn overflows(&self) -> u64 {
        self.shared.input.overflows()
    }

    /// How far the output's clock runs from the media clock, in ppm. Positive: the output is faster.
    pub fn drift_ppm(&self) -> f64 {
        self.shared.input.drift_ppm()
    }

    /// Smoothed level of the reserve in milliseconds.
    pub fn buffer_ms(&self) -> f64 {
        self.shared.input.buffer_ms()
    }

    /// Milliseconds of audio queued in the output device after its last fill.
    pub fn padding_ms(&self) -> f64 {
        f64::from_bits(self.shared.padding_ms.load(Ordering::Relaxed))
    }

    /// How long the sound of a block takes from the mixer to the ear, in nanoseconds: the reserve of
    /// the ring and the resampler, the device buffer as it was after the last fill, and the
    /// engine of the system (assumed constant). While the monitor does not play, nothing is known
    /// and [`UNKNOWN_LATENCY_NS`] stands in. A Bluetooth output adds delay that nobody here sees.
    pub fn latency_ns(&self) -> u64 {
        if self.state() != MonitorState::Playing {
            return UNKNOWN_LATENCY_NS;
        }
        let known = (self.shared.input.reserve_ms() + RESAMPLER_MS + self.padding_ms()).clamp(0.0, 1000.0);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped, at most 1 s"
        )]
        let known_ns = (known * 1e6) as u64;
        known_ns + ENGINE_NS
    }

    /// Frames the mixer wrote that did not fit into the ring.
    pub fn dropped_frames(&self) -> u64 {
        self.shared.dropped_frames.load(Ordering::Relaxed)
    }

    /// What the monitor is doing now.
    pub fn state(&self) -> MonitorState {
        decode(self.shared.state.load(Ordering::Relaxed))
    }
}

const fn encode(state: MonitorState) -> u8 {
    match state {
        MonitorState::Idle => 0,
        MonitorState::Starting => 1,
        MonitorState::Playing => 2,
        MonitorState::Failed => 3,
    }
}

const fn decode(value: u8) -> MonitorState {
    match value {
        1 => MonitorState::Starting,
        2 => MonitorState::Playing,
        3 => MonitorState::Failed,
        _ => MonitorState::Idle,
    }
}

/// What the output device plays: the compensator's blocks, served in whatever size the device asks.
struct MonitorFeed {
    comp: DriftCompensator,
    /// One block of stereo at the device rate.
    chunk: Vec<f32>,
    /// Where the next frame to serve starts in `chunk`.
    at: usize,
    shared: Arc<Shared>,
    /// Runs before each block is rendered, so a test writes the ring at the same moments however
    /// the device sizes its requests.
    #[cfg(test)]
    before_render: Option<Box<dyn FnMut() + Send>>,
}

impl MonitorFeed {
    /// Off the device thread: this allocates.
    fn new(comp: DriftCompensator, rate: u32, shared: Arc<Shared>) -> Self {
        let chunk = vec![0.0; (rate / 100) as usize * CHANNELS];
        Self {
            comp,
            at: chunk.len(),
            chunk,
            shared,
            #[cfg(test)]
            before_render: None,
        }
    }
}

impl OutputFeed for MonitorFeed {
    fn fill(&mut self, out: &mut [f32], now_ns: u64) {
        let mut done = 0;
        while done < out.len() {
            if self.at == self.chunk.len() {
                #[cfg(test)]
                if let Some(hook) = self.before_render.as_mut() {
                    hook();
                }
                self.comp.render(now_ns, &mut self.chunk);
                self.at = 0;
            }
            let count = (self.chunk.len() - self.at).min(out.len() - done);
            out[done..done + count].copy_from_slice(&self.chunk[self.at..self.at + count]);
            self.at += count;
            done += count;
        }
        self.shared
            .dropped_frames
            .store(self.comp.dropped_frames(), Ordering::Relaxed);
    }
}

/// What the output calls once it knows its rate: the compensator on `reader` and the feed on it.
fn feed_builder(reader: AudioReader, shared: Arc<Shared>) -> FeedBuilder {
    Box::new(move |rate| Ok(Box::new(monitor_feed(reader, rate, shared)?) as Box<dyn OutputFeed>))
}

fn monitor_feed(reader: AudioReader, rate: u32, shared: Arc<Shared>) -> Result<MonitorFeed, LiveError> {
    let comp = DriftCompensator::with_spec(reader, Arc::clone(&shared.input), CompensatorSpec::monitor(rate)).map_err(
        |error| LiveError {
            code: source_error_code::UNSUPPORTED,
            message: format!("the monitor cannot play at {rate} Hz: {error}"),
        },
    )?;
    Ok(MonitorFeed::new(comp, rate, shared))
}

/// The output that plays, and the ring that feeds it.
struct Open {
    target: OutputTarget,
    output: Box<dyn AudioOutput>,
}

/// The state of the monitor thread: which output plays, and what it reported last.
pub(crate) struct MonitorControl {
    outputs: Box<dyn AudioOutputFactory>,
    devices: Option<watch::Receiver<Vec<Device>>>,
    clients: Arc<dyn Fn() -> usize + Send + Sync>,
    events: Option<mpsc::UnboundedSender<MonitorStatePayload>>,
    rings: rtrb::Producer<Option<Box<AudioWriter>>>,
    garbage: rtrb::Consumer<Box<AudioWriter>>,
    /// Rings that wait for room in the queue to the mixer, oldest first.
    pending: VecDeque<Option<Box<AudioWriter>>>,
    open: Option<Open>,
    shared: Arc<Shared>,
    /// Since when no Studio is connected.
    no_clients_since: Option<u64>,
    /// The target that failed, and when to try it again.
    retry: Option<(OutputTarget, u64)>,
    /// Whether the chosen endpoint was in the device list at the last tick.
    was_present: Option<bool>,
    /// The failure that was logged last, so a retry does not log it again.
    logged: Option<(&'static str, String)>,
    last: MonitorStatePayload,
    /// Where system audio reports a fallback on plain loopback.
    loopback: LoopbackState,
    /// Whether the echo risk was logged for the current output.
    echo_logged: bool,
}

impl MonitorControl {
    /// The control thread's half and the mixer's half of the queue pair.
    pub(crate) fn new(config: MonitorConfig, loopback: LoopbackState) -> (Self, MonitorPort, MonitorStats) {
        let MonitorConfig {
            outputs,
            devices,
            clients,
            events,
        } = config;
        let (rings_tx, rings_rx) = rtrb::RingBuffer::new(PORT_CAPACITY);
        let (garbage_tx, garbage_rx) = rtrb::RingBuffer::new(PORT_CAPACITY);
        let stats = MonitorStats::new();
        let control = Self {
            outputs,
            devices,
            clients,
            events,
            rings: rings_tx,
            garbage: garbage_rx,
            pending: VecDeque::new(),
            open: None,
            shared: Arc::clone(&stats.shared),
            no_clients_since: None,
            retry: None,
            was_present: None,
            logged: None,
            last: payload(MonitorState::Idle, None, None),
            loopback,
            echo_logged: false,
        };
        (
            control,
            MonitorPort {
                rings: rings_rx,
                garbage: garbage_tx,
            },
            stats,
        )
    }

    /// One pass at `now_ns` on the media clock.
    pub(crate) fn tick(&mut self, view: &ProgramView, now_ns: u64) {
        while self.garbage.pop().is_ok() {}
        self.flush();
        if (self.clients)() > 0 {
            self.no_clients_since = None;
        } else {
            self.no_clients_since.get_or_insert(now_ns);
        }
        let abandoned = self
            .no_clients_since
            .is_some_and(|since| now_ns.saturating_sub(since) >= HOLD_NS);
        let Some(wanted) = wanted_target(view, abandoned) else {
            self.close();
            self.retry = None;
            self.logged = None;
            self.was_present = None;
            self.report(payload(MonitorState::Idle, None, None));
            return;
        };
        let (default_id, present) = self.look_up(&wanted);
        let appeared = self.was_present == Some(false) && present == Some(true);
        self.was_present = present;
        if let Some(open) = &self.open {
            let moved =
                wanted == OutputTarget::Default && default_id.as_deref().is_some_and(|id| id != open.output.endpoint());
            if open.target != wanted || moved {
                self.close();
            } else if let LiveStatus::Failed(error) = open.output.status() {
                self.close();
                self.fail(&wanted, &error, default_id.as_deref(), now_ns);
                return;
            } else {
                self.shared
                    .padding_ms
                    .store(open.output.padding_ms().to_bits(), Ordering::Relaxed);
                let endpoint = open.output.endpoint().to_owned();
                self.report(payload(MonitorState::Playing, Some(endpoint), None));
                return;
            }
        }
        if let Some((target, at)) = &self.retry
            && *target == wanted
            && now_ns < *at
            && !appeared
        {
            return;
        }
        self.start(&wanted, default_id.as_deref(), now_ns);
    }

    /// The default output's id, and whether the chosen endpoint is in the list. `None` when the
    /// list is not known.
    fn look_up(&self, wanted: &OutputTarget) -> (Option<String>, Option<bool>) {
        let Some(devices) = &self.devices else {
            return (None, None);
        };
        let list = devices.borrow();
        let outputs = || list.iter().filter(|device| device.kind == DeviceKind::AudioOutput);
        let default = outputs()
            .find(|device| device.is_default)
            .map(|device| device.id.0.clone());
        let present = match wanted {
            OutputTarget::Default => None,
            OutputTarget::Endpoint(id) => Some(outputs().any(|device| device.id.0 == *id)),
        };
        (default, present)
    }

    /// Opens `wanted` and hands its ring to the mixer.
    fn start(&mut self, wanted: &OutputTarget, default_id: Option<&str>, now_ns: u64) {
        let shown = shown_id(wanted, default_id);
        if self.retry.is_none() {
            self.report(payload(MonitorState::Starting, shown.clone(), None));
        }
        let (sink, live) = AudioSink::new();
        let writer = sink.start(AudioFormat {
            sample_rate: SAMPLE_RATE,
            channels: 2,
        });
        let Some(reader) = live.take_reader() else {
            return;
        };
        let feed = feed_builder(reader, Arc::clone(&self.shared));
        match self.outputs.open(wanted, feed) {
            Ok(output) => {
                self.pending.push_back(Some(Box::new(writer)));
                self.flush();
                info!(endpoint = output.endpoint(), "monitor plays");
                let endpoint = output.endpoint().to_owned();
                self.open = Some(Open {
                    target: wanted.clone(),
                    output,
                });
                self.retry = None;
                self.logged = None;
                self.report(payload(MonitorState::Playing, Some(endpoint), None));
            }
            Err(error) => self.fail(wanted, &error, default_id, now_ns),
        }
    }

    /// The monitor cannot play: say so once per cause, and try again in 2 s.
    fn fail(&mut self, wanted: &OutputTarget, error: &LiveError, default_id: Option<&str>, now_ns: u64) {
        let cause = (error.code, error.message.clone());
        if self.logged.as_ref() != Some(&cause) {
            warn!(code = error.code, "monitor output: {}", error.message);
            self.logged = Some(cause);
        }
        self.retry = Some((wanted.clone(), now_ns + RETRY_NS));
        self.report(payload(MonitorState::Failed, shown_id(wanted, default_id), Some(error)));
    }

    /// Stops writing to the ring and closes the output.
    fn close(&mut self) {
        if self.open.is_some() {
            self.pending.push_back(None);
            self.flush();
        }
        self.open = None;
        self.shared.padding_ms.store(0.0_f64.to_bits(), Ordering::Relaxed);
    }

    /// Sends the rings that wait, as far as the queue has room.
    fn flush(&mut self) {
        while let Some(ring) = self.pending.pop_front() {
            if let Err(rtrb::PushError::Full(ring)) = self.rings.push(ring) {
                self.pending.push_front(ring);
                return;
            }
        }
    }

    /// Sends `payload` when it differs from the last one.
    fn report(&mut self, mut payload: MonitorStatePayload) {
        // System audio on plain loopback captures the output the monitor plays on, so what the
        // monitor plays returns to Program. Allowed (question 8), but said.
        payload.echo_risk = payload.state == MonitorState::Playing
            && payload
                .device_id
                .as_ref()
                .is_some_and(|id| self.loopback.endpoint().as_ref() == Some(id));
        if payload.echo_risk {
            if !self.echo_logged {
                self.echo_logged = true;
                warn!(
                    "system audio is captured from the output the monitor plays on, so monitored sound returns to Program"
                );
            }
        } else {
            self.echo_logged = false;
        }
        if payload == self.last {
            return;
        }
        self.shared.state.store(encode(payload.state), Ordering::Relaxed);
        if let Some(events) = &self.events {
            let _ = events.send(payload.clone());
        }
        self.last = payload;
    }
}

/// The output the loaded document asks for, or none when nothing should play.
fn wanted_target(view: &ProgramView, abandoned: bool) -> Option<OutputTarget> {
    let project = view.project.as_ref()?;
    if abandoned {
        return None;
    }
    Some(match &project.project.settings.audio.monitor_device_id {
        Some(id) => OutputTarget::Endpoint(id.0.clone()),
        None => OutputTarget::Default,
    })
}

fn shown_id(target: &OutputTarget, default_id: Option<&str>) -> Option<String> {
    match target {
        OutputTarget::Endpoint(id) => Some(id.clone()),
        OutputTarget::Default => default_id.map(str::to_owned),
    }
}

fn payload(state: MonitorState, device_id: Option<String>, error: Option<&LiveError>) -> MonitorStatePayload {
    MonitorStatePayload {
        state,
        device_id,
        code: error.map(|error| error.code.to_owned()),
        message: error.map(|error| error.message.clone()),
        echo_risk: false,
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts::TAU;
    use std::sync::atomic::AtomicUsize;

    use bridge_platform::{FAKE_DEFAULT_ENDPOINT, FakeOutputScript, FakeOutputs};
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;
    use crate::block::{BLOCK_FRAMES, BLOCK_NS};
    use crate::testing::{fixture, view};

    const T0: u64 = 5_000_000_000;
    const MS: u64 = 1_000_000;

    /// A ring like the mixer's: 48 kHz stereo, written in blocks of 10 ms.
    struct Source {
        writer: AudioWriter,
        reader: Option<AudioReader>,
        blocks: u64,
        hz: f64,
        amplitude: f32,
    }

    impl Source {
        fn new(amplitude: f32) -> Self {
            let (sink, live) = AudioSink::new();
            let writer = sink.start(AudioFormat {
                sample_rate: SAMPLE_RATE,
                channels: 2,
            });
            Self {
                writer,
                reader: live.take_reader(),
                blocks: 0,
                hz: 1000.0,
                amplitude,
            }
        }

        /// The next block of the sine, stamped as ending at `end_ns`.
        fn write_block(&mut self, end_ns: u64) {
            let first = self.blocks * BLOCK_FRAMES as u64;
            let mut block = [0.0_f32; BLOCK_FRAMES * 2];
            for (index, frame) in block.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                #[expect(clippy::cast_precision_loss, reason = "frame indexes stay far below 2^52")]
                let phase = TAU * self.hz * (first + index as u64) as f64 / f64::from(SAMPLE_RATE);
                #[expect(clippy::cast_possible_truncation, reason = "a sample is f32")]
                let sample = f64::from(self.amplitude).mul_add(phase.sin(), 0.0) as f32;
                *frame = [sample, sample];
            }
            self.writer.write(&block, Some(end_ns - BLOCK_NS));
            self.blocks += 1;
        }
    }

    /// Passes the stream through and measures it: frames, rising zero crossings of the left
    /// channel, the largest step between samples, and silence.
    #[derive(Default)]
    struct Measure {
        frames: u64,
        crossings: u64,
        previous: f32,
        biggest_step: f32,
        /// Frame index where the first run of 48 silent frames began.
        first_silent: Option<u64>,
        /// Frames in runs of at least 48 silent ones.
        silent_frames: u64,
        run: u64,
        /// Only frames from this index on are measured.
        from: u64,
    }

    struct Tap {
        inner: Box<dyn OutputFeed>,
        measure: Arc<std::sync::Mutex<Measure>>,
    }

    impl OutputFeed for Tap {
        fn fill(&mut self, out: &mut [f32], now_ns: u64) {
            self.inner.fill(out, now_ns);
            let mut measure = self.measure.lock().expect("measure");
            for frame in out.as_chunks::<2>().0 {
                let sample = frame[0];
                if measure.frames >= measure.from {
                    if measure.previous < 0.0 && sample >= 0.0 {
                        measure.crossings += 1;
                    }
                    measure.biggest_step = measure.biggest_step.max((sample - measure.previous).abs());
                    if sample == 0.0 && frame[1] == 0.0 {
                        measure.run += 1;
                        if measure.run == 48 {
                            let at = measure.frames - 47;
                            measure.first_silent.get_or_insert(at);
                            measure.silent_frames += 48;
                        } else if measure.run > 48 {
                            measure.silent_frames += 1;
                        }
                    } else {
                        measure.run = 0;
                    }
                }
                measure.previous = sample;
                measure.frames += 1;
            }
        }
    }

    /// A source, a fake output that plays it at `rate` Hz and `ppm`, and the monitor's stats.
    struct Rig {
        source: Source,
        fake: FakeOutputs,
        stats: MonitorStats,
        measure: Arc<std::sync::Mutex<Measure>>,
        _output: Box<dyn AudioOutput>,
        step: u64,
    }

    impl Rig {
        fn new(rate: u32, ppm: f64, amplitude: f32) -> Self {
            let mut source = Source::new(amplitude);
            let stats = MonitorStats::new();
            let fake = FakeOutputs::manual();
            fake.script(
                OutputTarget::Default,
                FakeOutputScript {
                    rate,
                    drift_ppm: ppm,
                    record: false,
                    ..FakeOutputScript::default()
                },
            );
            let measure = Arc::new(std::sync::Mutex::new(Measure::default()));
            let reader = source.reader.take().expect("reader");
            let feed = feed_builder(reader, Arc::clone(&stats.shared));
            let tap = Arc::clone(&measure);
            let output = fake
                .open(
                    &OutputTarget::Default,
                    Box::new(move |rate| {
                        Ok(Box::new(Tap {
                            inner: feed(rate)?,
                            measure: tap,
                        }))
                    }),
                )
                .expect("opens");
            Self {
                source,
                fake,
                stats,
                measure,
                _output: output,
                step: 0,
            }
        }

        /// One 10 ms step of the media clock: the device pulls what was due before the block end,
        /// then the mixer writes its block at the end of the step.
        fn step(&mut self, write: bool) {
            let now = T0 + self.step * 10 * MS;
            self.fake.pump(now);
            if write {
                self.source.write_block(now);
            }
            self.step += 1;
        }

        fn measure(&self) -> std::sync::MutexGuard<'_, Measure> {
            self.measure.lock().expect("measure")
        }
    }

    fn an_hour_keeps_the_reserve(rate: u32, ppm: f64) {
        let mut rig = Rig::new(rate, ppm, 0.1);
        let (mut lowest, mut highest) = (f64::MAX, f64::MIN);
        let tail_from = 3590 * u64::from(rate);
        rig.measure().from = tail_from;
        for step in 0..360_000_u32 {
            rig.step(true);
            if step >= 6000 {
                let level = rig.stats.buffer_ms();
                lowest = lowest.min(level);
                highest = highest.max(level);
            }
        }
        assert!(
            (15.0..=25.0).contains(&lowest) && (15.0..=25.0).contains(&highest),
            "{rate} Hz at {ppm} ppm: the reserve ran from {lowest} to {highest} ms after 60 s"
        );
        assert_eq!(rig.stats.underruns(), 0, "{rate} Hz at {ppm} ppm");
        assert_eq!(rig.stats.overflows(), 0, "{rate} Hz at {ppm} ppm");
        assert_eq!(rig.stats.dropped_frames(), 0);
        let measure = rig.measure();
        #[expect(clippy::cast_precision_loss, reason = "counts of a test")]
        let hz = measure.crossings as f64 / ((measure.frames - tail_from) as f64 / f64::from(rate));
        // The device clock is `ppm` off the media clock, so the tone is `ppm` off in device time.
        let expected = 1000.0 / (1.0 + ppm * 1e-6);
        assert!(
            (hz - expected).abs() <= 0.5,
            "{rate} Hz at {ppm} ppm: the tone is {hz} Hz, expected {expected}"
        );
    }

    #[test]
    fn an_hour_at_plus_200_ppm_on_48000_hz() {
        an_hour_keeps_the_reserve(48_000, 200.0);
    }

    #[test]
    fn an_hour_at_minus_200_ppm_on_48000_hz() {
        an_hour_keeps_the_reserve(48_000, -200.0);
    }

    #[test]
    fn an_hour_at_plus_200_ppm_on_44100_hz() {
        an_hour_keeps_the_reserve(44_100, 200.0);
    }

    #[test]
    fn an_hour_at_minus_200_ppm_on_44100_hz() {
        an_hour_keeps_the_reserve(44_100, -200.0);
    }

    #[test]
    fn a_stall_of_the_writer_is_one_underrun_with_silence_and_a_fade_in() {
        let mut rig = Rig::new(48_000, 0.0, 0.05);
        for _ in 0..1000 {
            rig.step(true);
        }
        assert_eq!(rig.stats.underruns(), 0);
        let frames_before = {
            let mut measure = rig.measure();
            // What came while the ring filled does not count.
            *measure = Measure {
                frames: measure.frames,
                from: measure.frames,
                previous: measure.previous,
                ..Measure::default()
            };
            measure.frames
        };
        // The mixer writes nothing for 100 ms.
        for _ in 0..10 {
            rig.step(false);
        }
        for _ in 0..200 {
            rig.step(true);
        }
        let measure = rig.measure();
        assert_eq!(rig.stats.underruns(), 1);
        assert_eq!(rig.stats.overflows(), 0);
        let silent_from = measure.first_silent.expect("a silent stretch");
        assert!(
            silent_from >= frames_before,
            "silence at {silent_from}, the stall began at {frames_before}"
        );
        assert!(
            measure.silent_frames >= 3_000,
            "{} silent frames after a 100 ms stall",
            measure.silent_frames
        );
        // The biggest step is the cut to silence, at most the amplitude of the tone, and the
        // fade in adds none: the tone has amplitude 0.05, so no step may reach 0.1.
        assert!(measure.biggest_step < 0.1, "a step of {}", measure.biggest_step);
    }

    #[test]
    fn any_request_size_gives_the_same_stream() {
        /// The stream of `sizes`, repeated, until 60 000 frames came out.
        fn stream(sizes: &[usize]) -> Vec<f32> {
            let mut source = Source::new(0.5);
            let shared = MonitorStats::new().shared;
            let reader = source.reader.take().expect("reader");
            let mut feed = monitor_feed(reader, 48_000, shared).expect("feed");
            let source = Arc::new(std::sync::Mutex::new(source));
            // Four blocks are there at the start; each render writes the next.
            for _ in 0..4 {
                source.lock().expect("source").write_block(T0);
            }
            let writer = Arc::clone(&source);
            feed.before_render = Some(Box::new(move || writer.lock().expect("source").write_block(T0)));
            let mut out = Vec::new();
            let mut sizes = sizes.iter().cycle();
            while out.len() < 120_000 {
                let frames = *sizes.next().expect("sizes");
                let mut request = vec![0.0; frames * 2];
                feed.fill(&mut request, T0);
                out.extend(request);
            }
            out.truncate(120_000);
            out
        }
        let reference = stream(&[480]);
        assert!(reference.iter().any(|sample| sample.abs() > 0.1), "the reference plays");
        for sizes in [vec![441], vec![1056], vec![137], vec![480, 441, 1056, 137]] {
            let other = stream(&sizes);
            let same = reference
                .iter()
                .zip(&other)
                .all(|(left, right)| left.to_bits() == right.to_bits());
            assert!(same, "sizes {sizes:?} gave another stream");
        }
    }

    // --- MonitorControl ---------------------------------------------------------------------

    /// The monitor thread's state on virtual time, a fake output, and what it sent.
    struct Thread {
        control: MonitorControl,
        port: MonitorPort,
        fake: FakeOutputs,
        devices: watch::Sender<Vec<Device>>,
        clients: Arc<AtomicUsize>,
        events: mpsc::UnboundedReceiver<MonitorStatePayload>,
        stats: MonitorStats,
        doc: serde_json::Value,
        revision: u64,
        view: ProgramView,
        now: u64,
        loopback: LoopbackState,
    }

    fn output(id: &str, is_default: bool) -> Device {
        Device {
            id: id.into(),
            kind: DeviceKind::AudioOutput,
            name: id.to_owned(),
            is_default,
            video: None,
            formats: None,
        }
    }

    impl Thread {
        fn new() -> Self {
            let fake = FakeOutputs::manual();
            let (devices, devices_rx) = watch::channel(vec![output("speakers-1", false), output("headphones-2", true)]);
            let clients = Arc::new(AtomicUsize::new(1));
            let loopback = LoopbackState::default();
            let (events_tx, events) = mpsc::unbounded_channel();
            let (control, port, stats) = MonitorControl::new(
                MonitorConfig {
                    outputs: Box::new(fake.clone()),
                    devices: Some(devices_rx),
                    clients: {
                        let clients = Arc::clone(&clients);
                        Arc::new(move || clients.load(Ordering::SeqCst))
                    },
                    events: Some(events_tx),
                },
                loopback.clone(),
            );
            let doc = fixture();
            Self {
                control,
                port,
                fake,
                devices,
                clients,
                events,
                stats,
                view: view(&doc, 1),
                doc,
                revision: 1,
                now: T0,
                loopback,
            }
        }

        fn edit(&mut self, change: impl FnOnce(&mut serde_json::Value)) {
            change(&mut self.doc);
            self.revision += 1;
            self.view = view(&self.doc, self.revision);
        }

        fn choose(&mut self, id: Option<&str>) {
            self.edit(|doc| doc["project"]["settings"]["audio"]["monitorDeviceId"] = json!(id));
        }

        /// A pass `ms` after the last one.
        fn tick(&mut self, ms: u64) {
            self.now += ms * MS;
            self.control.tick(&self.view, self.now);
        }

        fn events(&mut self) -> Vec<(MonitorState, Option<String>, Option<String>)> {
            let mut all = Vec::new();
            while let Ok(event) = self.events.try_recv() {
                assert!(!event.echo_risk);
                all.push((event.state, event.device_id, event.code));
            }
            all
        }

        /// The echo flag of every event since the last call.
        fn echo_flags(&mut self) -> Vec<(MonitorState, bool)> {
            let mut all = Vec::new();
            while let Ok(event) = self.events.try_recv() {
                all.push((event.state, event.echo_risk));
            }
            all
        }

        /// What the mixer would find in its queue.
        fn rings(&mut self) -> Vec<bool> {
            let mut all = Vec::new();
            while let Ok(ring) = self.port.rings.pop() {
                all.push(ring.is_some());
            }
            all
        }
    }

    fn lost() -> LiveError {
        LiveError {
            code: source_error_code::DEVICE_LOST,
            message: "the monitor output is unplugged or disabled (state 8)".to_owned(),
        }
    }

    fn endpoint(id: &str) -> OutputTarget {
        OutputTarget::Endpoint(id.to_owned())
    }

    #[test]
    fn the_document_chooses_the_output_and_one_event_comes_per_change() {
        let mut rig = Thread::new();
        rig.tick(0);
        assert_eq!(rig.fake.opens(), [endpoint("speakers-1")]);
        assert_eq!(
            rig.events(),
            [
                (MonitorState::Starting, Some("speakers-1".to_owned()), None),
                (MonitorState::Playing, Some("speakers-1".to_owned()), None),
            ]
        );
        assert_eq!(rig.rings(), [true], "the mixer got the ring");
        for _ in 0..100 {
            rig.tick(50);
        }
        assert_eq!(rig.events(), []);
        assert_eq!(rig.fake.opens().len(), 1);
        assert_eq!(rig.stats.state(), MonitorState::Playing);
    }

    #[test]
    fn echo_risk_is_set_only_when_system_audio_is_captured_from_the_playing_output() {
        let mut rig = Thread::new();
        rig.tick(0);
        assert_eq!(
            rig.echo_flags(),
            [(MonitorState::Starting, false), (MonitorState::Playing, false)]
        );
        // Process loopback leaves nothing to report, and another output is no echo.
        rig.tick(50);
        rig.loopback.set_endpoint(Some("headphones-2".to_owned()));
        rig.tick(50);
        assert_eq!(rig.echo_flags(), []);
        // The fallback captures the output the monitor plays on.
        rig.loopback.set_endpoint(Some("speakers-1".to_owned()));
        rig.tick(50);
        assert_eq!(rig.echo_flags(), [(MonitorState::Playing, true)]);
        for _ in 0..20 {
            rig.tick(50);
        }
        assert_eq!(rig.echo_flags(), [], "one event per change");
        // The fallback moves away, or process loopback takes over again.
        rig.loopback.set_endpoint(None);
        rig.tick(50);
        assert_eq!(rig.echo_flags(), [(MonitorState::Playing, false)]);
    }

    #[test]
    fn a_failed_monitor_has_no_echo_risk() {
        let mut rig = Thread::new();
        rig.fake.script(
            endpoint("speakers-1"),
            FakeOutputScript {
                open_error: Some(lost()),
                ..FakeOutputScript::default()
            },
        );
        rig.loopback.set_endpoint(Some("speakers-1".to_owned()));
        rig.tick(0);
        assert!(rig.echo_flags().iter().all(|(_, echo)| !echo));
    }

    #[test]
    fn without_a_chosen_output_the_default_plays() {
        let mut rig = Thread::new();
        rig.choose(None);
        rig.tick(0);
        assert_eq!(rig.fake.opens(), [OutputTarget::Default]);
        assert_eq!(
            rig.events().last().expect("events").1.as_deref(),
            Some(FAKE_DEFAULT_ENDPOINT)
        );
    }

    #[test]
    fn another_chosen_output_closes_one_and_opens_one_in_one_tick() {
        let mut rig = Thread::new();
        rig.tick(0);
        rig.rings();
        rig.events();
        rig.choose(Some("headphones-2"));
        rig.tick(50);
        assert_eq!(rig.fake.closes(), 1);
        assert_eq!(rig.fake.opens(), [endpoint("speakers-1"), endpoint("headphones-2")]);
        assert_eq!(rig.rings(), [false, true], "the old ring stops, the new one starts");
        assert_eq!(rig.events().last().expect("events").1.as_deref(), Some("headphones-2"));
    }

    #[test]
    fn a_default_that_moves_reopens_the_monitor() {
        let mut rig = Thread::new();
        rig.choose(None);
        rig.devices
            .send_replace(vec![output("speakers-1", true), output("headphones-2", false)]);
        rig.fake.set_default_endpoint("speakers-1");
        rig.tick(0);
        rig.tick(50);
        assert_eq!(rig.fake.opens().len(), 1);
        rig.devices
            .send_replace(vec![output("speakers-1", false), output("headphones-2", true)]);
        rig.fake.set_default_endpoint("headphones-2");
        rig.tick(50);
        assert_eq!(rig.fake.closes(), 1);
        assert_eq!(rig.fake.opens().len(), 2);
        rig.tick(50);
        assert_eq!(rig.fake.opens().len(), 2, "no churn once it follows the default");
        assert_eq!(
            rig.events().last().expect("events"),
            &(MonitorState::Playing, Some("headphones-2".to_owned()), None)
        );
    }

    #[test]
    fn a_failure_is_reported_and_tried_again_at_2_s_not_before() {
        let mut rig = Thread::new();
        rig.tick(0);
        rig.events();
        rig.fake.fail(&endpoint("speakers-1"), &lost());
        rig.fake.script(
            endpoint("speakers-1"),
            FakeOutputScript {
                open_error: Some(lost()),
                ..FakeOutputScript::default()
            },
        );
        rig.tick(50);
        assert_eq!(
            rig.events(),
            [(
                MonitorState::Failed,
                Some("speakers-1".to_owned()),
                Some(source_error_code::DEVICE_LOST.to_owned())
            )]
        );
        let failed_at = rig.fake.attempts();
        rig.tick(1_900);
        assert_eq!(rig.fake.attempts(), failed_at, "1.9 s after the failure");
        rig.fake.script(endpoint("speakers-1"), FakeOutputScript::default());
        rig.tick(100);
        assert_eq!(rig.fake.attempts(), failed_at + 1, "2.0 s after the failure");
        assert_eq!(rig.events().last().expect("events").0, MonitorState::Playing);
    }

    #[test]
    fn a_failed_open_stays_failed_without_a_second_starting_and_never_falls_back() {
        let mut rig = Thread::new();
        rig.fake.script(
            endpoint("speakers-1"),
            FakeOutputScript {
                open_error: Some(lost()),
                ..FakeOutputScript::default()
            },
        );
        rig.tick(0);
        for _ in 0..5 {
            rig.tick(2_000);
        }
        let events = rig.events();
        assert_eq!(
            events.iter().map(|event| event.0).collect::<Vec<_>>(),
            [MonitorState::Starting, MonitorState::Failed],
            "{events:?}"
        );
        assert_eq!(rig.fake.attempts(), 6);
        assert_eq!(rig.fake.opens(), [], "the default output was never opened");
    }

    #[test]
    fn an_output_that_comes_back_opens_at_once() {
        let mut rig = Thread::new();
        rig.devices.send_replace(vec![output("headphones-2", true)]);
        rig.fake.script(
            endpoint("speakers-1"),
            FakeOutputScript {
                open_error: Some(lost()),
                ..FakeOutputScript::default()
            },
        );
        rig.tick(0);
        rig.tick(300);
        assert_eq!(rig.fake.attempts(), 1);
        rig.fake.script(endpoint("speakers-1"), FakeOutputScript::default());
        rig.devices
            .send_replace(vec![output("speakers-1", false), output("headphones-2", true)]);
        rig.tick(50);
        assert_eq!(rig.fake.opens(), [endpoint("speakers-1")], "0.35 s after the failure");
    }

    #[test]
    fn unloading_the_document_is_idle() {
        let mut rig = Thread::new();
        rig.tick(0);
        rig.events();
        rig.rings();
        rig.view = ProgramView::default();
        rig.tick(50);
        assert_eq!(rig.events(), [(MonitorState::Idle, None, None)]);
        assert_eq!(rig.fake.closes(), 1);
        assert_eq!(rig.rings(), [false]);
        assert_eq!(rig.stats.state(), MonitorState::Idle);
        rig.tick(50);
        assert_eq!(rig.events(), []);
    }

    #[test]
    fn without_a_studio_for_10_s_the_monitor_closes_and_a_studio_reopens_it() {
        let mut rig = Thread::new();
        rig.clients.store(0, Ordering::SeqCst);
        rig.tick(0);
        rig.tick(9_900);
        assert_eq!(rig.stats.state(), MonitorState::Playing, "9.9 s without a client");
        rig.tick(100);
        assert_eq!(rig.stats.state(), MonitorState::Idle, "10 s without a client");
        assert_eq!(rig.fake.closes(), 1);
        rig.clients.store(1, Ordering::SeqCst);
        rig.tick(50);
        assert_eq!(rig.stats.state(), MonitorState::Playing);
        assert_eq!(rig.fake.opens().len(), 2);
        rig.clients.store(0, Ordering::SeqCst);
        rig.tick(5_000);
        rig.clients.store(1, Ordering::SeqCst);
        rig.tick(50);
        rig.tick(9_000);
        assert_eq!(
            rig.stats.state(),
            MonitorState::Playing,
            "a client in between restarts the 10 s"
        );
    }

    #[test]
    fn the_latency_to_the_ear_is_the_reserve_the_device_buffer_and_the_engine() {
        let stats = MonitorStats::new();
        assert_eq!(stats.latency_ns(), UNKNOWN_LATENCY_NS, "idle: not known");
        stats
            .shared
            .state
            .store(encode(MonitorState::Playing), Ordering::Relaxed);
        let _feed = monitor_feed(
            Source::new(0.1).reader.expect("reader"),
            48_000,
            Arc::clone(&stats.shared),
        );
        stats.shared.padding_ms.store(20.0_f64.to_bits(), Ordering::Relaxed);
        assert_eq!(stats.latency_ns(), 20_700_000 + 20_000_000 + 10_000_000);
        stats.shared.padding_ms.store(35.5_f64.to_bits(), Ordering::Relaxed);
        assert_eq!(stats.latency_ns(), 20_700_000 + 35_500_000 + 10_000_000);
        stats
            .shared
            .state
            .store(encode(MonitorState::Failed), Ordering::Relaxed);
        assert_eq!(stats.latency_ns(), UNKNOWN_LATENCY_NS);
    }
}
