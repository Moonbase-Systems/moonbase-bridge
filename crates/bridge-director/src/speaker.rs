//! The speaker analysis: who speaks, read from the channel meters.

use std::collections::{BTreeMap, HashMap};

use bridge_contract::{AudioLevels, SignalSubject, SignalSubjectType, signal_kind};

use crate::analyzer::{Analyzer, AnalyzerInput};
use crate::rules::RULE_SPEAKER;
use crate::signal::Observation;
use crate::stage::Stage;

/// Analysis id.
pub const SPEAKER: &str = "speaker";
/// A channel this much quieter than the loudest microphone is crosstalk, not speech.
pub const CROSSTALK_DB: f64 = 12.0;
/// How long a signal of this analysis counts.
pub const SIGNAL_TTL_MS: u64 = 500;

/// Marks a person as speaking while a microphone of theirs is loud enough.
#[derive(Debug, Default)]
pub struct SpeakerAnalyzer {
    last_over_ms: HashMap<String, u64>,
}

impl Analyzer for SpeakerAnalyzer {
    fn id(&self) -> &'static str {
        SPEAKER
    }

    fn inputs(&self) -> &'static [AnalyzerInput] {
        &[AnalyzerInput::Levels]
    }

    fn on_levels(&mut self, levels: &AudioLevels, stage: &Stage, now_ms: u64, out: &mut Vec<Observation>) {
        if !stage.rule_enabled(RULE_SPEAKER) {
            self.last_over_ms.clear();
            return;
        }
        // Each microphone with a reading.
        let readings: Vec<(&str, f64)> = stage
            .microphones
            .iter()
            .filter_map(|microphone| {
                levels
                    .channels
                    .iter()
                    .find(|channel| channel.channel_id == microphone.channel_id)
                    .map(|channel| (microphone.person_id.as_str(), channel.rms_db))
            })
            .collect();
        let Some(loudest) = readings.iter().map(|&(_, rms)| rms).reduce(f64::max) else {
            return;
        };
        let threshold = stage.limits.speech_threshold_db;
        // Loudest microphone of each person.
        let mut per_person: BTreeMap<&str, f64> = BTreeMap::new();
        for &(person, rms) in &readings {
            if rms >= threshold && rms >= loudest - CROSSTALK_DB {
                self.last_over_ms.insert(person.to_owned(), now_ms);
            }
            per_person
                .entry(person)
                .and_modify(|best| *best = best.max(rms))
                .or_insert(rms);
        }
        for (person, rms) in per_person {
            let speaking = self
                .last_over_ms
                .get(person)
                .is_some_and(|&last| now_ms.saturating_sub(last) <= stage.limits.speaker_hold_ms);
            let subject = SignalSubject {
                subject_type: SignalSubjectType::Person,
                id: person.to_owned(),
            };
            out.push(Observation {
                kind: signal_kind::SPEAKING,
                subject: subject.clone(),
                value: if speaking { 1.0 } else { 0.0 },
                confidence: 1.0,
                at_ms: now_ms,
                ttl_ms: SIGNAL_TTL_MS,
                source: SPEAKER,
            });
            out.push(Observation {
                kind: signal_kind::AUDIO_LEVEL,
                subject,
                value: ((rms + 60.0) / 60.0).clamp(0.0, 1.0),
                confidence: 1.0,
                at_ms: now_ms,
                ttl_ms: SIGNAL_TTL_MS,
                source: SPEAKER,
            });
        }
    }

    fn reset(&mut self) {
        self.last_over_ms.clear();
    }

    fn stage_changed(&mut self, stage: &Stage) {
        self.last_over_ms.retain(|person, _| stage.people.contains(person));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stage::Microphone;
    use crate::testing::{levels, stage_two_people};

    fn run(analyzer: &mut SpeakerAnalyzer, stage: &Stage, channels: &[(&str, f64)], now: u64) -> Vec<Observation> {
        let mut out = Vec::new();
        analyzer.on_levels(&levels(channels), stage, now, &mut out);
        out
    }

    fn speaking(out: &[Observation], person: &str) -> Option<f64> {
        out.iter()
            .find(|o| o.kind == signal_kind::SPEAKING && o.subject.id == person)
            .map(|o| o.value)
    }

    #[test]
    fn a_channel_above_the_threshold_speaks() {
        let out = run(
            &mut SpeakerAnalyzer::default(),
            &stage_two_people(),
            &[("ch-anna", -20.0)],
            0,
        );
        assert_eq!(speaking(&out, "anna"), Some(1.0));
    }

    #[test]
    fn a_channel_below_the_threshold_is_silent() {
        let out = run(
            &mut SpeakerAnalyzer::default(),
            &stage_two_people(),
            &[("ch-anna", -45.0)],
            0,
        );
        assert_eq!(speaking(&out, "anna"), Some(0.0));
    }

    #[test]
    fn hold_keeps_the_speaker_for_speaker_hold_ms() {
        let stage = stage_two_people();
        let mut analyzer = SpeakerAnalyzer::default();
        run(&mut analyzer, &stage, &[("ch-anna", -20.0)], 1000);
        let at =
            |analyzer: &mut SpeakerAnalyzer, now| speaking(&run(analyzer, &stage, &[("ch-anna", -60.0)], now), "anna");
        assert_eq!(at(&mut analyzer, 1100), Some(1.0));
        assert_eq!(at(&mut analyzer, 2000), Some(1.0));
        assert_eq!(at(&mut analyzer, 2001), Some(0.0));
    }

    #[test]
    fn crosstalk_more_than_12_db_below_the_loudest_does_not_speak() {
        let out = run(
            &mut SpeakerAnalyzer::default(),
            &stage_two_people(),
            &[("ch-anna", -20.0), ("ch-marek", -35.0)],
            0,
        );
        assert_eq!(speaking(&out, "anna"), Some(1.0));
        assert_eq!(speaking(&out, "marek"), Some(0.0));
    }

    #[test]
    fn two_close_levels_both_speak() {
        let out = run(
            &mut SpeakerAnalyzer::default(),
            &stage_two_people(),
            &[("ch-anna", -22.0), ("ch-marek", -25.0)],
            0,
        );
        assert_eq!(speaking(&out, "anna"), Some(1.0));
        assert_eq!(speaking(&out, "marek"), Some(1.0));
    }

    #[test]
    fn a_microphone_without_a_person_or_a_reading_makes_no_signal() {
        // Marek has no reading; a channel without a microphone in the stage is not read at all.
        let out = run(
            &mut SpeakerAnalyzer::default(),
            &stage_two_people(),
            &[("ch-anna", -20.0), ("ch-other", -10.0)],
            0,
        );
        assert_eq!(speaking(&out, "marek"), None);
        assert_eq!(out.len(), 2);
        // Without microphones in the stage nothing is made.
        let mut stage = stage_two_people();
        stage.microphones.clear();
        assert!(run(&mut SpeakerAnalyzer::default(), &stage, &[("ch-anna", -20.0)], 0).is_empty());
    }

    #[test]
    fn two_microphones_of_one_person_speak_as_one() {
        let mut stage = stage_two_people();
        stage.microphones.push(Microphone {
            channel_id: "ch-anna-2".to_owned(),
            person_id: "anna".to_owned(),
        });
        let out = run(
            &mut SpeakerAnalyzer::default(),
            &stage,
            &[("ch-anna", -50.0), ("ch-anna-2", -20.0)],
            0,
        );
        assert_eq!(out.iter().filter(|o| o.subject.id == "anna").count(), 2);
        assert_eq!(speaking(&out, "anna"), Some(1.0));
        let level = out
            .iter()
            .find(|o| o.kind == signal_kind::AUDIO_LEVEL && o.subject.id == "anna")
            .expect("level");
        assert!((level.value - 40.0 / 60.0).abs() < 1e-9);
    }

    #[test]
    fn a_disabled_speaker_analysis_makes_no_signal() {
        let mut stage = stage_two_people();
        stage.weights.remove(RULE_SPEAKER);
        assert!(run(&mut SpeakerAnalyzer::default(), &stage, &[("ch-anna", -20.0)], 0).is_empty());
    }

    #[test]
    fn audio_level_maps_minus_60_to_0_and_0_to_1() {
        let out = run(
            &mut SpeakerAnalyzer::default(),
            &stage_two_people(),
            &[("ch-anna", 0.0), ("ch-marek", -60.0)],
            0,
        );
        let level = |person: &str| {
            out.iter()
                .find(|o| o.kind == signal_kind::AUDIO_LEVEL && o.subject.id == person)
                .expect("level")
                .value
        };
        assert!((level("anna") - 1.0).abs() < 1e-9);
        assert!(level("marek").abs() < 1e-9);
    }
}
