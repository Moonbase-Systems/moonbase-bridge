//! The decision: where to switch, if anywhere.

use bridge_contract::SceneId;

use crate::rules::Score;
use crate::stage::Limits;

/// Time of the decision and of the last Program change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// Now, in ms.
    pub now_ms: u64,
    /// When Program last changed, if the director saw it.
    pub last_change_ms: Option<u64>,
}

/// The scene to switch to, or `None` to stay.
pub fn decide(scores: &[Score], program: Option<&SceneId>, timing: Timing, limits: &Limits) -> Option<SceneId> {
    // The earlier scene wins a tie.
    let best = scores
        .iter()
        .reduce(|best, next| if next.score > best.score { next } else { best })?;
    let Some(current) = program.and_then(|id| scores.iter().find(|score| &score.scene_id == id)) else {
        return Some(best.scene_id.clone());
    };
    if best.scene_id == current.scene_id {
        return None;
    }
    if let Some(last) = timing.last_change_ms
        && timing.now_ms.saturating_sub(last) < limits.min_shot_ms
    {
        return None;
    }
    (best.score - current.score >= limits.switch_margin - 1e-9).then(|| best.scene_id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn score(id: &str, value: f64) -> Score {
        Score {
            scene_id: SceneId::from(id),
            score: value,
            contributions: Vec::new(),
        }
    }

    fn at(now_ms: u64, last: Option<u64>) -> Timing {
        Timing {
            now_ms,
            last_change_ms: last,
        }
    }

    #[test]
    fn no_candidates_no_switch() {
        assert_eq!(
            decide(&[], Some(&SceneId::from("a")), at(0, None), &Limits::default()),
            None
        );
    }

    #[test]
    fn a_program_that_is_not_a_candidate_is_left_at_once() {
        let scores = [score("a", 0.2), score("b", 0.3)];
        let program = SceneId::from("break");
        assert_eq!(
            decide(&scores, Some(&program), at(10, Some(0)), &Limits::default()),
            Some(SceneId::from("b"))
        );
        assert_eq!(
            decide(&scores, None, at(10, Some(0)), &Limits::default()),
            Some(SceneId::from("b"))
        );
    }

    #[test]
    fn min_shot_blocks_an_early_switch() {
        let scores = [score("a", 0.2), score("b", 0.5)];
        let program = SceneId::from("a");
        assert_eq!(
            decide(&scores, Some(&program), at(3999, Some(1000)), &Limits::default()),
            None
        );
        assert_eq!(
            decide(&scores, Some(&program), at(4000, Some(1000)), &Limits::default()),
            Some(SceneId::from("b"))
        );
    }

    #[test]
    fn a_lead_below_the_margin_does_not_switch() {
        let program = SceneId::from("a");
        let limits = Limits::default();
        assert_eq!(
            decide(
                &[score("a", 0.3), score("b", 0.44)],
                Some(&program),
                at(9000, None),
                &limits
            ),
            None
        );
        assert_eq!(
            decide(
                &[score("a", 0.3), score("b", 0.45)],
                Some(&program),
                at(9000, None),
                &limits
            ),
            Some(SceneId::from("b"))
        );
    }

    #[test]
    fn a_tie_goes_to_the_earlier_scene_and_the_best_scene_on_program_stays() {
        let limits = Limits::default();
        let tie = [score("a", 0.5), score("b", 0.5)];
        assert_eq!(
            decide(&tie, Some(&SceneId::from("x")), at(0, None), &limits),
            Some(SceneId::from("a"))
        );
        assert_eq!(decide(&tie, Some(&SceneId::from("a")), at(0, None), &limits), None);
        assert_eq!(decide(&tie, Some(&SceneId::from("b")), at(9000, None), &limits), None);
    }
}
