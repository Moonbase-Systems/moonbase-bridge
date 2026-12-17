//! Fake audio sessions: a sine, silence, gaps and clock drift, for tests and diagnostics.
//!
//! A fake plays on a script. Its clock is `now_ns` as the caller passes it, so a test drives hours
//! of audio in milliseconds. [`FakeAudioSessions::real_time`] pumps from a thread on the media
//! clock instead.

use std::collections::HashMap;
use std::f64::consts::TAU;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use crate::audio_live::{AudioFormat, AudioKey, AudioSink, AudioWriter};
use crate::audio_manager::{AudioSession, AudioSessionFactory};
use crate::clock::MediaClock;
use crate::live::{LiveError, LiveStatus};

/// What a fake plays. Both channels carry the same samples.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FakeSignal {
    /// Packets flagged silent.
    Silence,
    /// A constant level.
    Constant(f32),
    /// A sine. The phase follows the frame index, so it is continuous across gaps.
    Sine {
        /// Frequency in Hz.
        hz: f64,
        /// Peak level.
        amplitude: f32,
    },
}

/// How a fake session behaves.
#[derive(Debug, Clone)]
pub struct FakeScript {
    /// Device format.
    pub format: AudioFormat,
    /// What the device plays.
    pub signal: FakeSignal,
    /// How much faster the device clock runs than the media clock, in parts per million.
    pub drift_ppm: f64,
    /// Length of a packet in milliseconds.
    pub packet_ms: u32,
    /// Makes every open fail with this error.
    pub open_error: Option<LiveError>,
}

impl Default for FakeScript {
    /// 48 kHz mono, a 440 Hz sine at 0.5, no drift, 10 ms packets.
    fn default() -> Self {
        Self {
            format: AudioFormat {
                sample_rate: 48_000,
                channels: 1,
            },
            signal: FakeSignal::Sine {
                hz: 440.0,
                amplitude: 0.5,
            },
            drift_ppm: 0.0,
            packet_ms: 10,
            open_error: None,
        }
    }
}

/// One fake device writing into a ring.
#[derive(Debug)]
pub struct FakeAudio {
    writer: AudioWriter,
    script: FakeScript,
    start_ns: Option<u64>,
    packets: u64,
    frames: u64,
    gaps: Vec<(u64, u64)>,
    mutes: Vec<(u64, u64)>,
    sink: AudioSink,
    buffer: Vec<f32>,
}

impl FakeAudio {
    /// A fake that writes into `writer` and reports into `sink`.
    pub fn new(writer: AudioWriter, sink: AudioSink, script: FakeScript) -> Self {
        Self {
            writer,
            script,
            start_ns: None,
            packets: 0,
            frames: 0,
            gaps: Vec::new(),
            mutes: Vec::new(),
            sink,
            buffer: Vec::new(),
        }
    }

    /// Writes every packet whose end time is not after `now_ns`. Packet `k` ends at
    /// `start + (k + 1) * packet_frames / (rate * (1 + ppm * 1e-6))` seconds, where `start` is the
    /// first `now_ns`. A packet that starts inside a gap is skipped, not written. A packet that
    /// starts inside a mute is written as silence. The first packet written sets the status to
    /// `Live`.
    pub fn pump(&mut self, now_ns: u64) {
        let start = *self.start_ns.get_or_insert(now_ns);
        let format = self.script.format;
        let rate = f64::from(format.sample_rate);
        let device_rate = rate * (1.0 + self.script.drift_ppm * 1e-6);
        let packet_frames = u64::from(format.sample_rate / 1000 * self.script.packet_ms);
        let channels = usize::from(format.channels);
        loop {
            let first_frame = self.packets * packet_frames;
            let end_ns = start + ns_for_frames(first_frame + packet_frames, device_rate);
            if end_ns > now_ns {
                return;
            }
            self.packets += 1;
            let captured_ns = start + ns_for_frames(first_frame, device_rate);
            if self.gaps.iter().any(|(from, to)| (*from..*to).contains(&captured_ns)) {
                continue;
            }
            let frames = usize::try_from(packet_frames).unwrap_or(0);
            let muted = self.mutes.iter().any(|(from, to)| (*from..*to).contains(&captured_ns));
            let written = match self.script.signal {
                _ if muted => self.writer.write_silence(frames, Some(captured_ns)),
                FakeSignal::Silence => self.writer.write_silence(frames, Some(captured_ns)),
                FakeSignal::Constant(level) => {
                    self.buffer.clear();
                    self.buffer.resize(frames * channels, level);
                    self.writer.write(&self.buffer, Some(captured_ns))
                }
                FakeSignal::Sine { hz, amplitude } => {
                    self.buffer.clear();
                    for frame in 0..packet_frames {
                        #[expect(clippy::cast_precision_loss, reason = "frame indexes stay far below 2^52")]
                        let phase = TAU * hz * (first_frame + frame) as f64 / rate;
                        #[expect(clippy::cast_possible_truncation, reason = "a sample is f32")]
                        let sample = (f64::from(amplitude) * phase.sin()) as f32;
                        self.buffer.extend(std::iter::repeat_n(sample, channels));
                    }
                    self.writer.write(&self.buffer, Some(captured_ns))
                }
            };
            self.frames += written as u64;
            if self.sink.status() == LiveStatus::Starting {
                self.sink.set_status(LiveStatus::Live);
            }
        }
    }

    /// No packets from `from_ns` to `to_ns`.
    pub fn add_gap(&mut self, from_ns: u64, to_ns: u64) {
        self.gaps.push((from_ns, to_ns));
    }

    /// Silence from `from_ns` to `to_ns`: packets with the same sizes and times as the signal's,
    /// which the device keeps sending. The signal's phase goes on underneath.
    pub fn add_mute(&mut self, from_ns: u64, to_ns: u64) {
        self.mutes.push((from_ns, to_ns));
    }

    /// Tells the reader that samples were lost.
    pub fn mark_discontinuity(&self) {
        self.writer.mark_discontinuity();
    }

    /// Frames written to the ring so far.
    pub fn frames_written(&self) -> u64 {
        self.frames
    }
}

/// Nanoseconds that `frames` last at `device_rate`.
fn ns_for_frames(frames: u64, device_rate: f64) -> u64 {
    #[expect(clippy::cast_precision_loss, reason = "frame counts stay far below 2^52")]
    let seconds = frames as f64 / device_rate;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a positive duration"
    )]
    let ns = (seconds * 1e9).round() as u64;
    ns
}

/// Endpoint id of the diagnostic tone (`--audio-test-tone`). No device has it.
pub const TEST_TONE_ENDPOINT: &str = "moonbase:test-tone";
/// Frequency of the diagnostic tone.
pub const TEST_TONE_HZ: f64 = 1000.0;
/// Peak level of the diagnostic tone: -12 dBFS peak, -15.05 dBFS RMS.
pub const TEST_TONE_AMPLITUDE: f32 = 0.25;

/// The session key of the diagnostic tone.
pub fn test_tone_key() -> AudioKey {
    AudioKey::Input {
        endpoint: TEST_TONE_ENDPOINT.to_owned(),
    }
}

/// 48 kHz stereo, a sine of [`TEST_TONE_HZ`] at [`TEST_TONE_AMPLITUDE`], 0 ppm, 10 ms packets, no
/// open error.
pub fn test_tone_script() -> FakeScript {
    FakeScript {
        format: AudioFormat {
            sample_rate: 48_000,
            channels: 2,
        },
        signal: FakeSignal::Sine {
            hz: TEST_TONE_HZ,
            amplitude: TEST_TONE_AMPLITUDE,
        },
        drift_ppm: 0.0,
        packet_ms: 10,
        open_error: None,
    }
}

/// Opens the test tone from a real-time fake, and every other key from `inner`.
pub struct TestToneSessions {
    tone: FakeAudioSessions,
    inner: Box<dyn AudioSessionFactory>,
}

impl TestToneSessions {
    /// The tone on top of `inner`.
    pub fn new(inner: Box<dyn AudioSessionFactory>) -> Self {
        let tone = FakeAudioSessions::real_time();
        tone.script(test_tone_key(), test_tone_script());
        Self { tone, inner }
    }
}

impl std::fmt::Debug for TestToneSessions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("TestToneSessions").finish_non_exhaustive()
    }
}

impl AudioSessionFactory for TestToneSessions {
    fn open(&self, key: &AudioKey, sink: AudioSink) -> Result<Box<dyn AudioSession>, LiveError> {
        if key == &test_tone_key() {
            self.tone.open(key, sink)
        } else {
            self.inner.open(key, sink)
        }
    }
}

type Running = Arc<Mutex<FakeAudio>>;

#[derive(Default)]
struct FakeShared {
    scripts: Mutex<HashMap<AudioKey, FakeScript>>,
    gaps: Mutex<HashMap<AudioKey, Vec<(u64, u64)>>>,
    mutes: Mutex<HashMap<AudioKey, Vec<(u64, u64)>>>,
    running: Mutex<Vec<(u64, AudioKey, Running)>>,
    next_id: AtomicUsize,
    opens: AtomicUsize,
    closes: AtomicUsize,
    real_time: bool,
}

/// Opens [`FakeAudio`] sessions. Clones share one set of scripts and counters.
#[derive(Clone)]
pub struct FakeAudioSessions {
    shared: Arc<FakeShared>,
}

impl std::fmt::Debug for FakeAudioSessions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("FakeAudioSessions").finish_non_exhaustive()
    }
}

impl FakeAudioSessions {
    /// Sessions that play only when a test calls [`FakeAudioSessions::pump`].
    pub fn manual() -> Self {
        Self {
            shared: Arc::new(FakeShared::default()),
        }
    }

    /// Sessions that each run a thread, `audio-fake`, pumping every 10 ms on the media clock.
    pub fn real_time() -> Self {
        Self {
            shared: Arc::new(FakeShared {
                real_time: true,
                ..FakeShared::default()
            }),
        }
    }

    /// The script `key` plays from now on. Keys without one play [`FakeScript::default`].
    pub fn script(&self, key: AudioKey, script: FakeScript) {
        lock(&self.shared.scripts).insert(key, script);
    }

    /// No packets from `from_ns` to `to_ns`. The status stays `Live`.
    pub fn gap(&self, key: &AudioKey, from_ns: u64, to_ns: u64) {
        lock(&self.shared.gaps)
            .entry(key.clone())
            .or_default()
            .push((from_ns, to_ns));
        for (_, running_key, audio) in lock(&self.shared.running).iter() {
            if running_key == key {
                lock(audio).add_gap(from_ns, to_ns);
            }
        }
    }

    /// Silence from `from_ns` to `to_ns`. The device keeps sending packets at their times, with
    /// zeros in them, as a microphone does in a quiet room. Use [`gap`](Self::gap) for packets that
    /// get lost.
    pub fn mute(&self, key: &AudioKey, from_ns: u64, to_ns: u64) {
        lock(&self.shared.mutes)
            .entry(key.clone())
            .or_default()
            .push((from_ns, to_ns));
        for (_, running_key, audio) in lock(&self.shared.running).iter() {
            if running_key == key {
                lock(audio).add_mute(from_ns, to_ns);
            }
        }
    }

    /// The open session of `key` reports `error`. The manager closes it and opens it again.
    pub fn fail(&self, key: &AudioKey, error: &LiveError) {
        for (_, running_key, audio) in lock(&self.shared.running).iter() {
            if running_key == key {
                lock(audio).sink.set_status(LiveStatus::Failed(error.clone()));
            }
        }
    }

    /// Makes the next opens of `key` fail with `error`, or work again with `None`.
    pub fn set_open_error(&self, key: &AudioKey, error: Option<LiveError>) {
        if let Some(script) = lock(&self.shared.scripts).get_mut(key) {
            script.open_error = error;
        } else {
            lock(&self.shared.scripts).insert(
                key.clone(),
                FakeScript {
                    open_error: error,
                    ..FakeScript::default()
                },
            );
        }
    }

    /// Pumps every open session to `now_ns`.
    pub fn pump(&self, now_ns: u64) {
        for (_, _, audio) in lock(&self.shared.running).iter() {
            lock(audio).pump(now_ns);
        }
    }

    /// Sessions opened so far. A failed open does not count.
    pub fn opens(&self) -> usize {
        self.shared.opens.load(Ordering::SeqCst)
    }

    /// Sessions closed so far.
    pub fn closes(&self) -> usize {
        self.shared.closes.load(Ordering::SeqCst)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct FakeSession {
    shared: Arc<FakeShared>,
    id: u64,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl AudioSession for FakeSession {}

impl Drop for FakeSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        lock(&self.shared.running).retain(|(id, _, _)| *id != self.id);
        self.shared.closes.fetch_add(1, Ordering::SeqCst);
    }
}

impl AudioSessionFactory for FakeAudioSessions {
    fn open(&self, key: &AudioKey, sink: AudioSink) -> Result<Box<dyn AudioSession>, LiveError> {
        let script = lock(&self.shared.scripts).get(key).cloned().unwrap_or_default();
        if let Some(error) = script.open_error.clone() {
            return Err(error);
        }
        let writer = sink.start(script.format);
        let mut audio = FakeAudio::new(writer, sink, script);
        audio.gaps = lock(&self.shared.gaps).get(key).cloned().unwrap_or_default();
        audio.mutes = lock(&self.shared.mutes).get(key).cloned().unwrap_or_default();
        let audio: Running = Arc::new(Mutex::new(audio));
        let id = self.shared.next_id.fetch_add(1, Ordering::SeqCst) as u64;
        lock(&self.shared.running).push((id, key.clone(), Arc::clone(&audio)));
        self.shared.opens.fetch_add(1, Ordering::SeqCst);
        let stop = Arc::new(AtomicBool::new(false));
        let thread = if self.shared.real_time {
            let stop = Arc::clone(&stop);
            thread::Builder::new()
                .name("audio-fake".to_owned())
                .spawn(move || {
                    // As a device thread: the test tone must not stutter where a microphone would not.
                    let _priority = crate::pro_audio_thread();
                    while !stop.load(Ordering::Relaxed) {
                        lock(&audio).pump(MediaClock::now_ns());
                        thread::sleep(Duration::from_millis(10));
                    }
                })
                .ok()
        } else {
            None
        };
        Ok(Box::new(FakeSession {
            shared: Arc::clone(&self.shared),
            id,
            stop,
            thread,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_manager::{AudioManager, NoAudioSessions};
    use std::time::Instant;

    fn mic() -> AudioKey {
        AudioKey::Input {
            endpoint: "mic-1".to_owned(),
        }
    }

    /// A fake session opened by a manager, and its reader.
    fn open(fake: &FakeAudioSessions) -> (AudioManager, crate::audio_live::AudioReader, crate::AudioSubscription) {
        let manager = AudioManager::manual(Box::new(fake.clone()), Duration::from_secs(10), Duration::from_secs(2));
        let subscription = manager.acquire(mic());
        manager.sweep(Instant::now());
        let reader = subscription.live().take_reader().expect("reader");
        (manager, reader, subscription)
    }

    fn drain(reader: &mut crate::audio_live::AudioReader, total: &mut u64) {
        let mut scratch = [0.0_f32; 4096];
        loop {
            let frames = reader.read(&mut scratch);
            if frames == 0 {
                return;
            }
            *total += frames as u64;
        }
    }

    #[test]
    fn a_fake_at_plus_200_ppm_writes_200_ppm_more() {
        let fake = FakeAudioSessions::manual();
        fake.script(
            mic(),
            FakeScript {
                drift_ppm: 200.0,
                ..FakeScript::default()
            },
        );
        let (_manager, mut reader, _subscription) = open(&fake);
        let mut total = 0;
        for step in 0..=10_000_u64 {
            fake.pump(step * 10_000_000);
            drain(&mut reader, &mut total);
        }
        assert!(total.abs_diff(4_800_960) <= 480, "{total} frames in 100 s");
    }

    #[test]
    fn a_gap_writes_nothing_and_keeps_live() {
        let fake = FakeAudioSessions::manual();
        let (_manager, mut reader, subscription) = open(&fake);
        fake.gap(&mic(), 1_000_000_000, 1_500_000_000);
        let mut total = 0;
        for step in 0..=200_u64 {
            fake.pump(step * 10_000_000);
            drain(&mut reader, &mut total);
        }
        // 2 s of audio minus 0.5 s of gap.
        assert_eq!(total, 72_000);
        assert_eq!(*subscription.live().status.borrow(), LiveStatus::Live);
    }

    #[test]
    fn a_mute_writes_the_same_packets_as_zeros() {
        let fake = FakeAudioSessions::manual();
        let (_manager, mut reader, _subscription) = open(&fake);
        fake.mute(&mic(), 500_000_000, 1_000_000_000);
        let mut scratch = [0.0_f32; 480];
        let (mut total, mut loud, mut quiet) = (0, 0, 0);
        for step in 0..=200_u64 {
            fake.pump(step * 10_000_000);
            loop {
                let frames = reader.read(&mut scratch);
                if frames == 0 {
                    break;
                }
                total += frames;
                let peak = scratch[..frames]
                    .iter()
                    .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
                if step * 10_000_000 <= 500_000_000 || step * 10_000_000 > 1_010_000_000 {
                    loud += usize::from(peak > 0.1);
                } else {
                    quiet += usize::from(peak == 0.0);
                }
            }
        }
        // 2 s of audio, none of it lost.
        assert_eq!(total, 96_000);
        assert!(loud > 100, "{loud} loud reads");
        assert!(quiet >= 45, "{quiet} silent reads inside the mute");
    }

    #[test]
    fn test_tone_sessions_route_only_the_tone_key() {
        let sessions = TestToneSessions::new(Box::new(NoAudioSessions));
        assert!(sessions.open(&test_tone_key(), AudioSink::new().0).is_ok());
        let error = sessions
            .open(&mic(), AudioSink::new().0)
            .err()
            .expect("the inner factory refuses");
        assert_eq!(error.code, bridge_contract::source_error_code::UNSUPPORTED);
    }
}
