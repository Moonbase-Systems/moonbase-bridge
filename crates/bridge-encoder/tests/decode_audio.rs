//! Audio file sessions against `fake-ffmpeg`, and against the real `ffmpeg` when there is one.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bridge_audio::ClipLoader;
use bridge_encoder::{AudioClips, AudioFileSessions};
use bridge_platform::{
    AudioKey, AudioManager, AudioSession, AudioSessionFactory, AudioSink, AudioSubscription, LiveError, LiveStatus,
};
use pretty_assertions::assert_eq;

/// The sessions behind the file ones: every other key is counted and refused.
#[derive(Default)]
struct Inner(Arc<Mutex<Vec<AudioKey>>>);

impl AudioSessionFactory for Inner {
    fn open(&self, key: &AudioKey, _: AudioSink) -> Result<Box<dyn AudioSession>, LiveError> {
        self.0.lock().expect("keys").push(key.clone());
        Err(LiveError {
            code: "inner",
            message: "the inner factory".to_owned(),
        })
    }
}

struct Bench {
    dir: tempfile::TempDir,
    manager: AudioManager,
    inner: Arc<Mutex<Vec<AudioKey>>>,
}

fn fake() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fake-ffmpeg"))
}

fn bench() -> Bench {
    bench_with(Some(fake()))
}

fn bench_with(ffmpeg: Option<PathBuf>) -> Bench {
    let dir = tempfile::tempdir().expect("dir");
    let inner = Inner::default();
    let keys = Arc::clone(&inner.0);
    let sessions = AudioFileSessions::new(ffmpeg, dir.path().to_owned(), Box::new(inner));
    Bench {
        dir,
        manager: AudioManager::manual(Box::new(sessions), Duration::from_secs(10), Duration::from_secs(2)),
        inner: keys,
    }
}

fn digest(id: char) -> String {
    std::iter::repeat_n(id, 64).collect()
}

fn key(id: char) -> AudioKey {
    AudioKey::File { sha256: digest(id) }
}

impl Bench {
    fn store(&self, id: char, audio: &str) {
        std::fs::write(self.dir.path().join(digest(id)), audio).expect("audio file");
    }

    fn file(&self, id: char) -> PathBuf {
        self.dir.path().join(digest(id))
    }

    /// The arguments of every decode of the file.
    fn decodes(&self, id: char) -> Vec<String> {
        std::fs::read_to_string(format!("{}.log", self.file(id).display()))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn sweep(&self) {
        self.manager.sweep(Instant::now());
    }
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn is_live(subscription: &AudioSubscription) -> bool {
    *subscription.live().status.borrow() == LiveStatus::Live
}

fn failed_with(subscription: &AudioSubscription) -> Option<(&'static str, String)> {
    match &*subscription.live().status.borrow() {
        LiveStatus::Failed(error) => Some((error.code, error.message.clone())),
        _ => None,
    }
}

fn live(bench: &Bench, id: char) -> AudioSubscription {
    let subscription = bench.manager.acquire(key(id));
    bench.sweep();
    wait_for("the session to be live", || is_live(&subscription));
    subscription
}

#[test]
fn a_mono_file_has_a_mono_format() {
    let bench = bench();
    bench.store('a', "fake-audio channels=1");
    let subscription = live(&bench, 'a');
    let format = subscription.live().format.borrow().expect("format");
    assert_eq!((format.sample_rate, format.channels), (48_000, 1));
    let reader = subscription.live().take_reader().expect("reader");
    assert_eq!(reader.format().channels, 1);
}

#[test]
fn a_stereo_file_has_a_stereo_format_and_loops() {
    let bench = bench();
    bench.store('a', "fake-audio channels=2 samples=480");
    let subscription = live(&bench, 'a');
    let format = subscription.live().format.borrow().expect("format");
    assert_eq!((format.sample_rate, format.channels), (48_000, 2));
    assert!(
        bench.decodes('a')[0].contains("-stream_loop -1"),
        "{:?}",
        bench.decodes('a')
    );
}

#[test]
fn one_second_of_wall_time_gives_one_second_of_audio() {
    let bench = bench();
    bench.store('a', "fake-audio channels=2");
    let subscription = live(&bench, 'a');
    let mut reader = subscription.live().take_reader().expect("reader");
    let mut out = vec![0.0; 9600];
    // The count starts with the first frames, the time with them too.
    wait_for("the first frames", || reader.available_frames() > 0);
    let started = Instant::now();
    let mut frames = 0;
    while started.elapsed() < Duration::from_secs(1) {
        frames += reader.read(&mut out);
        std::thread::sleep(Duration::from_millis(5));
    }
    frames += reader.read(&mut out);
    let expected = started.elapsed().as_secs_f64() * 48_000.0;
    assert!(
        (f64::from(u32::try_from(frames).expect("frames")) - expected).abs() <= 2400.0,
        "{frames} frames in {expected} expected"
    );
    assert!(frames > 0 && out[..2].iter().all(|sample| (*sample - 0.25).abs() < 1e-6));
}

#[test]
fn two_subscriptions_run_one_process() {
    let bench = bench();
    bench.store('a', "fake-audio");
    let first = bench.manager.acquire(key('a'));
    let second = bench.manager.acquire(key('a'));
    bench.sweep();
    wait_for("the session to be live", || is_live(&first));
    assert!(is_live(&second));
    assert_eq!(bench.decodes('a').len(), 1);
}

#[test]
fn a_file_that_arrives_late_plays_on_the_next_retry() {
    let bench = bench();
    let subscription = bench.manager.acquire(key('a'));
    let base = Instant::now();
    bench.manager.sweep(base);
    assert_eq!(failed_with(&subscription).map(|failed| failed.0), Some("asset_missing"));
    bench.store('a', "fake-audio");
    bench.manager.sweep(base + Duration::from_secs(1));
    assert_eq!(failed_with(&subscription).map(|failed| failed.0), Some("asset_missing"));
    bench.manager.sweep(base + Duration::from_secs(3));
    wait_for("the session to be live", || is_live(&subscription));
}

#[test]
fn a_digest_is_never_a_path() {
    let bench = bench();
    bench.store('a', "fake-audio");
    let subscription = bench.manager.acquire(AudioKey::File {
        sha256: format!("../{}", digest('a')),
    });
    bench.sweep();
    assert_eq!(failed_with(&subscription).map(|failed| failed.0), Some("asset_missing"));
}

#[test]
fn without_ffmpeg_a_file_is_unsupported() {
    let bench = bench_with(None);
    bench.store('a', "fake-audio");
    let subscription = bench.manager.acquire(key('a'));
    bench.sweep();
    assert_eq!(failed_with(&subscription).map(|failed| failed.0), Some("unsupported"));
}

#[test]
fn a_file_without_samples_and_a_failed_exit_are_decode_failures() {
    for text in [
        "fake-audio samples=0 fail=1",
        "fake-audio samples=0",
        "not audio at all",
    ] {
        let bench = bench();
        bench.store('a', text);
        let subscription = bench.manager.acquire(key('a'));
        bench.sweep();
        wait_for("the failure", || failed_with(&subscription).is_some());
        let (code, message) = failed_with(&subscription).expect("failure");
        assert_eq!(code, "decode_failed", "{text}");
        assert!(message.starts_with("ffmpeg cannot decode the audio"), "{message}");
    }
}

#[test]
fn the_failure_carries_the_last_lines_of_ffmpeg() {
    let bench = bench();
    bench.store('a', "fake-audio samples=0 fail=1");
    let subscription = bench.manager.acquire(key('a'));
    bench.sweep();
    wait_for("the failure", || failed_with(&subscription).is_some());
    let (_, message) = failed_with(&subscription).expect("failure");
    assert!(message.contains("Invalid data found"), "{message}");
}

fn beats(path: &Path) -> u64 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| text.parse().ok())
        .unwrap_or(0)
}

#[test]
fn closing_a_hung_decode_is_quick_and_leaves_no_process() {
    let bench = bench();
    bench.store('a', "fake-audio hang=1");
    let subscription = bench.manager.acquire(key('a'));
    bench.sweep();
    let alive = PathBuf::from(format!("{}.alive", bench.file('a').display()));
    wait_for("the process to run", || beats(&alive) > 0);
    drop(subscription);
    let started = Instant::now();
    bench.manager.sweep(Instant::now() + Duration::from_secs(11));
    assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
    let before = beats(&alive);
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(beats(&alive), before, "the process still runs");
}

#[test]
fn other_keys_go_to_the_inner_factory() {
    let bench = bench();
    let subscription = bench.manager.acquire(AudioKey::System);
    bench.sweep();
    assert_eq!(failed_with(&subscription).map(|failed| failed.0), Some("inner"));
    assert_eq!(*bench.inner.lock().expect("keys"), vec![AudioKey::System]);
    let file = bench.manager.acquire(key('a'));
    bench.sweep();
    assert_eq!(failed_with(&file).map(|failed| failed.0), Some("asset_missing"));
    assert_eq!(bench.inner.lock().expect("keys").len(), 1, "a file never reaches it");
}

#[test]
fn a_failed_decode_is_tried_again_later() {
    // A session that failed is closed and opened again, like a lost device.
    let bench = bench();
    bench.store('a', "fake-audio samples=0 fail=1");
    let subscription = bench.manager.acquire(key('a'));
    let base = Instant::now();
    bench.manager.sweep(base);
    wait_for("the failure", || failed_with(&subscription).is_some());
    assert_eq!(bench.decodes('a').len(), 1);
    // The sweep that sees the failure closes the session, the one after the delay opens it.
    bench.manager.sweep(base + Duration::from_secs(1));
    bench.manager.sweep(base + Duration::from_secs(4));
    wait_for("the second try", || bench.decodes('a').len() == 2);
}

/// A 44.1 kHz 16-bit mono WAV with a sine of amplitude `amplitude`.
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a test signal")]
fn wav(amplitude: f64, seconds: f64) -> Vec<u8> {
    let rate = 44_100_u32;
    let frames = (seconds * f64::from(rate)) as u32;
    let mut data = Vec::new();
    for frame in 0..frames {
        let phase = std::f64::consts::TAU * 1000.0 * f64::from(frame) / f64::from(rate);
        data.extend(((amplitude * phase.sin() * 32767.0).round() as i16).to_le_bytes());
    }
    let mut wav = Vec::new();
    wav.extend(b"RIFF");
    wav.extend((36 + data.len() as u32).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16_u32.to_le_bytes());
    wav.extend(1_u16.to_le_bytes());
    wav.extend(1_u16.to_le_bytes());
    wav.extend(rate.to_le_bytes());
    wav.extend((rate * 2).to_le_bytes());
    wav.extend(2_u16.to_le_bytes());
    wav.extend(16_u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend((data.len() as u32).to_le_bytes());
    wav.extend(data);
    wav
}

#[test]
fn a_mono_sine_keeps_its_level_through_the_real_ffmpeg() {
    let Some(ffmpeg) = bridge_encoder::locate(None) else {
        eprintln!("skipping: no ffmpeg");
        return;
    };
    let bench = bench_with(Some(ffmpeg));
    std::fs::write(bench.file('a'), wav(0.5, 1.0)).expect("wav");
    let subscription = live(&bench, 'a');
    let mut reader = subscription.live().take_reader().expect("reader");
    assert_eq!(reader.format().channels, 1, "mono stays mono");
    let mut samples = Vec::new();
    let mut out = vec![0.0; 4800];
    let started = Instant::now();
    while samples.len() < 24_000 {
        assert!(started.elapsed() < Duration::from_secs(10), "too slow");
        let frames = reader.read(&mut out);
        samples.extend_from_slice(&out[..frames]);
        std::thread::sleep(Duration::from_millis(5));
    }
    // Leave out the start of the decode and count whole cycles of 1 kHz.
    let body = &samples[4800..4800 + 19_200];
    let rms = (body.iter().map(|sample| f64::from(*sample).powi(2)).sum::<f64>()
        / f64::from(u32::try_from(body.len()).expect("samples")))
    .sqrt();
    let wanted = 0.5 / std::f64::consts::SQRT_2;
    let difference = 20.0 * (rms / wanted).log10();
    assert!(difference.abs() <= 0.1, "{difference} dB");
}

// --- Whole clips for the overlay sounds ---------------------------------------------------

fn clips(bench: &Bench) -> AudioClips {
    AudioClips::new(fake(), bench.dir.path().to_owned())
}

#[test]
fn a_clip_is_read_to_its_end() {
    let bench = bench();
    bench.store('a', "fake-audio channels=1 samples=4800 level=0.5");
    let clip = clips(&bench).load(&digest('a')).expect("clip");
    assert_eq!((clip.channels, clip.samples.len()), (1, 4_800));
    assert!(clip.samples.iter().all(|sample| (*sample - 0.5).abs() < 1e-6));
    // Not looped: the arguments say so.
    assert!(!bench.decodes('a')[0].contains("-stream_loop"));
    bench.store('b', "fake-audio channels=2 samples=1000");
    let clip = clips(&bench).load(&digest('b')).expect("clip");
    assert_eq!((clip.channels, clip.samples.len()), (2, 2_000));
}

#[test]
fn a_missing_file_and_a_digest_that_is_a_path_are_asset_missing() {
    let bench = bench();
    for name in [digest('a'), format!("../{}", digest('a')), String::new()] {
        let error = clips(&bench).load(&name).expect_err("no clip");
        assert_eq!(error.code, "asset_missing", "{name}");
    }
}

#[test]
fn a_clip_that_cannot_be_decoded_is_decode_failed_with_the_last_lines_of_ffmpeg() {
    let bench = bench();
    for text in [
        "fake-audio samples=0 fail=1",
        "fake-audio samples=0",
        "fake-audio samples=10 fail=1",
        "garbage",
    ] {
        bench.store('a', text);
        let error = clips(&bench).load(&digest('a')).expect_err("no clip");
        assert_eq!(error.code, "decode_failed", "{text}");
        assert!(
            error.message.starts_with("ffmpeg cannot decode the audio"),
            "{}",
            error.message
        );
    }
    bench.store('a', "fake-audio samples=0 fail=1");
    let error = clips(&bench).load(&digest('a')).expect_err("no clip");
    assert!(error.message.contains("Invalid data found"), "{}", error.message);
}

#[test]
fn a_clip_over_the_limit_is_decode_failed() {
    let bench = bench();
    // 2 000 000 frames of stereo is 16 MB; the limit is 1 MB.
    bench.store('a', "fake-audio channels=2 samples=2000000");
    let loader = clips(&bench).with_limits(1024 * 1024, Duration::from_secs(30));
    let started = Instant::now();
    let error = loader.load(&digest('a')).expect_err("no clip");
    assert_eq!(error.code, "decode_failed");
    assert!(error.message.contains("longer than"), "{}", error.message);
    assert!(started.elapsed() < Duration::from_secs(5));
    // A clip just under the limit loads.
    bench.store('b', "fake-audio channels=2 samples=100000");
    assert!(loader.load(&digest('b')).is_ok());
}

#[test]
fn a_decode_without_new_sound_is_ended_after_the_stall_time() {
    let bench = bench();
    bench.store('a', "fake-audio hang=1");
    let loader = clips(&bench).with_limits(1024 * 1024, Duration::from_millis(300));
    let started = Instant::now();
    let error = loader.load(&digest('a')).expect_err("no clip");
    assert_eq!(error.code, "decode_failed");
    assert!(started.elapsed() >= Duration::from_millis(300) && started.elapsed() < Duration::from_secs(3));
    let alive = PathBuf::from(format!("{}.alive", bench.file('a').display()));
    let before = beats(&alive);
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(beats(&alive), before, "the process is gone");
}

#[test]
fn cancel_ends_a_running_decode_and_every_later_one() {
    let bench = bench();
    bench.store('a', "fake-audio hang=1");
    bench.store('b', "fake-audio samples=480");
    let loader = Arc::new(clips(&bench));
    let running = {
        let loader = Arc::clone(&loader);
        let name = digest('a');
        std::thread::spawn(move || loader.load(&name))
    };
    let alive = PathBuf::from(format!("{}.alive", bench.file('a').display()));
    wait_for("the process to run", || beats(&alive) > 0);
    let started = Instant::now();
    loader.cancel();
    let error = running.join().expect("thread").expect_err("no clip");
    assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
    assert_eq!(error.code, "decode_failed");
    let before = beats(&alive);
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(beats(&alive), before, "the process is gone");
    assert_eq!(loader.load(&digest('b')).expect_err("cancelled").code, "decode_failed");
}

#[test]
#[expect(clippy::cast_precision_loss, reason = "a test signal")]
fn the_real_ffmpeg_decodes_a_whole_clip_at_the_level_of_the_file() {
    let Some(ffmpeg) = bridge_encoder::locate(None) else {
        eprintln!("skipping: no ffmpeg");
        return;
    };
    let bench = bench();
    std::fs::write(bench.file('a'), wav(0.5, 1.0)).expect("wav");
    let clip = AudioClips::new(ffmpeg, bench.dir.path().to_owned())
        .load(&digest('a'))
        .expect("clip");
    assert_eq!(clip.channels, 1);
    assert!(
        clip.samples.len().abs_diff(48_000) <= 48,
        "{} frames",
        clip.samples.len()
    );
    let body = &clip.samples[4_800..4_800 + 19_200];
    let rms = (body.iter().map(|sample| f64::from(*sample).powi(2)).sum::<f64>() / body.len() as f64).sqrt();
    let difference = 20.0 * (rms / (0.5 / std::f64::consts::SQRT_2)).log10();
    assert!(difference.abs() <= 0.1, "{difference} dB");
}
