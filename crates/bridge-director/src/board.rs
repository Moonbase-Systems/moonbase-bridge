//! What a plugin reports for the board in Studio, cleaned: it is third-party input.

use bridge_contract::{
    DecisionReason, PluginScore, PluginSignal, RuleContribution, SceneScore, Signal, director_reason,
};

use crate::stage::Stage;

/// Most scores of one `status`.
const MAX_SCORES: usize = 64;
/// Most signals of one `status`.
const MAX_SIGNALS: usize = 256;
/// Most contributions of one score.
const MAX_CONTRIBUTIONS: usize = 32;
/// Longest signal kind, tool id and reason code.
const MAX_CODE: usize = 40;
/// Longest subject, person, camera and announcement id.
pub(crate) const MAX_ID: usize = 200;
/// How long a signal counts after Bridge received it.
pub(crate) const SIGNAL_TTL_MS: u64 = 5000;

fn share(value: f64) -> f64 {
    if value.is_finite() { value.clamp(0.0, 1.0) } else { 0.0 }
}

fn fits(text: &str, max: usize) -> bool {
    text.chars().count() <= max
}

/// A reason a plugin may give: its own code, not the one Bridge uses for the operator.
pub(crate) fn plugin_reason(reason: &DecisionReason) -> bool {
    !reason.code.is_empty()
        && reason.code != director_reason::OPERATOR
        && fits(&reason.code, MAX_CODE)
        && [&reason.person_id, &reason.camera_id]
            .into_iter()
            .flatten()
            .all(|id| fits(id, MAX_ID))
}

/// The scores of available scenes, once each, in document order.
pub(crate) fn scores(reported: &[PluginScore], stage: &Stage) -> Vec<SceneScore> {
    stage
        .scenes
        .iter()
        .filter_map(|scene| reported.iter().find(|score| score.scene_id == scene.scene_id))
        .take(MAX_SCORES)
        .map(|score| SceneScore {
            scene_id: score.scene_id.clone(),
            score: share(score.score),
            contributions: score
                .contributions
                .iter()
                .filter(|part| fits(&part.tool, MAX_CODE) && part.value.is_finite())
                .take(MAX_CONTRIBUTIONS)
                .map(|part| RuleContribution {
                    rule: part.tool.clone(),
                    value: part.value,
                })
                .collect(),
        })
        .collect()
}

/// The signals of one `status`, as `director.state` carries them.
pub(crate) fn signals(reported: Vec<PluginSignal>, source: &str, at: &str) -> Vec<Signal> {
    reported
        .into_iter()
        .filter(|signal| fits(&signal.kind, MAX_CODE) && fits(&signal.subject.id, MAX_ID))
        .take(MAX_SIGNALS)
        .map(|signal| Signal {
            kind: signal.kind,
            subject: signal.subject,
            value: share(signal.value),
            confidence: share(signal.confidence.unwrap_or(1.0)),
            at: at.to_owned(),
            ttl_ms: SIGNAL_TTL_MS,
            source: source.to_owned(),
        })
        .collect()
}
