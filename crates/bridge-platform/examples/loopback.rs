//! Checks system audio capture on the real machine (stage 9, step I).
//!
//! `just loopback-win` runs it on Windows. It plays a 1 kHz tone on the default output and reads
//! it back three ways, then stops the tone and watches the sessions in silence. It exits by
//! itself, after about 55 s.
//!
//! Safety, so that nobody has to wonder what it does on their machine:
//!
//! - No microphone is opened. Nothing but render endpoints and loopbacks of this process and of
//!   the machine's output is used.
//! - Nothing is written to disk. It prints counters, the volumes it read, and measurements of the
//!   tone at 1 kHz. It never prints or keeps what else the machine plays.
//! - The tone is -50 dBFS peak (amplitude 0.00316), a constant, not an argument, on the default
//!   output, and it stops after the third run.
//! - Volumes and mutes are read, never set.
//!
//! What it checks (pass criteria of step I, `docs/stage-9-audio.md`), ignoring the first second
//! of each run:
//!
//! | Capture | Pass |
//! | --- | --- |
//! | process loopback, this process only (`ProcessTree`, `exclude: false`), 10 s | the tone is within 3 dB of -50 dBFS, or of that level after the volumes (printed which) |
//! | process loopback, all but this process (`exclude: true`), 10 s | 1 kHz at least 30 dB below the include run |
//! | loopback of the default output, 10 s | the tone is within 3 dB of -50 dBFS plus the volume of the output and of this application |
//! | tone stopped, 5 s, process loopback and endpoint loopback | the session stays `Live` |
//!
//! The include run proves that a silent exclude run is not just a dead capture. It prints the
//! format of each capture and the packets per second in silence.
//!
//! When the output or this application is muted, the volume puts the tone below -110 dBFS, or the
//! volume changed during the run, it ends with "cannot measure" and exit code 2, which is neither
//! a pass nor a failure. Exit codes: 0 passed, 1 failed, 2 cannot measure.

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
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use bridge_platform::tone_check::{
    Expectation, exclusion_works, expected_level, goertzel, level_matches, level_reference, median,
};
use bridge_platform::{
    AudioSink, LiveStatus, LoopbackSource, OutputFeed, OutputTarget, open_loopback, output_volume, system_audio_outputs,
};

/// The tone: 1 kHz at -50 dBFS peak. A constant on purpose.
const AMPLITUDE: f32 = 0.003_162_277_7;
const TONE_DB: f64 = -50.0;
const TONE_HZ: f64 = 1000.0;
/// Seconds of a run with the tone, and of one in silence.
const TONE_RUN_S: u64 = 10;
const SILENT_RUN_S: u64 = 5;
/// Seconds of a run that are not measured.
const SETTLE_S: f64 = 1.0;
const WINDOW_S: f64 = 0.1;

/// Plays the tone while `on`, silence otherwise.
struct ToneFeed {
    phase: f64,
    step: f64,
    on: Arc<AtomicBool>,
}

impl OutputFeed for ToneFeed {
    fn fill(&mut self, out: &mut [f32], _now_ns: u64) {
        let on = self.on.load(Ordering::Relaxed);
        for frame in out.as_chunks_mut::<2>().0 {
            let sample = if on {
                (f64::from(AMPLITUDE) * self.phase.sin()) as f32
            } else {
                0.0
            };
            frame.fill(sample);
            self.phase = (self.phase + self.step) % TAU;
        }
    }
}

enum Outcome {
    Pass,
    Fail,
    CannotMeasure(String),
}

/// What one loopback run saw.
struct Run {
    format: String,
    /// The tone's level in every 100 ms window after the settling time.
    levels: Vec<f64>,
    /// Packets (changes of the end of the newest packet) per second.
    packets_per_s: f64,
    /// Whether the session never reported anything but `Live` or `Starting`.
    stayed_live: bool,
}

/// Reads `source` for `seconds` and measures the tone at 1 kHz in the left channel.
fn capture(source: LoopbackSource, seconds: u64) -> Result<Run, String> {
    let (sink, live) = AudioSink::new();
    let _session = open_loopback(source, sink).map_err(|error| error.message)?;
    let mut reader = live.take_reader().ok_or("no loopback ring")?;
    let format = reader.format();
    let channels = usize::from(format.channels);
    let rate = f64::from(format.sample_rate);
    let window_frames = (rate * WINDOW_S).round() as usize;
    let mut window = Vec::with_capacity(window_frames);
    let mut levels = Vec::new();
    let mut block = vec![0.0_f32; 4096 * channels];
    let (mut packets, mut last_end) = (0_u64, None);
    let mut stayed_live = true;
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(seconds) {
        loop {
            let frames = reader.read(&mut block);
            if frames == 0 {
                break;
            }
            for frame in block[..frames * channels].chunks_exact(channels) {
                window.push(frame[0]);
                if window.len() == window_frames {
                    if started.elapsed().as_secs_f64() >= SETTLE_S + WINDOW_S {
                        levels.push(goertzel(&window, rate, TONE_HZ).db);
                    }
                    window.clear();
                }
            }
        }
        let end = reader.last_packet_end_ns();
        if end != last_end {
            packets += 1;
            last_end = end;
        }
        if matches!(*live.status.borrow(), LiveStatus::Failed(_)) {
            stayed_live = false;
        }
        thread::sleep(Duration::from_millis(2));
    }
    Ok(Run {
        format: format!("{} Hz, {channels} channels", format.sample_rate),
        levels,
        packets_per_s: packets as f64 / started.elapsed().as_secs_f64(),
        stayed_live,
    })
}

fn check(failed: &mut bool, name: &str, ok: bool, detail: &str) {
    println!("{} {name}: {detail}", if ok { "PASS" } else { "FAIL" });
    *failed |= !ok;
}

fn main() -> ExitCode {
    match run() {
        Ok(Outcome::Pass) => ExitCode::SUCCESS,
        Ok(Outcome::Fail) => ExitCode::FAILURE,
        Ok(Outcome::CannotMeasure(reason)) => {
            println!(
                "CANNOT MEASURE: {reason}. This says nothing about system audio; run again with the output audible."
            );
            ExitCode::from(2)
        }
        Err(message) => {
            println!("FAIL setup: {message}");
            ExitCode::FAILURE
        }
    }
}

fn describe(levels: &[f64]) -> String {
    let lowest = levels.iter().copied().fold(f64::MAX, f64::min);
    let highest = levels.iter().copied().fold(f64::MIN, f64::max);
    format!(
        "{} windows, median {:.2} dBFS, from {lowest:.2} to {highest:.2}",
        levels.len(),
        median(levels)
    )
}

fn run() -> Result<Outcome, String> {
    println!("loopback check: a 1 kHz tone at -50 dBFS on the default output, about 55 s");
    let pid = std::process::id();
    let on = Arc::new(AtomicBool::new(true));
    let output = system_audio_outputs()
        .open(
            &OutputTarget::Default,
            Box::new({
                let on = Arc::clone(&on);
                move |rate| {
                    Ok(Box::new(ToneFeed {
                        phase: 0.0,
                        step: TAU * TONE_HZ / f64::from(rate),
                        on,
                    }) as Box<dyn OutputFeed>)
                }
            }),
        )
        .map_err(|error| error.message)?;
    let endpoint = output.endpoint().to_owned();
    println!("the tone plays on the endpoint {endpoint}");
    // The session of this process exists once it has played.
    thread::sleep(Duration::from_millis(1500));
    let volume = output_volume(&endpoint, pid).map_err(|error| error.message)?;
    println!("volume: {volume:?}");
    let expected = match expected_level(TONE_DB, &volume) {
        Expectation::Level(level) => level,
        Expectation::CannotMeasure(reason) => return Ok(Outcome::CannotMeasure(reason)),
    };
    println!("expected level on the endpoint: {expected:.2} dBFS, window ±3 dB");
    let mut failed = false;

    let include = capture(LoopbackSource::ProcessTree { pid, exclude: false }, TONE_RUN_S)?;
    println!("include run: {}; {}", include.format, describe(&include.levels));
    let include_db = median(&include.levels);
    let reference = level_reference(include_db, TONE_DB, &volume);
    check(
        &mut failed,
        "process loopback of this process hears the tone",
        reference.is_some(),
        &format!(
            "median {include_db:.2} dBFS, {}",
            reference.unwrap_or("matches no reference")
        ),
    );

    let exclude = capture(LoopbackSource::ProcessTree { pid, exclude: true }, TONE_RUN_S)?;
    println!("exclude run: {}; {}", exclude.format, describe(&exclude.levels));
    let exclude_db = median(&exclude.levels);
    check(
        &mut failed,
        "process loopback without this process leaves the tone out",
        exclusion_works(include_db, exclude_db),
        &format!("{exclude_db:.2} dBFS against {include_db:.2} dBFS of the include run"),
    );

    let endpoint_run = capture(LoopbackSource::Endpoint(endpoint.clone()), TONE_RUN_S)?;
    println!(
        "endpoint run: {}; {}",
        endpoint_run.format,
        describe(&endpoint_run.levels)
    );
    let lowest = endpoint_run.levels.iter().copied().fold(f64::MAX, f64::min);
    let highest = endpoint_run.levels.iter().copied().fold(f64::MIN, f64::max);
    check(
        &mut failed,
        "endpoint loopback hears the tone",
        !endpoint_run.levels.is_empty() && level_matches(lowest, expected) && level_matches(highest, expected),
        &format!("windows from {lowest:.2} to {highest:.2} dBFS, expected {expected:.2} ± 3 dB"),
    );

    // The tone stops. Windows sends no packets for a silent endpoint, and the sessions must say
    // so without failing.
    on.store(false, Ordering::Relaxed);
    thread::sleep(Duration::from_millis(500));
    for (name, source) in [
        ("process loopback", LoopbackSource::ProcessTree { pid, exclude: false }),
        ("endpoint loopback", LoopbackSource::Endpoint(endpoint.clone())),
    ] {
        let silent = capture(source, SILENT_RUN_S)?;
        println!(
            "{name} in silence: {} packets per second, {}",
            silent.packets_per_s, silent.format
        );
        check(
            &mut failed,
            &format!("{name} stays live in silence"),
            silent.stayed_live,
            &format!("{:.1} packets per second", silent.packets_per_s),
        );
    }

    let after = output_volume(&endpoint, pid).map_err(|error| error.message)?;
    let moved = match expected_level(TONE_DB, &after) {
        Expectation::Level(level) => (level - expected).abs() > 0.5,
        Expectation::CannotMeasure(_) => true,
    };
    drop(output);
    if moved {
        println!("volume at the end: {after:?}");
        return Ok(Outcome::CannotMeasure(
            "the volume or mute changed during the run".to_owned(),
        ));
    }
    if failed {
        println!("loopback check: FAILED");
        Ok(Outcome::Fail)
    } else {
        println!("loopback check: all criteria passed");
        Ok(Outcome::Pass)
    }
}
