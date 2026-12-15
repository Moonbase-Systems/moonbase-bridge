//! The arithmetic of the hardware checks (`just monitor-win`, `just loopback-win`): what level a
//! tone should have after the volume of the output, and a Goertzel reading of a window of samples.
//! Plain code with tests on every system, so a check that plays nothing can still be tested.
//!
//! The volumes are read, never set. A loopback sits after the volume of the endpoint and of the
//! application's session, so the level the check expects is the tone's level plus those.

use std::f64::consts::{PI, TAU};

/// How far a window may be from the expected level, in dB, before the check fails.
pub const LEVEL_TOLERANCE_DB: f64 = 3.0;

/// Below this expected level the tone is lost in the noise floor of the capture and the check says
/// it cannot measure instead of passing or failing.
pub const MIN_MEASURABLE_DB: f64 = -110.0;

/// The volume of one session of an application on an output.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SessionVolume {
    /// The master volume of the session, 0 to 1 (linear amplitude).
    pub scalar: f32,
    pub muted: bool,
}

/// What stands between an application and the loopback of an output.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OutputVolume {
    /// The master volume of the endpoint in dB (0 is full scale, below is quieter).
    pub endpoint_db: f32,
    pub endpoint_muted: bool,
    /// The session of this process on the endpoint, `None` while it has not played yet.
    pub session: Option<SessionVolume>,
}

/// What level a window of the loopback should have.
#[derive(Debug, Clone, PartialEq)]
pub enum Expectation {
    /// The peak level in dBFS the tone should show.
    Level(f64),
    /// The check cannot tell a failure from the volume setting. The text says why.
    CannotMeasure(String),
}

/// The level in dBFS a tone of `tone_db` should show in the loopback of an output with `volume`.
pub fn expected_level(tone_db: f64, volume: &OutputVolume) -> Expectation {
    if volume.endpoint_muted {
        return Expectation::CannotMeasure("the output is muted".to_owned());
    }
    let mut level = tone_db + f64::from(volume.endpoint_db);
    if let Some(session) = volume.session {
        if session.muted {
            return Expectation::CannotMeasure("the application is muted in the volume mixer".to_owned());
        }
        if session.scalar <= 0.0 {
            return Expectation::CannotMeasure("the volume of the application is 0".to_owned());
        }
        level += 20.0 * f64::from(session.scalar).log10();
    }
    if level < MIN_MEASURABLE_DB {
        return Expectation::CannotMeasure(format!(
            "the volume puts the tone at {level:.1} dBFS, below {MIN_MEASURABLE_DB:.0} dBFS"
        ));
    }
    Expectation::Level(level)
}

/// Whether `level` is within [`LEVEL_TOLERANCE_DB`] of `expected`.
pub fn level_matches(level: f64, expected: f64) -> bool {
    (level - expected).abs() <= LEVEL_TOLERANCE_DB
}

/// How far below the include run the exclude run must be, in dB.
pub const EXCLUDE_GAP_DB: f64 = 30.0;

/// Whether the run that leaves Bridge out hears at least [`EXCLUDE_GAP_DB`] less of the tone than
/// the run that takes only Bridge. Both are medians in dBFS.
pub fn exclusion_works(include_db: f64, exclude_db: f64) -> bool {
    include_db - exclude_db >= EXCLUDE_GAP_DB
}

/// Where a level sits relative to the volumes, for a capture that may be before or after them
/// (process loopback). `None` when it matches none of the three.
pub fn level_reference(level: f64, tone_db: f64, volume: &OutputVolume) -> Option<&'static str> {
    if level_matches(level, tone_db) {
        return Some("before all volumes");
    }
    let after_endpoint = tone_db + f64::from(volume.endpoint_db);
    if level_matches(level, after_endpoint) {
        return Some("after the endpoint volume");
    }
    if let Some(session) = volume.session
        && session.scalar > 0.0
        && level_matches(level, after_endpoint + 20.0 * f64::from(session.scalar).log10())
    {
        return Some("after the endpoint and session volume");
    }
    None
}

/// The projection of one window on a tone: peak level in dBFS and phase.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reading {
    pub db: f64,
    pub phase: f64,
}

/// The projection of `window` (mono samples at `rate`) on `hz`.
#[allow(clippy::cast_precision_loss, reason = "windows are far below 2^52 samples")]
pub fn goertzel(window: &[f32], rate: f64, hz: f64) -> Reading {
    let (mut re, mut im) = (0.0_f64, 0.0_f64);
    let step = TAU * hz / rate;
    for (index, sample) in window.iter().enumerate() {
        let angle = step * index as f64;
        re += f64::from(*sample) * angle.cos();
        im -= f64::from(*sample) * angle.sin();
    }
    let amplitude = 2.0 * re.hypot(im) / window.len().max(1) as f64;
    Reading {
        db: 20.0 * amplitude.max(1e-12).log10(),
        phase: im.atan2(re),
    }
}

/// `value` wrapped into -π..π.
pub fn wrap(value: f64) -> f64 {
    let wrapped = (value + PI).rem_euclid(TAU) - PI;
    if wrapped.is_nan() { 0.0 } else { wrapped }
}

/// The middle value, NaN for none.
pub fn median(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted.get(sorted.len() / 2).copied().unwrap_or(f64::NAN)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: OutputVolume = OutputVolume {
        endpoint_db: 0.0,
        endpoint_muted: false,
        session: None,
    };

    #[test]
    fn the_expected_level_adds_the_volumes() {
        assert_eq!(expected_level(-50.0, &FULL), Expectation::Level(-50.0));
        let quiet = OutputVolume {
            endpoint_db: -20.0,
            ..FULL
        };
        assert_eq!(expected_level(-50.0, &quiet), Expectation::Level(-70.0));
        let with_session = OutputVolume {
            session: Some(SessionVolume {
                scalar: 0.5,
                muted: false,
            }),
            ..quiet
        };
        let Expectation::Level(level) = expected_level(-50.0, &with_session) else {
            panic!("measurable");
        };
        assert!((level - (-70.0 - 6.0206)).abs() < 1e-3, "{level}");
    }

    #[test]
    fn a_muted_output_or_application_cannot_be_measured() {
        let muted = OutputVolume {
            endpoint_muted: true,
            ..FULL
        };
        assert!(matches!(expected_level(-50.0, &muted), Expectation::CannotMeasure(_)));
        let session = |scalar, muted| OutputVolume {
            session: Some(SessionVolume { scalar, muted }),
            ..FULL
        };
        assert!(matches!(
            expected_level(-50.0, &session(1.0, true)),
            Expectation::CannotMeasure(_)
        ));
        assert!(matches!(
            expected_level(-50.0, &session(0.0, false)),
            Expectation::CannotMeasure(_)
        ));
    }

    #[test]
    fn a_level_below_the_floor_cannot_be_measured() {
        let low = |db| OutputVolume {
            endpoint_db: db,
            ..FULL
        };
        assert!(matches!(expected_level(-50.0, &low(-60.0)), Expectation::Level(_)));
        assert!(matches!(
            expected_level(-50.0, &low(-60.1)),
            Expectation::CannotMeasure(_)
        ));
        assert!(matches!(
            expected_level(-50.0, &low(-45.0)),
            Expectation::Level(level) if (level + 95.0).abs() < 1e-9
        ));
    }

    #[test]
    fn the_exclude_run_must_be_30_db_below_the_include_run() {
        assert!(exclusion_works(-50.0, -80.0));
        assert!(exclusion_works(-50.0, -140.0));
        assert!(!exclusion_works(-50.0, -79.9));
        assert!(!exclusion_works(-50.0, -50.0));
    }

    #[test]
    fn a_capture_is_placed_before_or_after_the_volumes() {
        let volume = OutputVolume {
            endpoint_db: -20.0,
            endpoint_muted: false,
            session: Some(SessionVolume {
                scalar: 0.5,
                muted: false,
            }),
        };
        assert_eq!(level_reference(-50.5, -50.0, &volume), Some("before all volumes"));
        assert_eq!(
            level_reference(-69.0, -50.0, &volume),
            Some("after the endpoint volume")
        );
        assert_eq!(
            level_reference(-76.0, -50.0, &volume),
            Some("after the endpoint and session volume")
        );
        assert_eq!(level_reference(-95.0, -50.0, &volume), None);
    }

    #[test]
    fn the_level_window_is_three_db_either_way() {
        assert!(level_matches(-52.9, -50.0));
        assert!(level_matches(-47.1, -50.0));
        assert!(!level_matches(-53.1, -50.0));
        assert!(!level_matches(-46.9, -50.0));
    }

    fn sine(hz: f64, amplitude: f64, frames: usize, rate: f64, phase: f64) -> Vec<f32> {
        #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation, reason = "test sizes")]
        (0..frames)
            .map(|index| (amplitude * (TAU * hz * index as f64 / rate + phase).sin()) as f32)
            .collect()
    }

    #[test]
    fn goertzel_reads_level_and_phase_of_a_synthetic_tone() {
        let window = sine(1000.0, 0.003_162_277_7, 9600, 96_000.0, 0.0);
        let reading = goertzel(&window, 96_000.0, 1000.0);
        assert!((reading.db + 50.0).abs() < 0.01, "{}", reading.db);
        // A sine is a cosine delayed by a quarter turn.
        assert!((reading.phase + PI / 2.0).abs() < 1e-3, "{}", reading.phase);
        let shifted = goertzel(&sine(1000.0, 0.003_162_277_7, 9600, 96_000.0, 0.5), 96_000.0, 1000.0);
        assert!((wrap(shifted.phase - reading.phase) - 0.5).abs() < 1e-3);
    }

    #[test]
    fn goertzel_finds_nothing_in_silence_or_another_tone() {
        assert!(goertzel(&vec![0.0; 4800], 48_000.0, 1000.0).db < -200.0);
        let other = goertzel(&sine(1700.0, 0.5, 4800, 48_000.0, 0.0), 48_000.0, 1000.0);
        assert!(other.db < -40.0, "{}", other.db);
    }

    #[test]
    fn a_frequency_offset_shows_as_a_phase_slope() {
        // 1000.5 Hz against 1000 Hz drifts 0.5 cycles a second: 0.1 s windows turn 0.314 rad.
        let rate = 48_000.0;
        let long = sine(1000.5, 0.01, 48_000, rate, 0.0);
        let first = goertzel(&long[..4800], rate, 1000.0);
        let second = goertzel(&long[4800..9600], rate, 1000.0);
        let step = wrap(second.phase - first.phase);
        assert!((step - TAU * 0.5 * 0.1).abs() < 0.01, "{step}");
    }

    #[test]
    fn wrap_and_median() {
        assert!((wrap(3.5 * PI) + PI / 2.0).abs() < 1e-12);
        assert!(wrap(f64::NAN).abs() < 1e-12);
        assert!((median(&[3.0, 1.0, 2.0]) - 2.0).abs() < 1e-12);
        assert!(median(&[]).is_nan());
    }
}
