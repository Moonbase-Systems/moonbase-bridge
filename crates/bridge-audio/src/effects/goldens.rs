//! Tests against numbers recorded from Chrome (`pnpm bridge:audio-goldens` and `pnpm
//! bridge:fixtures` in Studio write `tests/goldens/*.json`).

use serde_json::Value;

use super::biquad::{Coefficients, Shape};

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
