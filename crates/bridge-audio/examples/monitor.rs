//! Checks the headphone monitor on the real output of this machine (stage 9, step H).
//!
//! `just monitor-win` runs it on Windows. It plays a 1 kHz tone through the real mixer and the
//! real WASAPI output, records what the output plays with a loopback of the same endpoint, and
//! measures the recording. It exits by itself, after the seconds it was given (default 60) and a
//! short test of a gap in the source.
//!
//! Safety, so that nobody has to wonder what it does on their machine:
//!
//! - No microphone session is opened. The only source is a fake that plays a sine, and the
//!   factory is `FakeAudioSessions`, so no real input can open whatever the document names.
//! - Nothing is written to disk. It prints counters and measurements of the tone at 1 kHz.
//! - The tone is -50 dBFS peak (amplitude 0.00316), a constant, not an argument. It plays on the
//!   default output of the system, in a stereo source, at the fader's unity gain.
//! - It does nothing after the run: the mixer, the output and the loopback are dropped, and the
//!   process ends. If it ever hangs, stop that process by its id.
//!
//! What it checks (pass criteria of step H, `docs/stage-9-audio.md`), ignoring the first 2 s:
//!
//! - the tone is within 3 dB of its expected level in every 100 ms window. The expected level is
//!   -50 dBFS plus the volume of the output and of this process's session on it, which are read
//!   and never set: a loopback sits after both (`bridge_platform::tone_check`),
//! - its frequency, from the slope of the phase of those windows, is 1000 ± 0.5 Hz,
//! - no window is 20 dB below the median, and no phase jump above 0.2 rad between windows,
//! - the monitor reports no underrun, overflow or dropped frame,
//! - the reserve is 15 to 25 ms after 30 s, and reserve + device buffer + one block is at most 80 ms,
//! - the program (`PcmBus`) is silent, because the channel only goes to the monitor,
//! - a 300 ms gap in the source silences the tone, and it is back within 500 ms.
//!
//! When the output or this application is muted, or the volume puts the tone below -110 dBFS, or the
//! volume changed during the run, the check ends with "cannot measure" and exit code 2: that is
//! neither a pass nor a failure of the monitor. Exit codes: 0 passed, 1 failed, 2 cannot measure.

#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::too_many_lines,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a diagnostic tool: it prints its findings, and its counts are small"
)]

use std::f64::consts::TAU;
use std::process::ExitCode;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use bridge_audio::{Mixer, MixerConfig, MonitorConfig, PcmBus};
use bridge_contract::{MonitorState, MonitorStatePayload, ProjectBlob, SceneId};
use bridge_platform::tone_check::{Expectation, Reading, expected_level, goertzel, level_matches, median, wrap};
use bridge_platform::{
    AudioFormat, AudioKey, AudioManager, AudioSink, FakeAudioSessions, FakeScript, FakeSignal, LoopbackSource,
    MediaClock, open_loopback, output_volume, system_audio_outputs,
};
use bridge_project::parse;
use bridge_session::{LoadedProject, ProgramView};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

/// Peak amplitude of the tone: -50 dBFS. A constant on purpose.
const AMPLITUDE: f32 = 0.003_162_277_7;
/// Frequency of the tone and of the analysis.
const TONE_HZ: f64 = 1000.0;
/// The source the document names. No device has this id, and the factory is a fake anyway.
const SOURCE: &str = "check-tone";
/// Seconds before the measurements start.
const SETTLE_S: f64 = 2.0;
/// The window of the analysis.
const WINDOW_S: f64 = 0.1;

type Failures = Vec<String>;

/// How a run ended.
enum Outcome {
    Pass,
    Fail,
    /// The volume setting hides the tone, so the run says nothing about the monitor.
    CannotMeasure(String),
}

/// A check, printed as PASS or FAIL.
fn check(failures: &mut Failures, name: &str, ok: bool, detail: &str) {
    println!("{} {name}: {detail}", if ok { "PASS" } else { "FAIL" });
    if !ok {
        failures.push(name.to_owned());
    }
}

/// The document of the check: Studio's mixer fixture with one global channel without effects,
/// that goes to the monitor only, fader and trim at 0, and the one source `check-tone`.
fn document() -> Result<ProgramView, String> {
    let mut doc: Value = serde_json::from_str(include_str!(
        "../../bridge-project/tests/fixtures/studio/audio-mixer.json"
    ))
    .map_err(|error| format!("fixture: {error}"))?;
    let project = &mut doc["project"];
    let source_id = project["sources"][0]["id"].clone();
    project["sources"] = json!([{ "id": source_id, "name": "Check tone", "type": "audio", "deviceId": SOURCE }]);
    let mixer = &mut project["audioMixer"];
    let mut channel = mixer["channels"][0].clone();
    for (key, value) in [
        ("sourceIds", json!([source_id])),
        ("effects", json!([])),
        ("filters", json!([])),
        ("global", json!(true)),
        ("monitoring", json!("monitor")),
        ("muted", json!(false)),
        ("solo", json!(false)),
        ("faderDb", json!(0)),
        ("trimDb", json!(0)),
        ("pan", json!(0)),
        ("syncOffsetMs", json!(0)),
    ] {
        channel[key] = value;
    }
    let channel_id = channel["id"].clone();
    mixer["channels"] = json!([channel]);
    mixer["master"]["effects"] = json!([]);
    mixer["overlay"]["effects"] = json!([]);
    mixer["overlay"]["solo"] = json!(false);
    project["settings"]["audio"]["monitorDeviceId"] = Value::Null;
    let scene = &mut project["scenes"][0];
    let elements = scene["elements"].as_array().cloned().unwrap_or_default();
    scene["elements"] = Value::Array(
        elements
            .into_iter()
            .filter(|element| element["channelId"] == channel_id)
            .collect(),
    );
    let Value::Object(map) = doc else {
        return Err("the fixture is not an object".to_owned());
    };
    let parsed = parse(&ProjectBlob(map)).map_err(|error| format!("parse: {error:?}"))?;
    let scene_id = parsed
        .project
        .scenes
        .first()
        .map(|scene| SceneId::from(scene.id.as_ref()));
    Ok(ProgramView {
        project: Some(Arc::new(LoadedProject {
            revision: 1,
            project: parsed.project,
            issues: parsed.issues,
        })),
        scene_id,
    })
}

/// Left channel of the loopback, cut into windows, and the arrival of its packets in buckets of
/// 20 ms of wall time for the gap test.
struct Recording {
    rate: f64,
    window_frames: usize,
    window: Vec<f32>,
    readings: Vec<Reading>,
    /// Energy that arrived in each 20 ms bucket since `started`, and its frames.
    buckets: Vec<(f64, usize)>,
    started: Instant,
    /// Whether windows are being collected.
    windows: bool,
}

impl Recording {
    fn new(rate: u32, started: Instant) -> Self {
        let window_frames = (f64::from(rate) * WINDOW_S).round() as usize;
        Self {
            rate: f64::from(rate),
            window_frames,
            window: Vec::with_capacity(window_frames),
            readings: Vec::new(),
            buckets: Vec::new(),
            started,
            windows: true,
        }
    }

    /// Frames of the loopback that just arrived: interleaved stereo.
    fn push(&mut self, stereo: &[f32]) {
        let bucket = (self.started.elapsed().as_secs_f64() / 0.02) as usize;
        if self.buckets.len() <= bucket {
            self.buckets.resize(bucket + 1, (0.0, 0));
        }
        for frame in stereo.as_chunks::<2>().0 {
            let sample = frame[0];
            self.buckets[bucket].0 += f64::from(sample) * f64::from(sample);
            self.buckets[bucket].1 += 1;
            if self.windows {
                self.window.push(sample);
                if self.window.len() == self.window_frames {
                    self.readings.push(goertzel(&self.window, self.rate, TONE_HZ));
                    self.window.clear();
                }
            }
        }
    }

    /// Peak level in dBFS of the tone in the 20 ms bucket at `seconds`, from the RMS.
    fn level_at(&self, seconds: f64) -> f64 {
        let bucket = (seconds / 0.02) as usize;
        match self.buckets.get(bucket) {
            Some((energy, frames)) if *frames > 0 => {
                let rms = (energy / *frames as f64).sqrt();
                20.0 * (rms * std::f64::consts::SQRT_2).max(1e-12).log10()
            }
            _ => -240.0,
        }
    }
}

/// Reads the loopback until `until` and feeds the recording and the program.
fn run_until(
    until: Instant,
    reader: &mut bridge_platform::AudioReader,
    recording: &mut Recording,
    program: &mut bridge_audio::PcmSubscription,
    program_peak: &mut f32,
    each: &mut dyn FnMut(&bridge_platform::AudioReader),
) {
    let mut block = vec![0.0_f32; 4096];
    let mut tick = vec![0.0_f32; 960];
    let mut next_program = Instant::now();
    while Instant::now() < until {
        loop {
            let frames = reader.read(&mut block);
            if frames == 0 {
                break;
            }
            recording.push(&block[..frames * 2]);
        }
        while next_program <= Instant::now() {
            program.read(&mut tick);
            *program_peak = tick.iter().fold(*program_peak, |peak, sample| peak.max(sample.abs()));
            next_program += Duration::from_millis(10);
        }
        each(reader);
        thread::sleep(Duration::from_millis(4));
    }
}

fn main() -> ExitCode {
    let seconds: u64 = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(60);
    match check_monitor(seconds.max(8)) {
        Ok(Outcome::Pass) => ExitCode::SUCCESS,
        Ok(Outcome::Fail) => ExitCode::FAILURE,
        Ok(Outcome::CannotMeasure(reason)) => {
            println!(
                "CANNOT MEASURE: {reason}. This says nothing about the monitor; run again with the output audible."
            );
            ExitCode::from(2)
        }
        Err(message) => {
            println!("FAIL setup: {message}");
            ExitCode::FAILURE
        }
    }
}

fn check_monitor(seconds: u64) -> Result<Outcome, String> {
    let mut failures = Failures::new();
    println!("monitor check: {seconds} s of a 1 kHz tone at -50 dBFS, then a gap of 300 ms");
    let view = document()?;
    let key = AudioKey::Input {
        endpoint: SOURCE.to_owned(),
    };
    let fake = FakeAudioSessions::real_time();
    fake.script(
        key.clone(),
        FakeScript {
            format: AudioFormat::new(48_000, 2).ok_or("format")?,
            signal: FakeSignal::Sine {
                hz: TONE_HZ,
                amplitude: AMPLITUDE,
            },
            ..FakeScript::default()
        },
    );
    let sessions = Arc::new(AudioManager::spawn(Box::new(fake.clone())).map_err(|error| format!("sessions: {error}"))?);
    let bus = PcmBus::new();
    let (view_tx, view_rx) = watch::channel(view);
    let (events_tx, mut events) = mpsc::unbounded_channel::<MonitorStatePayload>();
    let mixer = Mixer::spawn(MixerConfig {
        view: view_rx,
        live: watch::channel(bridge_session::LiveMix::default()).1,
        sessions,
        pcm: bus.clone(),
        record: None,
        events: None,
        test_tone: None,
        monitor: Some(MonitorConfig {
            outputs: system_audio_outputs(),
            devices: None,
            clients: Arc::new(|| 1),
            events: Some(events_tx),
        }),
        loopback: bridge_platform::LoopbackState::default(),
        voices: None,
        pages: bridge_platform::PageSound::default(),
        attended: None,
    })
    .map_err(|error| format!("mixer: {error}"))?;
    let stats = mixer.stats().monitor().ok_or("no monitor in the mixer")?;
    let mut program = bus
        .subscribe(2400, 480)
        .ok_or("the program bus has no room for a reader")?;

    // The monitor opens by itself, on the default output.
    let waiting = Instant::now();
    let mut endpoint = None;
    while endpoint.is_none() && waiting.elapsed() < Duration::from_secs(10) {
        while let Ok(event) = events.try_recv() {
            println!("monitor.state {:?} {:?} {:?}", event.state, event.code, event.message);
            if event.state == MonitorState::Playing {
                endpoint = event.device_id;
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
    let Some(endpoint) = endpoint else {
        println!("FAIL the monitor did not play within 10 s (state {:?})", stats.state());
        return Ok(Outcome::Fail);
    };
    println!("monitor plays on the endpoint {endpoint}");
    let endpoint_id = endpoint.clone();

    // What the output plays, read back.
    let (sink, live) = AudioSink::new();
    let _loopback = open_loopback(LoopbackSource::Endpoint(endpoint), sink).map_err(|error| error.message)?;
    let mut reader = live.take_reader().ok_or("no loopback ring")?;
    let format = reader.format();
    println!("loopback: {} Hz, {} channels", format.sample_rate, format.channels);
    if format.channels != 2 {
        return Err("the loopback is not stereo".to_owned());
    }
    let started = Instant::now();
    let mut recording = Recording::new(format.sample_rate, started);
    let mut program_peak = 0.0_f32;

    // The session of this process on the output exists once it has played. Read the volumes then,
    // and stop at once when they hide the tone.
    run_until(
        started + Duration::from_millis(1500),
        &mut reader,
        &mut recording,
        &mut program,
        &mut program_peak,
        &mut |_| (),
    );
    let pid = std::process::id();
    let volume = output_volume(&endpoint_id, pid).map_err(|error| error.message)?;
    println!("volume: {volume:?}");
    let expected = match expected_level(-50.0, &volume) {
        Expectation::Level(level) => level,
        Expectation::CannotMeasure(reason) => return Ok(Outcome::CannotMeasure(reason)),
    };
    println!("expected level: {expected:.2} dBFS (-50 dBFS plus the volumes), window ±3 dB");

    // The main run. The reserve is read at 30 s and the smoothed level on the way.
    let mut reserve_at_30 = None;
    let (mut reserve_low, mut reserve_high) = (f64::MAX, f64::MIN);
    let mut padding_high = 0.0_f64;
    // The first packet of a loopback says "discontinuity"; only later ones count.
    let mut discontinuities_at_settle = None;
    let mut each = |reader: &bridge_platform::AudioReader| {
        let elapsed = started.elapsed().as_secs_f64();
        if elapsed >= SETTLE_S {
            discontinuities_at_settle.get_or_insert(reader.discontinuities());
        }
        if elapsed >= 30.0 {
            let level = stats.buffer_ms();
            reserve_at_30.get_or_insert(level);
            reserve_low = reserve_low.min(level);
            reserve_high = reserve_high.max(level);
        }
        padding_high = padding_high.max(stats.padding_ms());
    };
    run_until(
        started + Duration::from_secs(seconds),
        &mut reader,
        &mut recording,
        &mut program,
        &mut program_peak,
        &mut each,
    );
    recording.windows = false;
    let reserve_at_30 = reserve_at_30.unwrap_or_else(|| stats.buffer_ms());

    let discontinuities = reader.discontinuities() - discontinuities_at_settle.unwrap_or(0);
    let loopback_dropped = reader.dropped_frames();
    let skip = (SETTLE_S / WINDOW_S) as usize;
    let readings: Vec<Reading> = recording.readings.iter().copied().skip(skip).collect();
    println!("{} windows of 100 ms after the first {SETTLE_S} s", readings.len());
    check(
        &mut failures,
        "windows",
        readings.len() >= 50,
        &format!("{}", readings.len()),
    );
    let levels: Vec<f64> = readings.iter().map(|reading| reading.db).collect();
    let lowest = levels.iter().copied().fold(f64::MAX, f64::min);
    let highest = levels.iter().copied().fold(f64::MIN, f64::max);
    check(
        &mut failures,
        "level in every window",
        level_matches(lowest, expected) && level_matches(highest, expected),
        &format!("windows from {lowest:.2} to {highest:.2} dBFS, expected {expected:.2} ± 3 dB"),
    );
    println!("level: median {:.2} dBFS", median(&levels));
    let middle = median(&levels);
    let gaps = levels.iter().filter(|level| **level < middle - 20.0).count();
    check(
        &mut failures,
        "gaps",
        gaps == 0,
        &format!("{gaps} windows 20 dB below the median"),
    );
    let steps: Vec<f64> = readings
        .windows(2)
        .map(|pair| wrap(pair[1].phase - pair[0].phase))
        .collect();
    let mean_step = steps.iter().sum::<f64>() / steps.len().max(1) as f64;
    let hz = TONE_HZ + mean_step / (TAU * WINDOW_S);
    check(
        &mut failures,
        "frequency",
        (hz - TONE_HZ).abs() <= 0.5,
        &format!("{hz:.4} Hz from the slope of the phase"),
    );
    let jumps = steps.iter().filter(|step| wrap(**step - mean_step).abs() > 0.2).count();
    let biggest = steps
        .iter()
        .map(|step| wrap(*step - mean_step).abs())
        .fold(0.0, f64::max);
    check(
        &mut failures,
        "phase jumps",
        jumps == 0,
        &format!("{jumps} above 0.2 rad, the biggest {biggest:.4} rad"),
    );
    check(
        &mut failures,
        "loopback ring",
        discontinuities == 0 && loopback_dropped == 0,
        &format!(
            "{discontinuities} discontinuities after the first {SETTLE_S} s, {loopback_dropped} frames dropped by the check itself"
        ),
    );
    check(
        &mut failures,
        "underruns, overflows, dropped frames",
        stats.underruns() == 0 && stats.overflows() == 0 && stats.dropped_frames() == 0,
        &format!(
            "{} underruns, {} overflows, {} dropped frames",
            stats.underruns(),
            stats.overflows(),
            stats.dropped_frames()
        ),
    );
    check(
        &mut failures,
        "reserve after 30 s",
        (15.0..=25.0).contains(&reserve_at_30),
        &if reserve_high >= reserve_low {
            format!(
                "{reserve_at_30:.2} ms (from {reserve_low:.2} to {reserve_high:.2} ms after 30 s), drift {:.1} ppm",
                stats.drift_ppm()
            )
        } else {
            format!(
                "{reserve_at_30:.2} ms at the end of a run shorter than 30 s, drift {:.1} ppm",
                stats.drift_ppm()
            )
        },
    );
    let delay = stats.buffer_ms() + padding_high + 10.0;
    check(
        &mut failures,
        "delay",
        delay <= 80.0,
        &format!(
            "{:.2} ms reserve + {padding_high:.2} ms device buffer + 10 ms block = {delay:.2} ms (to the device)",
            stats.buffer_ms()
        ),
    );
    check(
        &mut failures,
        "program",
        program_peak == 0.0,
        &format!(
            "peak {program_peak} on the PcmBus, {} blocks, {} frames of the bus were silence for lack of data",
            mixer.stats().blocks(),
            program.filled_frames()
        ),
    );
    check(
        &mut failures,
        "mixer",
        mixer.stats().late_blocks() == 0 && mixer.stats().panics() == 0,
        &format!(
            "{} late blocks, {} panics",
            mixer.stats().late_blocks(),
            mixer.stats().panics()
        ),
    );

    // A gap of 300 ms in the source: the tone must go and come back.
    let origin = MediaClock::now_ns();
    let gap_from = origin + 1_000_000_000;
    let gap_to = gap_from + 300_000_000;
    fake.gap(&key, gap_from, gap_to);
    let gap_started = Instant::now();
    recording.buckets.clear();
    recording.started = gap_started;
    run_until(
        gap_started + Duration::from_secs(4),
        &mut reader,
        &mut recording,
        &mut program,
        &mut program_peak,
        &mut |_| (),
    );
    // Wall time of the gap on the bucket clock: `gap_from` is one second after `origin`, which is
    // about when the gap started.
    let baseline = recording.level_at(0.5);
    let mut gone_at = None;
    let mut back_at = None;
    let mut seconds_at = 0.5;
    while seconds_at < 3.9 {
        let level = recording.level_at(seconds_at);
        if gone_at.is_none() && seconds_at > 0.9 && level < baseline - 20.0 {
            gone_at = Some(seconds_at);
        }
        if let (Some(gone), None) = (gone_at, back_at)
            && seconds_at > gone
            && level > baseline - 6.0
        {
            back_at = Some(seconds_at);
        }
        seconds_at += 0.02;
    }
    println!("gap: baseline {baseline:.2} dBFS");
    match (gone_at, back_at) {
        (Some(gone), Some(back)) => {
            let gap_end = 1.3;
            let after = back - gap_end;
            check(
                &mut failures,
                "the tone goes in a gap and returns within 500 ms",
                after <= 0.5,
                &format!(
                    "gone at {gone:.2} s, back at {back:.2} s on a gap of 1.00 to 1.30 s: {:.0} ms after its end",
                    after * 1000.0
                ),
            );
        }
        _ => check(
            &mut failures,
            "the tone goes in a gap and returns within 500 ms",
            false,
            &format!("gone at {gone_at:?}, back at {back_at:?}"),
        ),
    }
    check(
        &mut failures,
        "program after the gap",
        program_peak == 0.0,
        &format!("peak {program_peak}"),
    );
    println!(
        "final: state {:?}, {} underruns, {} overflows, {} dropped frames",
        stats.state(),
        stats.underruns(),
        stats.overflows(),
        stats.dropped_frames()
    );
    drop(view_tx);
    drop(mixer);
    let after = output_volume(&endpoint_id, pid).map_err(|error| error.message)?;
    let moved = match expected_level(-50.0, &after) {
        Expectation::Level(level) => (level - expected).abs() > 0.5,
        Expectation::CannotMeasure(_) => true,
    };
    if moved {
        println!("volume at the end: {after:?}");
        return Ok(Outcome::CannotMeasure(
            "the volume or mute changed during the run".to_owned(),
        ));
    }
    if failures.is_empty() {
        println!("monitor check: all criteria passed");
        Ok(Outcome::Pass)
    } else {
        println!("monitor check: FAILED {failures:?}");
        Ok(Outcome::Fail)
    }
}
