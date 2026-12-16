//! A synthetic camera and microphone that flash and beep together (`--av-sync-test`).
//!
//! Both devices follow one schedule on the [`MediaClock`]: [`flash_on`]. The camera publishes a white
//! frame exactly when the flash starts and a black one when it ends. The microphone plays a 1 kHz
//! sine only while the flash is on, sample accurate. A recording of the stream then shows how far
//! the sound lags the picture. Everything after the devices is the real path: managers, renderer,
//! mixer and encoder.
//!
//! The devices have an id that no list shows. Bridge does not check the ids of a document against
//! the device list, so a document that names them loads and opens them like any other device.

use std::f64::consts::TAU;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use crate::audio_live::{AudioFormat, AudioKey, AudioSink};
use crate::audio_manager::{AudioSession, AudioSessionFactory};
use crate::clock::MediaClock;
use crate::frame::VideoFrame;
use crate::live::{LiveError, LiveSink};
use crate::manager::{Session, SessionFactory, SessionKey};

/// Id of the synthetic camera and of the synthetic microphone.
pub const SYNC_TEST_DEVICE: &str = "moonbase:sync-test";
/// Time from one flash to the next. Not a multiple of any frame period, so the flash sweeps the
/// frame grid.
pub const FLASH_PERIOD_NS: u64 = 2_005_000_000;
/// How long a flash lasts.
pub const FLASH_NS: u64 = 200_000_000;
/// Frequency of the beep.
pub const BEEP_HZ: f64 = 1000.0;
/// Peak level of the beep.
pub const BEEP_AMPLITUDE: f32 = 0.5;

const WIDTH: u32 = 64;
const HEIGHT: u32 = 36;
const RATE: u32 = 48_000;
const PACKET_FRAMES: u64 = 480;
const PACKET_SAMPLES: usize = 480;

/// Whether the flash is on at `ns` on the media clock.
pub const fn flash_on(ns: u64) -> bool {
    ns % FLASH_PERIOD_NS < FLASH_NS
}

/// The first edge after `ns`: its time and whether the flash is on from there.
pub const fn next_edge(ns: u64) -> (u64, bool) {
    let base = ns / FLASH_PERIOD_NS * FLASH_PERIOD_NS;
    if ns < base + FLASH_NS {
        (base + FLASH_NS, false)
    } else {
        (base + FLASH_PERIOD_NS, true)
    }
}

/// The session key of the synthetic camera, whatever the request.
fn is_camera(key: &SessionKey) -> bool {
    matches!(key, SessionKey::Camera { id, .. } if id == SYNC_TEST_DEVICE)
}

/// The session key of the synthetic microphone.
pub fn sync_test_key() -> AudioKey {
    AudioKey::Input {
        endpoint: SYNC_TEST_DEVICE.to_owned(),
    }
}

/// Counts the threads of the sessions that run.
#[derive(Debug, Clone, Default)]
struct Running(Arc<AtomicUsize>);

struct RunGuard(Arc<AtomicUsize>);

impl Running {
    fn enter(&self) -> RunGuard {
        self.0.fetch_add(1, Ordering::SeqCst);
        RunGuard(Arc::clone(&self.0))
    }

    fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A thread that stops and joins when dropped.
struct Worker {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Worker {
    fn spawn(name: &str, running: &Running, body: impl FnOnce(&AtomicBool) + Send + 'static) -> Option<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let guard = running.enter();
        let flag = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                let _guard = guard;
                body(&flag);
            })
            .ok()?;
        Some(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Sleeps until `target_ns` on the media clock, in steps short enough to notice `stop`. The last
/// two milliseconds spin, so a Windows timer tick does not move the edge. Returns false on stop.
fn wait_until(target_ns: u64, stop: &AtomicBool) -> bool {
    loop {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        let now = MediaClock::now_ns();
        if now >= target_ns {
            return true;
        }
        let left = target_ns - now;
        if left > 3_000_000 {
            thread::sleep(Duration::from_nanos((left - 2_000_000).min(10_000_000)));
        } else {
            std::hint::spin_loop();
        }
    }
}

/// A 64x36 BGRA frame, white or black.
fn picture(seq: u64, captured_ns: u64, on: bool) -> VideoFrame {
    let level = if on { 255 } else { 0 };
    let mut data = vec![level; (WIDTH * HEIGHT * 4) as usize];
    for alpha in data.iter_mut().skip(3).step_by(4) {
        *alpha = 255;
    }
    VideoFrame::bgra(seq, captured_ns, WIDTH, HEIGHT, (WIDTH * 4) as usize, data)
}

/// Opens the synthetic camera, and every other key from `inner`.
pub struct SyncTestSessions {
    inner: Box<dyn SessionFactory>,
    running: Running,
}

impl SyncTestSessions {
    /// The synthetic camera on top of `inner`.
    pub fn new(inner: Box<dyn SessionFactory>) -> Self {
        Self {
            inner,
            running: Running::default(),
        }
    }

    /// Threads of open sessions of the synthetic camera.
    pub fn running(&self) -> usize {
        self.running.count()
    }
}

impl std::fmt::Debug for SyncTestSessions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("SyncTestSessions").finish_non_exhaustive()
    }
}

struct CameraSession {
    _worker: Worker,
}

impl Session for CameraSession {}

impl SessionFactory for SyncTestSessions {
    fn open(&self, key: &SessionKey, sink: LiveSink) -> Result<Box<dyn Session>, LiveError> {
        if !is_camera(key) {
            return self.inner.open(key, sink);
        }
        // Something at once, then a frame at every edge.
        let now = MediaClock::now_ns();
        sink.publish(picture(1, now, flash_on(now)));
        let worker = Worker::spawn("sync-test-camera", &self.running, move |stop| {
            let mut seq = 1;
            let mut after = now;
            loop {
                let (edge, on) = next_edge(after);
                if !wait_until(edge, stop) {
                    return;
                }
                seq += 1;
                sink.publish(picture(seq, edge, on));
                after = edge;
            }
        })
        .ok_or_else(|| LiveError {
            code: bridge_contract::source_error_code::UNSUPPORTED,
            message: "cannot start the sync test camera".to_owned(),
        })?;
        Ok(Box::new(CameraSession { _worker: worker }))
    }
}

/// Capture time of frame `index` of a stream that started at `start_ns`.
fn frame_ns(start_ns: u64, index: u64) -> u64 {
    start_ns + index * 1_000_000_000 / u64::from(RATE)
}

/// Fills `out` (stereo) with frames `first..first + frames` of the beep: the sine while the flash
/// is on at the time of the frame, exact zeros otherwise. The phase follows the frame index.
fn fill(start_ns: u64, first: u64, out: &mut Vec<f32>, frames: u64) {
    out.clear();
    for index in first..first + frames {
        let sample = if flash_on(frame_ns(start_ns, index)) {
            #[expect(clippy::cast_precision_loss, reason = "frame indexes stay far below 2^52")]
            let phase = TAU * BEEP_HZ * index as f64 / f64::from(RATE);
            #[expect(clippy::cast_possible_truncation, reason = "a sample is f32")]
            let sample = (f64::from(BEEP_AMPLITUDE) * phase.sin()) as f32;
            sample
        } else {
            0.0
        };
        out.extend([sample, sample]);
    }
}

/// Opens the synthetic microphone, and every other key from `inner`.
pub struct SyncTestAudio {
    inner: Box<dyn AudioSessionFactory>,
    running: Running,
}

impl SyncTestAudio {
    /// The synthetic microphone on top of `inner`.
    pub fn new(inner: Box<dyn AudioSessionFactory>) -> Self {
        Self {
            inner,
            running: Running::default(),
        }
    }

    /// Threads of open sessions of the synthetic microphone.
    pub fn running(&self) -> usize {
        self.running.count()
    }
}

impl std::fmt::Debug for SyncTestAudio {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("SyncTestAudio").finish_non_exhaustive()
    }
}

struct MicSession {
    _worker: Worker,
}

impl AudioSession for MicSession {}

impl AudioSessionFactory for SyncTestAudio {
    fn open(&self, key: &AudioKey, sink: AudioSink) -> Result<Box<dyn AudioSession>, LiveError> {
        if key != &sync_test_key() {
            return self.inner.open(key, sink);
        }
        let format = AudioFormat {
            sample_rate: RATE,
            channels: 2,
        };
        let mut writer = sink.start(format);
        let worker = Worker::spawn("sync-test-audio", &self.running, move |stop| {
            // As a device thread: the beep must not stutter where a microphone would not.
            let _priority = crate::pro_audio_thread();
            let start = MediaClock::now_ns();
            let mut buffer = Vec::new();
            let mut packet = 0;
            loop {
                // Packet `packet` ends at `start + (packet + 1) * 10 ms`, as a device delivers it.
                if !wait_until(frame_ns(start, (packet + 1) * PACKET_FRAMES), stop) {
                    return;
                }
                let first = packet * PACKET_FRAMES;
                fill(start, first, &mut buffer, PACKET_FRAMES);
                if buffer.iter().all(|sample| *sample == 0.0) {
                    writer.write_silence(PACKET_SAMPLES, Some(frame_ns(start, first)));
                } else {
                    writer.write(&buffer, Some(frame_ns(start, first)));
                }
                if packet == 0 {
                    sink.set_status(crate::live::LiveStatus::Live);
                }
                packet += 1;
            }
        })
        .ok_or_else(|| LiveError {
            code: bridge_contract::source_error_code::UNSUPPORTED,
            message: "cannot start the sync test microphone".to_owned(),
        })?;
        Ok(Box::new(MicSession { _worker: worker }))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Instant;

    use super::*;
    use crate::camera::CameraRequest;
    use crate::manager::SourceManager;

    fn camera(id: &str) -> SessionKey {
        SessionKey::Camera {
            id: id.to_owned(),
            request: CameraRequest {
                width: 1280,
                height: 720,
                frame_rate: 30,
            },
        }
    }

    #[derive(Default)]
    struct Spy(Arc<Mutex<Vec<String>>>);

    struct Idle;

    impl Session for Idle {}
    impl AudioSession for Idle {}

    impl SessionFactory for Spy {
        fn open(&self, key: &SessionKey, _: LiveSink) -> Result<Box<dyn Session>, LiveError> {
            self.0.lock().expect("spy").push(format!("{key:?}"));
            Ok(Box::new(Idle))
        }
    }

    impl AudioSessionFactory for Spy {
        fn open(&self, key: &AudioKey, _: AudioSink) -> Result<Box<dyn AudioSession>, LiveError> {
            self.0.lock().expect("spy").push(format!("{key:?}"));
            Ok(Box::new(Idle))
        }
    }

    fn is_zero(sample: f32) -> bool {
        sample.to_bits() == 0
    }

    #[test]
    fn the_flash_follows_the_schedule() {
        assert!(flash_on(0));
        assert!(flash_on(199_999_999));
        assert!(!flash_on(200_000_000));
        assert!(!flash_on(2_004_999_999));
        assert!(flash_on(2_005_000_000));
        assert!(flash_on(3 * FLASH_PERIOD_NS + 5));
    }

    #[test]
    fn edges_alternate_and_flip_the_flash_exactly() {
        let mut after = 12_345;
        let mut on = flash_on(after);
        for _ in 0..20 {
            let (edge, goes_on) = next_edge(after);
            assert!(edge > after);
            assert_eq!(goes_on, !on, "edges alternate");
            assert_eq!(flash_on(edge), goes_on);
            assert_eq!(flash_on(edge - 1), on);
            on = goes_on;
            after = edge;
        }
        // An edge itself is not "after" itself.
        assert_eq!(next_edge(FLASH_NS), (FLASH_PERIOD_NS, true));
        assert_eq!(next_edge(0), (FLASH_NS, false));
    }

    #[test]
    fn samples_switch_within_one_sample_of_the_edges() {
        let start = 777_000_123;
        let frames = 5 * 48_000;
        let mut out = Vec::new();
        fill(start, 0, &mut out, frames);
        let mut edges = Vec::new();
        let mut after = start;
        loop {
            let (edge, _) = next_edge(after);
            if edge >= frame_ns(start, frames) {
                break;
            }
            edges.push(edge);
            after = edge;
        }
        assert!(edges.len() >= 4, "{edges:?}");
        let left = |index: usize| out[index * 2];
        for index in 0..usize::try_from(frames).expect("fits") {
            let on = flash_on(frame_ns(start, index as u64));
            // A sine has zero crossings; an off sample is exactly zero.
            assert!(on || is_zero(left(index)), "frame {index}");
            assert_eq!(left(index).to_bits(), out[index * 2 + 1].to_bits());
        }
        for edge in edges {
            // The first frame at or after the edge.
            let index = usize::try_from(((edge - start) * u64::from(RATE)).div_ceil(1_000_000_000)).expect("fits");
            if flash_on(edge) {
                assert!(is_zero(left(index - 1)), "silent before {edge}");
                // The sine starts at the edge, to one sample (its first sample may be a crossing).
                assert!(!is_zero(left(index)) || !is_zero(left(index + 1)), "beep from {edge}");
            } else {
                assert!(is_zero(left(index)), "silent from {edge}");
                assert!(
                    !is_zero(left(index - 1)) || !is_zero(left(index - 2)),
                    "beep until {edge}"
                );
            }
        }
    }

    #[test]
    fn the_beep_is_a_one_khz_sine_at_half_scale() {
        let mut out = Vec::new();
        // The start is at a flash, so the first 200 ms sound.
        fill(FLASH_PERIOD_NS * 10, 0, &mut out, 480);
        let peak = out.iter().fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        assert!((peak - BEEP_AMPLITUDE).abs() < 1e-3, "{peak}");
        // 48 frames a cycle: a quarter later it peaks.
        assert!((out[12 * 2] - BEEP_AMPLITUDE).abs() < 1e-3);
        assert!(out[48 * 2].abs() < 1e-3);
    }

    #[test]
    fn other_video_keys_reach_the_inner_factory() {
        let spy = Spy::default();
        let seen = Arc::clone(&spy.0);
        let sessions = SyncTestSessions::new(Box::new(spy));
        for key in [
            camera("some camera"),
            SessionKey::Display {
                id: "display".to_owned(),
                cursor: false,
            },
        ] {
            let (sink, _) = LiveSink::new();
            drop(SessionFactory::open(&sessions, &key, sink).expect("inner"));
        }
        assert_eq!(seen.lock().expect("spy").len(), 2);
        assert_eq!(sessions.running(), 0);
    }

    #[test]
    fn other_audio_keys_reach_the_inner_factory() {
        let spy = Spy::default();
        let seen = Arc::clone(&spy.0);
        let sessions = SyncTestAudio::new(Box::new(spy));
        for key in [
            AudioKey::System,
            AudioKey::Input {
                endpoint: "mic".to_owned(),
            },
        ] {
            let (sink, _) = AudioSink::new();
            drop(AudioSessionFactory::open(&sessions, &key, sink).expect("inner"));
        }
        assert_eq!(seen.lock().expect("spy").len(), 2);
        assert_eq!(sessions.running(), 0);
    }

    #[test]
    fn the_camera_publishes_at_start_and_at_every_edge_and_stops() {
        let spy = Spy::default();
        let seen = Arc::clone(&spy.0);
        let sessions = SyncTestSessions::new(Box::new(spy));
        let (sink, source) = LiveSink::new();
        let session = SessionFactory::open(&sessions, &camera(SYNC_TEST_DEVICE), sink).expect("opens");
        assert!(seen.lock().expect("spy").is_empty(), "the inner factory is not used");
        assert_eq!(sessions.running(), 1);
        let first = source.frames.borrow().clone().expect("a frame at start");
        assert_eq!((first.width, first.height), (64, 36));
        assert!(first.is_consistent());
        // The next edge is at most 1.8 s away; wait for a frame with a newer seq.
        let until = Instant::now() + Duration::from_secs(3);
        let mut next = None;
        while Instant::now() < until && next.is_none() {
            thread::sleep(Duration::from_millis(5));
            next = source.frames.borrow().clone().filter(|frame| frame.seq > first.seq);
        }
        let next = next.expect("a frame at an edge");
        // The frame says when its edge was, and its colour is the flash at that time.
        let white = match &next.pixels {
            crate::frame::FramePixels::Cpu { data, .. } => data[0] == 255,
            crate::frame::FramePixels::Gpu(_) => unreachable!("memory frame"),
        };
        assert_eq!(white, flash_on(next.captured_ns));
        assert!(MediaClock::now_ns() >= next.captured_ns);
        drop(session);
        assert_eq!(sessions.running(), 0, "the thread is gone");
    }

    #[test]
    fn the_microphone_delivers_stamped_packets_and_stops() {
        let sessions = SyncTestAudio::new(Box::new(Spy::default()));
        let (sink, live) = AudioSink::new();
        let session = AudioSessionFactory::open(&sessions, &sync_test_key(), sink).expect("opens");
        assert_eq!(sessions.running(), 1);
        let reader = live.take_reader().expect("a reader");
        thread::sleep(Duration::from_millis(300));
        let written = reader.written_frames();
        assert!((10_000..=17_000).contains(&written), "{written}");
        // Packets end on the 10 ms grid from the start, so the stamp is a whole number of packets
        // after the first one.
        let end = reader.last_packet_end_ns().expect("stamped");
        assert!(end <= MediaClock::now_ns() + 1_000_000);
        drop(session);
        assert_eq!(sessions.running(), 0, "the thread is gone");
        let after = reader.written_frames();
        thread::sleep(Duration::from_millis(50));
        assert_eq!(reader.written_frames(), after, "nothing is written after the close");
    }

    #[test]
    fn a_manager_opens_the_camera_without_the_inner_factory() {
        let spy = Spy::default();
        let seen = Arc::clone(&spy.0);
        let manager = SourceManager::manual(
            Box::new(SyncTestSessions::new(Box::new(spy))),
            Duration::from_secs(10),
            Duration::from_secs(2),
        );
        let subscription = manager.acquire(camera(SYNC_TEST_DEVICE));
        manager.sweep(Instant::now());
        assert!(subscription.source().frames.borrow().is_some());
        assert!(seen.lock().expect("spy").is_empty());
    }
}
