//! Audio against a real PipeWire. Ignored by default: run them with `just pw-test`, which starts
//! a private daemon and session manager (`tools/pw-test-env.sh`). They make their own virtual
//! devices and refuse to run against the desktop's daemon.
//!
//! Programs that play are started detached, so that they are not children of the test: a child
//! counts as part of Bridge.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::f64::consts::TAU;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use bridge_contract::DeviceKind;
use bridge_contract::source_error_code::DEVICE_LOST;
use pretty_assertions::assert_eq;

use super::super::audio_list::AudioList;
use super::super::audio_render;
use super::*;
use crate::audio_live::{AudioLive, AudioReader};
use crate::{AudioKey, AudioManager, AudioOutput, AudioSessionFactory, FeedBuilder, OutputFeed, OutputTarget};

const AMPLITUDE: f64 = 0.25;

fn private_daemon() {
    assert!(
        std::env::var_os("BRIDGE_PIPEWIRE_PRIVATE").is_some(),
        "run these tests with `just pw-test`: they need a private PipeWire"
    );
}

fn run_tool(program: &str, args: &[&str]) -> String {
    let output = Command::new(program).args(args).output().expect(program);
    assert!(
        output.status.success(),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "no {what} within 5 s");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The ids of the connections this process has to the daemon, seen over a further one.
fn own_clients() -> Vec<u32> {
    let connection = Connection::open(false).unwrap();
    let graph = connection.graph.borrow();
    let mut ids: Vec<u32> = graph
        .clients
        .iter()
        .filter(|(_, pid)| **pid == std::process::id())
        .map(|(id, _)| *id)
        .collect();
    ids.sort_unstable();
    // The newest is the one that looks.
    ids.pop();
    ids
}

/// A virtual device, removed when dropped.
struct Device(String);

impl Device {
    fn new(prefix: &str, class: &str, positions: &str) -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "{prefix}-{}-{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        );
        let props = format!(
            "{{ factory.name=support.null-audio-sink node.name={name} node.description=\"Test {name}\" \
             media.class={class} object.linger=true audio.position=[{positions}] }}"
        );
        run_tool("pw-cli", &["create-node", "adapter", &props]);
        let device = Self(name);
        wait_until("ports of the new device", || {
            Connection::open(false).is_ok_and(|connection| {
                let graph = connection.graph.borrow();
                let id = graph.nodes.iter().find(|(_, node)| node.name == device.0);
                id.is_some_and(|(id, _)| !graph.ports_of(*id, true).is_empty())
            })
        });
        device
    }

    fn sink() -> Self {
        Self::new("test-sink", SINK, "FL FR")
    }

    fn microphone() -> Self {
        Self::new("test-mic", VIRTUAL_SOURCE, "FL FR")
    }

    fn destroy(&self) {
        let _ = Command::new("pw-cli").args(["destroy", &self.0]).output();
    }

    /// Makes this device the default of `kind` (`sink` or `source`).
    fn make_default(&self, kind: &str) {
        let value = format!("{{ \"name\": \"{}\" }}", self.0);
        let key = format!("default.configured.audio.{kind}");
        run_tool("pw-metadata", &["0", &key, &value, "Spa:String:JSON"]);
        wait_until("the new default", || {
            Connection::open(false).is_ok_and(|connection| {
                let graph = connection.graph.borrow();
                let now = if kind == "sink" {
                    &graph.default_sink
                } else {
                    &graph.default_source
                };
                now.as_deref() == Some(self.0.as_str())
            })
        });
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        self.destroy();
    }
}

/// A WAV file of a sine, 16-bit at 48 kHz.
fn tone_file(dir: &Path, hz: f64, seconds: u32) -> PathBuf {
    let frames = 48_000 * seconds;
    let data = frames * 4;
    let mut bytes = Vec::with_capacity(data as usize + 44);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    for value in [16_u32, 0x0002_0001, 48_000, 192_000, 0x0010_0004] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data.to_le_bytes());
    for frame in 0..frames {
        #[expect(clippy::cast_possible_truncation, reason = "below full scale")]
        let sample = (AMPLITUDE * 32_767.0 * (TAU * hz * f64::from(frame) / 48_000.0).sin()) as i16;
        bytes.extend_from_slice(&sample.to_le_bytes());
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    let path = dir.join(format!("tone-{hz}.wav"));
    std::fs::write(&path, bytes).unwrap();
    path
}

/// A program that plays and is not a child of this one. Stopped when dropped.
struct Player(String);

impl Player {
    /// Plays `file` into the sink `target`, or with `0` nowhere until something links it.
    fn new(target: &str, file: &Path) -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "test-player-{}-{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        );
        let status = Command::new("setsid")
            .args(["-f", "timeout", "20", "pw-play", "--target", target, "-P"])
            .arg(format!("{{ node.name={name} }}"))
            .arg(file)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("setsid");
        assert!(status.success());
        Self(name)
    }

    /// Plays `file` into the input `channel` of a virtual microphone, linked by hand.
    fn into_microphone(microphone: &Device, channel: &str, file: &Path) -> Self {
        let player = Self::new("0", file);
        let from = format!("{}:output_FL", player.0);
        let to = format!("{}:input_{channel}", microphone.0);
        wait_until("the link of the player", || {
            Command::new("pw-link")
                .args([&from, &to])
                .output()
                .is_ok_and(|output| output.status.success())
        });
        player
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = Command::new("pkill").args(["-f", &self.0]).status();
    }
}

/// Plays `file` into `target` from a child of this process, killed when dropped.
struct ChildPlayer(Child);

impl ChildPlayer {
    fn new(target: &str, file: &Path) -> Self {
        let child = Command::new("pw-play")
            .args(["--target", target])
            .arg(file)
            .spawn()
            .expect("pw-play");
        Self(child)
    }
}

impl Drop for ChildPlayer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Reads what a session delivers for `length`.
fn record(reader: &mut AudioReader, length: Duration) -> Vec<f32> {
    let channels = usize::from(reader.format().channels);
    let mut samples = Vec::new();
    let mut block = vec![0.0; 4800 * channels];
    let deadline = Instant::now() + length;
    while Instant::now() < deadline {
        let frames = reader.read(&mut block);
        samples.extend_from_slice(&block[..frames * channels]);
        std::thread::sleep(Duration::from_millis(10));
    }
    samples
}

/// The amplitude of the sine of `hz` in the first channel of `samples`.
fn level(samples: &[f32], channels: usize, hz: f64) -> f64 {
    // Windows of 100 ms, the loudest one: the tone need not fill the recording.
    let mono: Vec<f64> = samples
        .chunks_exact(channels)
        .map(|frame| f64::from(frame[0]))
        .collect();
    mono.as_chunks::<4800>()
        .0
        .iter()
        .map(|window| {
            let (mut real, mut imaginary) = (0.0, 0.0);
            for (index, sample) in (0_u32..).zip(window) {
                let angle = TAU * hz * f64::from(index) / 48_000.0;
                real += sample * angle.cos();
                imaginary += sample * angle.sin();
            }
            2.0 * f64::hypot(real, imaginary) / 4800.0
        })
        .fold(0.0, f64::max)
}

#[track_caller]
fn assert_heard(samples: &[f32], channels: usize, hz: f64) {
    let found = level(samples, channels, hz);
    assert!(
        (found - AMPLITUDE).abs() < 0.03,
        "{hz} Hz at {found}, {} samples",
        samples.len()
    );
}

#[track_caller]
fn assert_not_heard(samples: &[f32], channels: usize, hz: f64) {
    let found = level(samples, channels, hz);
    assert!(found < 0.01, "{hz} Hz at {found}");
}

fn reader(live: &AudioLive) -> AudioReader {
    live.take_reader().expect("a reader")
}

fn quick_drop<T>(value: T) {
    let started = Instant::now();
    drop(value);
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "{:?}",
        started.elapsed()
    );
}

fn lost(live: &AudioLive) {
    wait_until(
        "device_lost",
        || matches!(&*live.status.borrow(), LiveStatus::Failed(error) if error.code == DEVICE_LOST),
    );
}

fn open_error(result: Result<Box<dyn AudioSession>, LiveError>) -> LiveError {
    result.err().expect("opened")
}

/// A sine of `hz` that counts its calls.
struct Tone {
    hz: f64,
    frame: u64,
}

impl OutputFeed for Tone {
    fn fill(&mut self, out: &mut [f32], _now_ns: u64) {
        for pair in out.as_chunks_mut::<2>().0 {
            #[expect(clippy::cast_precision_loss, reason = "a few seconds of frames")]
            let phase = TAU * self.hz * self.frame as f64 / 48_000.0;
            #[expect(clippy::cast_possible_truncation, reason = "below full scale")]
            let sample = (AMPLITUDE * phase.sin()) as f32;
            pair.fill(sample);
            self.frame += 1;
        }
    }
}

fn monitor(target: &OutputTarget, hz: f64) -> Result<Box<dyn AudioOutput>, LiveError> {
    let feed: FeedBuilder = Box::new(move |rate| {
        assert_eq!(rate, 48_000);
        Ok(Box::new(Tone { hz, frame: 0 }))
    });
    audio_render::open(target, feed)
}

#[test]
#[ignore = "needs a private PipeWire: just pw-test"]
fn pw_the_list_has_the_devices_and_their_defaults_but_nothing_of_bridge() {
    private_daemon();
    let (sink, microphone, other) = (Device::sink(), Device::microphone(), Device::sink());
    sink.make_default("sink");
    microphone.make_default("source");
    assert!(supported());
    let _output = monitor(&OutputTarget::Default, 440.0).unwrap();
    let _system = open_system(AudioSink::new().0, &LoopbackState::default()).unwrap();
    let _input = open_input(&microphone.0, AudioSink::new().0).unwrap();

    let mut list = AudioList::default();
    list.list().unwrap();
    let clients = own_clients();
    for _ in 0..3 {
        list.list().unwrap();
    }
    assert_eq!(own_clients(), clients, "the list keeps one connection");
    let started = Instant::now();
    let devices = list.list().unwrap();
    assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
    let mut found: Vec<_> = devices
        .iter()
        .map(|device| (device.id.0.clone(), device.kind, device.is_default))
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));
    let mut expected = vec![
        (microphone.0.clone(), DeviceKind::AudioInput, true),
        (sink.0.clone(), DeviceKind::AudioOutput, true),
        (other.0.clone(), DeviceKind::AudioOutput, false),
    ];
    expected.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(found, expected);
    let name = devices
        .iter()
        .find(|device| device.id.0 == sink.0)
        .unwrap()
        .name
        .clone();
    assert_eq!(name, format!("Test {}", sink.0));

    other.destroy();
    wait_until("the removed device to leave the list", || {
        list.list().unwrap().len() == 2
    });
}

#[test]
#[ignore = "needs a private PipeWire: just pw-test"]
fn pw_a_tone_in_the_microphone_arrives_with_its_pitch_level_and_time() {
    private_daemon();
    let dir = tempfile::tempdir().unwrap();
    let microphone = Device::microphone();
    let (sink, live) = AudioSink::new();
    let session = open_input(&microphone.0, sink).unwrap();
    assert_eq!(*live.format.borrow(), AudioFormat::new(48_000, 2));
    let mut reader = reader(&live);
    let _player = Player::into_microphone(&microphone, "FL", &tone_file(dir.path(), 1000.0, 4));
    let samples = record(&mut reader, Duration::from_millis(1500));
    assert_heard(&samples, 2, 1000.0);
    assert_eq!(*live.status.borrow(), LiveStatus::Live);
    // The microphone delivers all the time, sound or not.
    assert!(samples.len() / 2 > 48_000, "{}", samples.len());
    let end = reader.last_packet_end_ns().expect("a time");
    let now = MediaClock::now_ns();
    assert!(end <= now && now - end < 200_000_000, "packet ends {end}, now {now}");
    assert_eq!(reader.dropped_frames(), 0);
    quick_drop(session);
    assert!(reader.is_abandoned());
}

#[test]
#[ignore = "needs a private PipeWire: just pw-test"]
fn pw_a_microphone_keeps_its_first_two_channels() {
    private_daemon();
    for (positions, channels) in [("MONO", 1), ("FL FR FC LFE", 2), ("AUX0 AUX1 AUX2 AUX3", 2)] {
        let dir = tempfile::tempdir().unwrap();
        let microphone = Device::new("test-mic", VIRTUAL_SOURCE, positions);
        let (sink, live) = AudioSink::new();
        let _session = open_input(&microphone.0, sink).unwrap();
        assert_eq!(*live.format.borrow(), AudioFormat::new(48_000, channels), "{positions}");
        let mut reader = reader(&live);
        // Into the first input only, by hand: no mixing on the way in.
        let first = positions.split(' ').next().unwrap();
        let _player = Player::into_microphone(&microphone, first, &tone_file(dir.path(), 1000.0, 4));
        let samples = record(&mut reader, Duration::from_millis(1000));
        assert_heard(&samples, usize::from(channels), 1000.0);
    }
}

#[test]
#[ignore = "needs a private PipeWire: just pw-test"]
fn pw_a_missing_microphone_is_lost_and_no_other_is_taken() {
    private_daemon();
    let microphone = Device::microphone();
    microphone.make_default("source");
    let sink = Device::sink();
    for endpoint in ["no-such-node", sink.0.as_str()] {
        let started = Instant::now();
        let error = open_error(open_input(endpoint, AudioSink::new().0));
        assert_eq!(error.code, DEVICE_LOST, "{}", error.message);
        assert!(started.elapsed() < Duration::from_secs(1));
    }
    let error = monitor(&OutputTarget::Endpoint(microphone.0.clone()), 440.0)
        .err()
        .expect("opened");
    assert_eq!(error.code, DEVICE_LOST, "{}", error.message);
}

#[test]
#[ignore = "needs a private PipeWire: just pw-test"]
fn pw_a_removed_microphone_is_lost_and_nothing_else_arrives() {
    private_daemon();
    let dir = tempfile::tempdir().unwrap();
    let other = Device::microphone();
    other.make_default("source");
    let _player = Player::into_microphone(&other, "FL", &tone_file(dir.path(), 3000.0, 6));
    let microphone = Device::microphone();
    let (sink, live) = AudioSink::new();
    let session = open_input(&microphone.0, sink).unwrap();
    let mut reader = reader(&live);
    let before = record(&mut reader, Duration::from_millis(500));
    assert_not_heard(&before, 2, 3000.0);
    microphone.destroy();
    let after = record(&mut reader, Duration::from_millis(1500));
    assert_not_heard(&after, 2, 3000.0);
    lost(&live);
    quick_drop(session);
}

#[test]
#[ignore = "needs a private PipeWire: just pw-test"]
fn pw_system_audio_has_other_programs_and_nothing_of_bridge() {
    private_daemon();
    let dir = tempfile::tempdir().unwrap();
    let speakers = Device::sink();
    speakers.make_default("sink");
    let state = LoopbackState::default();
    let (sink, live) = AudioSink::new();
    let session = open_system(sink, &state).unwrap();
    assert_eq!(state.endpoint(), None, "no fallback");
    assert_eq!(*live.status.borrow(), LiveStatus::Live, "silence is not a failure");
    let mut reader = reader(&live);

    // Bridge's monitor, on a connection and a thread of its own, and a child of Bridge play; a
    // program that starts later does too.
    let output = monitor(&OutputTarget::Default, 3000.0).unwrap();
    let _child = ChildPlayer::new(&speakers.0, &tone_file(dir.path(), 5000.0, 8));
    let silence = record(&mut reader, Duration::from_millis(500));
    assert_not_heard(&silence, 2, 3000.0);
    assert_not_heard(&silence, 2, 5000.0);
    let _player = Player::new(&speakers.0, &tone_file(dir.path(), 1000.0, 4));
    let samples = record(&mut reader, Duration::from_millis(1500));
    assert_heard(&samples, 2, 1000.0);
    assert_not_heard(&samples, 2, 3000.0);
    assert_not_heard(&samples, 2, 5000.0);
    let end = reader.last_packet_end_ns().expect("a time");
    assert!(MediaClock::now_ns() - end < 200_000_000);

    // All three did reach the speakers.
    let (sink, loopback) = AudioSink::new();
    let _loopback = open_loopback(LoopbackSource::Endpoint(speakers.0.clone()), sink).unwrap();
    let mut heard = self::reader(&loopback);
    let speakers_play = record(&mut heard, Duration::from_millis(1000));
    // Present is enough here: a busy machine drops quanta, which lowers the level of a window.
    for hz in [3000.0, 5000.0] {
        let found = level(&speakers_play, 2, hz);
        assert!(found > 0.1, "{hz} Hz at {found}");
    }

    quick_drop(output);
    quick_drop(session);
    assert!(reader.is_abandoned());
}

#[test]
#[ignore = "needs a private PipeWire: just pw-test"]
fn pw_a_process_tree_is_captured_alone() {
    private_daemon();
    let dir = tempfile::tempdir().unwrap();
    let speakers = Device::sink();
    let child = ChildPlayer::new(&speakers.0, &tone_file(dir.path(), 5000.0, 8));
    let _player = Player::new(&speakers.0, &tone_file(dir.path(), 1000.0, 4));
    let (sink, live) = AudioSink::new();
    let tree = LoopbackSource::ProcessTree {
        pid: child.0.id(),
        exclude: false,
    };
    let _session = open_loopback(tree, sink).unwrap();
    let mut reader = reader(&live);
    let samples = record(&mut reader, Duration::from_millis(1200));
    assert_heard(&samples, 2, 5000.0);
    assert_not_heard(&samples, 2, 1000.0);
}

#[test]
#[ignore = "needs a private PipeWire: just pw-test"]
fn pw_refused_links_fall_back_on_the_default_sink_and_follow_it() {
    private_daemon();
    let dir = tempfile::tempdir().unwrap();
    let first = Device::sink();
    first.make_default("sink");
    // Its own process under nextest, so the flag does not reach other tests.
    LINKS_REFUSED.store(true, Ordering::Relaxed);
    let state = LoopbackState::default();
    let (sink, live) = AudioSink::new();
    let session = open_system(sink, &state).unwrap();
    assert_eq!(state.endpoint(), Some(first.0.clone()));
    let mut reader = reader(&live);
    // The fallback hears the monitor too, which is why the state says where it listens.
    let _output = monitor(&OutputTarget::Default, 3000.0).unwrap();
    let samples = record(&mut reader, Duration::from_millis(700));
    assert_heard(&samples, 2, 3000.0);

    let second = Device::sink();
    second.make_default("sink");
    wait_until("the fallback to follow", || state.endpoint() == Some(second.0.clone()));
    std::thread::sleep(Duration::from_millis(500));
    reader.skip(reader.available_frames());
    let _player = Player::new(&second.0, &tone_file(dir.path(), 1000.0, 4));
    let samples = record(&mut reader, Duration::from_millis(1500));
    assert_heard(&samples, 2, 1000.0);
    quick_drop(session);
    assert_eq!(state.endpoint(), None);
    LINKS_REFUSED.store(false, Ordering::Relaxed);
}

#[test]
#[ignore = "needs a private PipeWire: just pw-test"]
fn pw_the_monitor_plays_on_its_endpoint_and_reports_when_it_is_gone() {
    private_daemon();
    let default = Device::sink();
    default.make_default("sink");
    let chosen = Device::sink();
    let (sink, live) = AudioSink::new();
    let _capture = open_loopback(LoopbackSource::Endpoint(chosen.0.clone()), sink).unwrap();
    let mut reader = reader(&live);
    let output = monitor(&OutputTarget::Endpoint(chosen.0.clone()), 3000.0).unwrap();
    assert_eq!(output.endpoint(), chosen.0);
    assert_eq!(output.status(), LiveStatus::Live);
    let samples = record(&mut reader, Duration::from_millis(700));
    assert_heard(&samples, 2, 3000.0);
    assert!(
        output.padding_ms() > 1.0 && output.padding_ms() < 200.0,
        "{}",
        output.padding_ms()
    );
    chosen.destroy();
    wait_until(
        "the output to fail",
        || matches!(output.status(), LiveStatus::Failed(error) if error.code == DEVICE_LOST),
    );
    quick_drop(output);
    let error = monitor(&OutputTarget::Endpoint(chosen.0.clone()), 3000.0)
        .err()
        .expect("opened");
    assert_eq!(error.code, DEVICE_LOST, "{}", error.message);
}

#[test]
#[ignore = "needs a private PipeWire: just pw-test"]
fn pw_the_default_monitor_follows_the_default_output() {
    private_daemon();
    let first = Device::sink();
    first.make_default("sink");
    let output = monitor(&OutputTarget::Default, 3000.0).unwrap();
    assert_eq!(output.endpoint(), first.0);
    let second = Device::sink();
    second.make_default("sink");
    let (sink, live) = AudioSink::new();
    let _capture = open_loopback(LoopbackSource::Endpoint(second.0.clone()), sink).unwrap();
    let mut reader = reader(&live);
    std::thread::sleep(Duration::from_millis(500));
    reader.skip(reader.available_frames());
    let samples = record(&mut reader, Duration::from_millis(700));
    assert_heard(&samples, 2, 3000.0);
    assert_eq!(output.status(), LiveStatus::Live);
    quick_drop(output);
}

/// Its own daemon, which the test can stop and start. The library finds it through the
/// environment, set before anything connects.
struct OwnDaemon {
    processes: Vec<Child>,
}

impl OwnDaemon {
    fn start() -> Self {
        let spawn = |program: &str| {
            Command::new(program)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect(program)
        };
        let daemon = spawn("pipewire");
        let socket = PathBuf::from(std::env::var_os("PIPEWIRE_RUNTIME_DIR").unwrap()).join("pipewire-0");
        wait_until("the daemon", || socket.exists());
        let manager = spawn("wireplumber");
        wait_until("the session manager", || {
            Connection::open(false).is_ok_and(|connection| {
                std::thread::sleep(Duration::from_millis(100));
                connection.sync(Duration::from_secs(1)) && connection.graph.borrow().link_factory
            })
        });
        // Its metadata is the last thing it makes.
        wait_until("the default metadata", || {
            run_tool("pw-metadata", &["-l"]).contains("\"default\"")
        });
        Self {
            processes: vec![manager, daemon],
        }
    }
}

impl Drop for OwnDaemon {
    fn drop(&mut self) {
        for process in &mut self.processes {
            let _ = process.kill();
            let _ = process.wait();
        }
    }
}

/// Points this process at an empty runtime folder of its own.
#[expect(unsafe_code, reason = "sets the environment before the library reads it")]
fn own_runtime() -> tempfile::TempDir {
    private_daemon();
    let dir = tempfile::tempdir().unwrap();
    // SAFETY: the test runs alone in its process (nextest) and has started no thread yet.
    unsafe {
        std::env::set_var("PIPEWIRE_RUNTIME_DIR", dir.path());
        std::env::set_var("XDG_RUNTIME_DIR", dir.path());
    }
    dir
}

#[test]
#[ignore = "needs a private PipeWire: just pw-test"]
fn pw_without_a_daemon_nothing_is_supported() {
    let _runtime = own_runtime();
    let started = Instant::now();
    assert!(!supported());
    assert!(started.elapsed() < Duration::from_secs(3));
    assert_eq!(AudioList::default().list().unwrap(), Vec::new());
    let error = open_error(open_input("mic", AudioSink::new().0));
    assert_eq!(error.code, DEVICE_LOST, "{}", error.message);
}

/// Rust allocations on threads that have filled a feed, the data thread of PipeWire, after
/// their first fill. That covers the rest of each process callback, not only the feed.
static DATA_THREAD_ALLOCATIONS: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static ON_DATA_THREAD: Cell<bool> = const { Cell::new(false) };
}

struct Counting;

// SAFETY: every call goes to the system allocator unchanged; counting allocates nothing.
#[expect(unsafe_code, reason = "a test allocator that counts")]
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if ON_DATA_THREAD.try_with(Cell::get).unwrap_or(false) {
            DATA_THREAD_ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: the caller's contract is passed on.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract is passed on.
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Marks its thread and remembers its name.
struct Watched(Arc<Mutex<String>>, bool);

impl OutputFeed for Watched {
    fn fill(&mut self, out: &mut [f32], _now_ns: u64) {
        out.fill(0.0);
        if !self.1 {
            self.1 = true;
            // The thread is PipeWire's, so only the kernel knows its name.
            *self.0.lock().unwrap() = std::fs::read_to_string("/proc/thread-self/comm").unwrap_or_default();
            ON_DATA_THREAD.set(true);
        }
    }
}

#[test]
#[ignore = "needs a private PipeWire: just pw-test"]
fn pw_the_feed_runs_on_the_data_thread_which_allocates_nothing() {
    private_daemon();
    let speakers = Device::sink();
    speakers.make_default("sink");
    let thread = Arc::new(Mutex::new(String::new()));
    let name = Arc::clone(&thread);
    let output = audio_render::open(
        &OutputTarget::Default,
        Box::new(move |_| Ok(Box::new(Watched(name, false)))),
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(700));
    quick_drop(output);
    let thread = thread.lock().unwrap().clone();
    assert!(thread.contains("data-loop"), "filled on `{thread}`");
    assert_eq!(DATA_THREAD_ALLOCATIONS.load(Ordering::Relaxed), 0);
}

struct Sessions;

impl AudioSessionFactory for Sessions {
    fn open(&self, key: &AudioKey, sink: AudioSink) -> Result<Box<dyn AudioSession>, LiveError> {
        match key {
            AudioKey::Input { endpoint } => open_input(endpoint, sink),
            _ => open_system(sink, &LoopbackState::default()),
        }
    }
}

#[test]
#[ignore = "needs a private PipeWire: just pw-test"]
fn pw_a_restarted_daemon_ends_the_sessions_and_the_manager_brings_them_back() {
    let _runtime = own_runtime();
    let daemon = OwnDaemon::start();
    let microphone = Device::microphone();
    let speakers = Device::sink();
    speakers.make_default("sink");
    assert!(supported());
    let mut list = AudioList::default();
    assert_eq!(list.list().unwrap().len(), 2);

    let manager = AudioManager::manual(Box::new(Sessions), Duration::from_secs(10), Duration::from_millis(100));
    let input = manager.acquire(AudioKey::Input {
        endpoint: microphone.0.clone(),
    });
    let system = manager.acquire(AudioKey::System);
    let output = monitor(&OutputTarget::Default, 440.0).unwrap();
    manager.sweep(Instant::now());
    wait_until("live sessions", || {
        [&input, &system]
            .iter()
            .all(|session| *session.live().status.borrow() == LiveStatus::Live)
    });

    drop(daemon);
    lost(input.live());
    lost(system.live());
    wait_until("the output to fail", || {
        matches!(output.status(), LiveStatus::Failed(_))
    });
    quick_drop(output);
    assert!(list.list().is_err(), "the previous list stays");

    let _daemon = OwnDaemon::start();
    // The same name, as hardware has after a restart.
    let props = format!(
        "{{ factory.name=support.null-audio-sink node.name={} media.class={VIRTUAL_SOURCE} \
         object.linger=true audio.position=[FL FR] }}",
        microphone.0
    );
    run_tool("pw-cli", &["create-node", "adapter", &props]);
    wait_until("the sessions to come back", || {
        manager.sweep(Instant::now());
        [&input, &system]
            .iter()
            .all(|session| *session.live().status.borrow() == LiveStatus::Live)
    });
    assert!(list.list().is_ok());
}
