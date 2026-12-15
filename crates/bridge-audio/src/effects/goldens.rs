//! Tests against numbers recorded from Chrome (`pnpm bridge:audio-goldens` and `pnpm
//! bridge:fixtures` in Studio write `tests/goldens/*.json`).

use serde_json::Value;

use bridge_project::{Compressor as CompressorParams, Limiter as LimiterParams, NoiseGate};

use super::biquad::{Coefficients, Shape};
use super::compressor::Compressor;
use super::gate::Gate;
use super::limiter::Limiter;
use super::smooth::narrow;

fn parse(text: &str) -> Value {
    serde_json::from_str(text).expect("golden json")
}

fn numbers(value: &Value) -> Vec<f64> {
    value
        .as_array()
        .expect("array")
        .iter()
        .map(|number| number.as_f64().expect("number"))
        .collect()
}

#[test]
fn biquad_magnitudes_match_chrome() {
    let golden = parse(include_str!("../../tests/goldens/biquad.json"));
    let frequencies = numbers(&golden["frequencies"]);
    let cases = golden["cases"].as_array().expect("cases");
    assert_eq!(cases.len(), 16);
    let mut worst = 0.0_f64;
    for case in cases {
        let kind = case["type"].as_str().expect("type");
        let shape = match kind {
            "peaking" => Shape::Peaking,
            "lowshelf" => Shape::LowShelf,
            "highshelf" => Shape::HighShelf,
            "notch" => Shape::Notch,
            "highpass" => Shape::HighPass,
            other => panic!("filter {other}"),
        };
        let (hz, q, gain) = (
            case["frequencyHz"].as_f64().expect("hz"),
            case["q"].as_f64().expect("q"),
            case["gainDb"].as_f64().expect("gain"),
        );
        let coefficients = Coefficients::new(shape, hz, gain, q);
        for (at, want) in frequencies.iter().zip(numbers(&case["magnitude"])) {
            let got = coefficients.magnitude(*at);
            if want > 1e-3 {
                let error = (20.0 * (got / want).log10()).abs();
                worst = worst.max(error);
                assert!(
                    error < 0.05,
                    "{kind} {hz} Hz q {q} at {at} Hz: {got} against {want} ({error} dB)"
                );
            } else {
                assert!(
                    (got - want).abs() < 1e-4,
                    "{kind} {hz} Hz q {q} at {at} Hz: {got} against {want}"
                );
            }
        }
    }
    eprintln!("largest biquad deviation from Chrome: {worst} dB");
}

/// The samples of a golden signal: segments of a constant or a sine, the sine starting at phase 0
/// in each segment.
fn signal(segments: &Value) -> Vec<f32> {
    let mut samples = Vec::new();
    for segment in segments.as_array().expect("segments") {
        let frames = segment["frames"].as_u64().expect("frames");
        let amplitude = segment["amplitude"].as_f64().expect("amplitude");
        let hz = segment["hz"].as_f64();
        for n in 0..frames {
            #[expect(clippy::cast_precision_loss, reason = "small index")]
            let value = hz.map_or(amplitude, |hz| {
                amplitude * (2.0 * std::f64::consts::PI * hz * n as f64 / 48_000.0).sin()
            });
            samples.push(narrow(value));
        }
    }
    samples
}

fn every(golden: &Value) -> usize {
    usize::try_from(golden["every"].as_u64().expect("every")).expect("small")
}

#[test]
fn gate_gains_match_studio() {
    let golden = parse(include_str!("../../tests/goldens/audio-dynamics.json"));
    let cases = golden["gate"].as_array().expect("cases");
    assert_eq!(cases.len(), 3);
    let mut worst = 0.0_f64;
    for case in cases {
        let params: NoiseGate = serde_json::from_value(case["params"].clone()).expect("params");
        let mut gate = Gate::new(&params);
        let wanted = numbers(&case["gains"]);
        let samples = signal(&case["signal"]);
        for (index, sample) in samples.iter().enumerate() {
            let gain = gate.step(f64::from(sample.abs()));
            if index % every(&golden) == 0 {
                let want = wanted[index / every(&golden)];
                worst = worst.max((gain - want).abs());
                assert!(
                    (gain - want).abs() < 1e-6,
                    "{} at {index}: {gain} against {want}",
                    case["name"]
                );
            }
        }
        assert_eq!(wanted.len(), samples.len().div_ceil(every(&golden)));
    }
    eprintln!("largest gate gain deviation from Studio's stepGate: {worst}");
}

#[test]
fn limiter_gains_match_studio() {
    let golden = parse(include_str!("../../tests/goldens/audio-dynamics.json"));
    let cases = golden["limiter"].as_array().expect("cases");
    assert_eq!(cases.len(), 3);
    let mut worst = 0.0_f64;
    for case in cases {
        let params = LimiterParams {
            ceiling_db: case["params"]["ceilingDb"].as_f64().expect("ceiling"),
            release_ms: case["params"]["releaseMs"].as_f64().expect("release"),
            lookahead_ms: 5.0,
        };
        let mut limiter = Limiter::new(&params);
        let wanted = numbers(&case["gains"]);
        let samples = signal(&case["signal"]);
        for (index, sample) in samples.iter().enumerate() {
            let gain = limiter.step(f64::from(sample.abs()));
            if index % every(&golden) == 0 {
                let want = wanted[index / every(&golden)];
                worst = worst.max((gain - want).abs());
                assert!(
                    (gain - want).abs() < 1e-6,
                    "{} at {index}: {gain} against {want}",
                    case["name"]
                );
            }
        }
        assert_eq!(wanted.len(), samples.len().div_ceil(every(&golden)));
    }
    eprintln!("largest limiter gain deviation from Studio's stepLimiter: {worst}");
}

/// The stereo signal of the worklet goldens: a 1 kHz sine at -50 dB, and 0 dB from 12000 to 24000;
/// the right channel is half of the left.
fn worklet_input() -> Vec<f32> {
    let mut buffer = Vec::with_capacity(72_000);
    for n in 0..36_000_u32 {
        let db = if (12_000..24_000).contains(&n) { 0.0 } else { -50.0 };
        let amplitude = 10f64.powf(db / 20.0);
        let left = narrow(amplitude * (2.0 * std::f64::consts::PI * 1000.0 * f64::from(n) / 48_000.0).sin());
        buffer.push(left);
        buffer.push(left * 0.5);
    }
    buffer
}

/// RMS of 480-frame windows of one channel of an interleaved stereo buffer.
fn windows(buffer: &[f32], channel: usize) -> Vec<f64> {
    buffer
        .as_chunks::<2>()
        .0
        .chunks(480)
        .map(|window| {
            let sum: f64 = window.iter().map(|frame| f64::from(frame[channel]).powi(2)).sum();
            (sum / 480.0).sqrt()
        })
        .collect()
}

/// The largest difference in dB between the windows, which must all be above 1e-6.
fn window_deviation(name: &str, got: &[f64], want: &[f64]) -> f64 {
    assert_eq!(got.len(), want.len(), "{name}");
    let mut worst = 0.0_f64;
    for (index, (got, want)) in got.iter().zip(want).enumerate() {
        assert!(*want > 1e-6, "{name} window {index} is {want}");
        let error = (20.0 * (got / want).log10()).abs();
        worst = worst.max(error);
        assert!(error < 0.05, "{name} window {index}: {got} against {want} ({error} dB)");
    }
    worst
}

fn run_in_blocks(buffer: &mut [f32], mut process: impl FnMut(&mut [f32])) {
    for block in buffer.chunks_mut(960) {
        process(block);
    }
}

#[test]
fn the_gate_worklet_matches_chrome() {
    let golden = parse(include_str!("../../tests/goldens/worklets.json"));
    let params: NoiseGate = serde_json::from_value(golden["gate"]["params"].clone()).expect("params");
    let mut gate = Gate::new(&params);
    let mut buffer = worklet_input();
    run_in_blocks(&mut buffer, |block| {
        gate.process(block, 480, 2);
    });
    let left = window_deviation("gate left", &windows(&buffer, 0), &numbers(&golden["gate"]["left"]));
    let right = window_deviation("gate right", &windows(&buffer, 1), &numbers(&golden["gate"]["right"]));
    eprintln!("largest gate window deviation from Chrome: {} dB", left.max(right));
}

#[test]
fn the_limiter_worklet_matches_chrome() {
    let golden = parse(include_str!("../../tests/goldens/worklets.json"));
    let document = &golden["limiter"]["params"];
    let mut limiter = Limiter::new(&LimiterParams {
        ceiling_db: document["ceilingDb"].as_f64().expect("ceiling"),
        release_ms: document["releaseMs"].as_f64().expect("release"),
        lookahead_ms: document["lookaheadMs"].as_f64().expect("lookahead"),
    });
    let mut buffer = worklet_input();
    run_in_blocks(&mut buffer, |block| {
        limiter.process(block, 480, 2);
    });
    let left = window_deviation(
        "limiter left",
        &windows(&buffer, 0),
        &numbers(&golden["limiter"]["left"]),
    );
    let right = window_deviation(
        "limiter right",
        &windows(&buffer, 1),
        &numbers(&golden["limiter"]["right"]),
    );
    eprintln!("largest limiter window deviation from Chrome: {} dB", left.max(right));
}

/// A 1 kHz sine whose level in dB is `level(n)` at frame `n`, or silence when it is `None`.
fn tone(frames: u32, level: impl Fn(u32) -> Option<f64>) -> Vec<f32> {
    (0..frames)
        .map(|n| {
            let amplitude = level(n).map_or(0.0, |db| 10f64.powf(db / 20.0));
            narrow(amplitude * (2.0 * std::f64::consts::PI * 1000.0 * f64::from(n) / 48_000.0).sin())
        })
        .collect()
}

#[test]
fn the_compressor_matches_chrome() {
    let golden = parse(include_str!("../../tests/goldens/compressor.json"));
    let cases = golden["cases"].as_array().expect("cases");
    assert_eq!(cases.len(), 8);
    let (mut worst_level, mut worst_reduction) = (0.0_f64, 0.0_f64);
    for case in cases {
        let params: CompressorParams = serde_json::from_value(case["params"].clone()).expect("params");
        let name = format!("{} {}", case["params"], case["signal"]);
        let input = match case["signal"].as_str().expect("signal") {
            "steps" => tone(72_000, |n| {
                Some(if (24_000..48_000).contains(&n) { -6.0 } else { -40.0 })
            }),
            "bursts" => tone(48_000, |n| (n % 4800 < 960).then_some(-6.0)),
            other => panic!("signal {other}"),
        };
        let mut reductions = case["reductions"].as_array().expect("reductions").iter();
        let mut next = reductions.next();
        let mut compressor = Compressor::new(&params);
        let mut left = Vec::with_capacity(input.len());
        for (index, block) in input.chunks(480).enumerate() {
            let mut buffer = vec![0.0_f32; 960];
            buffer[..480].copy_from_slice(block);
            compressor.process(&mut buffer, 480, 1);
            left.extend(buffer.as_chunks::<2>().0.iter().map(|frame| f64::from(frame[0])));
            if let Some(reduction) = next
                && reduction["frame"].as_u64() == Some((index as u64 + 1) * 480)
            {
                let want = reduction["db"].as_f64().expect("db");
                let got = f64::from(compressor.reduction().load());
                worst_reduction = worst_reduction.max((got - want).abs());
                assert!(
                    (got - want).abs() < 0.1,
                    "{name}: reduction at {}: {got} against {want}",
                    reduction["frame"]
                );
                next = reductions.next();
            }
        }
        assert!(next.is_none(), "{name}: every reduction was read");
        let wanted = numbers(&case["rms"]);
        assert_eq!(wanted.len(), left.len() / 480);
        for (index, (window, want)) in left.chunks(480).zip(wanted).enumerate() {
            let rms = (window.iter().map(|x| x * x).sum::<f64>() / 480.0).sqrt();
            let (got_db, want_db) = (20.0 * rms.max(1e-12).log10(), 20.0 * want.max(1e-12).log10());
            if want_db > -80.0 {
                worst_level = worst_level.max((got_db - want_db).abs());
                assert!(
                    (got_db - want_db).abs() < 0.1,
                    "{name} window {index}: {got_db} against {want_db} dBFS"
                );
            } else {
                assert!(
                    got_db < -79.0 && want_db < -79.0,
                    "{name} window {index}: {got_db} against {want_db} dBFS"
                );
            }
        }
    }
    eprintln!("largest compressor window deviation from Chrome: {worst_level} dB");
    eprintln!("largest compressor reduction deviation from Chrome: {worst_reduction} dB");
}
