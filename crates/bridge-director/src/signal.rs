//! Signals: what an analysis saw, for a while.

use std::collections::{BTreeSet, HashMap};

use bridge_contract::{Signal, SignalSubject, SignalSubjectType, signal_kind};

/// One observation of one analysis, in the director's own time.
#[derive(Debug, Clone, PartialEq)]
pub struct Observation {
    /// `speaking`, `audio_level`, `occluded`, `face_visible`.
    pub kind: &'static str,
    /// What it is about.
    pub subject: SignalSubject,
    /// 0..1.
    pub value: f64,
    /// 0..1.
    pub confidence: f64,
    /// Monotonic time of the director, in ms.
    pub at_ms: u64,
    /// How long it counts.
    pub ttl_ms: u64,
    /// Id of the analysis.
    pub source: &'static str,
}

impl Observation {
    /// Valid while `now_ms < at_ms + ttl_ms`.
    pub fn alive(&self, now_ms: u64) -> bool {
        now_ms < self.at_ms.saturating_add(self.ttl_ms)
    }

    /// The wire form. `at` turns the director's time into RFC 3339.
    pub fn to_contract(&self, at: &dyn Fn(u64) -> String) -> Signal {
        Signal {
            kind: self.kind.to_owned(),
            subject: self.subject.clone(),
            value: self.value,
            confidence: self.confidence,
            at: at(self.at_ms),
            ttl_ms: self.ttl_ms,
            source: self.source.to_owned(),
        }
    }
}

type Key = (&'static str, SignalSubject, &'static str);

/// The newest observation for each kind, subject and source.
#[derive(Debug, Default)]
pub struct SignalBoard {
    items: HashMap<Key, Observation>,
}

impl SignalBoard {
    /// Store an observation. A newer one replaces the older one.
    pub fn put(&mut self, observation: Observation) {
        let key = (observation.kind, observation.subject.clone(), observation.source);
        self.items.insert(key, observation);
    }

    /// Drop the expired ones.
    pub fn prune(&mut self, now_ms: u64) {
        self.items.retain(|_, observation| observation.alive(now_ms));
    }

    /// The live ones, in no order.
    pub fn alive(&self, now_ms: u64) -> impl Iterator<Item = &Observation> {
        self.items.values().filter(move |observation| observation.alive(now_ms))
    }

    /// People with a live `speaking` of 0.5 or more.
    pub fn speakers(&self, now_ms: u64) -> BTreeSet<String> {
        self.alive(now_ms)
            .filter(|observation| {
                observation.kind == signal_kind::SPEAKING
                    && observation.subject.subject_type == SignalSubjectType::Person
                    && observation.value >= 0.5
            })
            .map(|observation| observation.subject.id.clone())
            .collect()
    }

    /// Cameras with a live `occluded` of 0.5 or more.
    pub fn occluded_cameras(&self, now_ms: u64) -> BTreeSet<String> {
        self.alive(now_ms)
            .filter(|observation| {
                observation.kind == signal_kind::OCCLUDED
                    && observation.subject.subject_type == SignalSubjectType::Camera
                    && observation.value >= 0.5
            })
            .map(|observation| observation.subject.id.clone())
            .collect()
    }

    /// Cameras with a live `face_visible` below 0.5.
    pub fn faceless_cameras(&self, now_ms: u64) -> BTreeSet<String> {
        self.alive(now_ms)
            .filter(|observation| {
                observation.kind == signal_kind::FACE_VISIBLE
                    && observation.subject.subject_type == SignalSubjectType::Camera
                    && observation.value < 0.5
            })
            .map(|observation| observation.subject.id.clone())
            .collect()
    }

    /// Keep only the people that are still in the studio. Cameras stay.
    pub fn retain_people(&mut self, people: &BTreeSet<String>) {
        self.items.retain(|(_, subject, _), _| {
            subject.subject_type != SignalSubjectType::Person || people.contains(&subject.id)
        });
    }

    /// Forget everything.
    pub fn clear(&mut self) {
        self.items.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(id: &str) -> SignalSubject {
        SignalSubject {
            subject_type: SignalSubjectType::Person,
            id: id.to_owned(),
        }
    }

    fn speaking(id: &str, value: f64, at_ms: u64, ttl_ms: u64) -> Observation {
        Observation {
            kind: signal_kind::SPEAKING,
            subject: person(id),
            value,
            confidence: 1.0,
            at_ms,
            ttl_ms,
            source: "speaker",
        }
    }

    #[test]
    fn a_signal_lives_until_at_plus_ttl() {
        let observation = speaking("anna", 1.0, 1000, 500);
        assert!(observation.alive(1499));
        assert!(!observation.alive(1500));
    }

    #[test]
    fn a_newer_signal_replaces_the_older_one() {
        let mut board = SignalBoard::default();
        board.put(speaking("anna", 1.0, 1000, 500));
        board.put(speaking("anna", 0.0, 1100, 500));
        let all: Vec<_> = board.alive(1200).collect();
        assert_eq!(all.len(), 1);
        assert!(all[0].value.abs() < 1e-9);
    }

    #[test]
    fn speakers_reads_only_live_speaking_signals_of_half_or_more() {
        let mut board = SignalBoard::default();
        board.put(speaking("anna", 1.0, 1000, 500));
        board.put(speaking("marek", 0.4, 1000, 500));
        board.put(speaking("ola", 1.0, 0, 500));
        board.put(Observation {
            kind: signal_kind::AUDIO_LEVEL,
            ..speaking("jan", 1.0, 1000, 500)
        });
        assert_eq!(board.speakers(1100), BTreeSet::from(["anna".to_owned()]));
    }

    #[test]
    fn retain_people_drops_people_that_are_gone() {
        let mut board = SignalBoard::default();
        board.put(speaking("anna", 1.0, 1000, 500));
        board.put(speaking("marek", 1.0, 1000, 500));
        board.retain_people(&BTreeSet::from(["anna".to_owned()]));
        assert_eq!(board.speakers(1100), BTreeSet::from(["anna".to_owned()]));
    }
}
