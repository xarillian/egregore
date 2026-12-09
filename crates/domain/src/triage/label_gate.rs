//! Who may move an issue to [`Stage::Ready`] on the trackers that store it.

use crate::ports::Stage;

/// Returns whether `actor` may move an issue to `Ready`: only `maintainer` may. Logins ignore case.
///
/// Every other actor, including the agent identity, is untrusted. GitHub stores no ready stage, so this applies to GitLab
/// and Linear.
#[must_use]
pub fn may_mark_ready(actor: &str, maintainer: &str) -> bool {
    actor.eq_ignore_ascii_case(maintainer)
}

/// What egregore does about an issue reaching [`Stage::Ready`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageGate {
    /// The maintainer moved the issue to `Ready`, so the move stands.
    Allow,
    /// An unauthorized actor moved the issue to `Ready`; revert it to `target` and post `note`.
    Revert { target: Stage, note: String },
}

/// Decides whether a move to [`Stage::Ready`] by `actor` stands or must be reverted to `previous`.
///
/// Falls back to [`Stage::Triage`] when `previous` is absent or is not a pre-ready stage.
#[must_use]
pub fn gate_ready_transition(actor: Option<&str>, maintainer: &str, previous: Option<Stage>) -> StageGate {
    match actor {
        Some(who) if may_mark_ready(who, maintainer) => StageGate::Allow,
        other => {
            let target = revert_target(previous);
            let who = other.unwrap_or("an unknown actor");
            let note = format!(
                "Only the maintainer may move an issue to ready. `{who}` moved this issue to ready, so egregore \
                 reverted it to `{}`.",
                target.as_str()
            );
            StageGate::Revert { target, note }
        }
    }
}

const fn revert_target(previous: Option<Stage>) -> Stage {
    match previous {
        Some(Stage::UnderSpecified) => Stage::UnderSpecified,
        Some(Stage::Triage | Stage::Ready | Stage::InProgress | Stage::InReview | Stage::Closed) | None => {
            Stage::Triage
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{StageGate, gate_ready_transition, may_mark_ready};
    use crate::ports::Stage;

    #[test]
    fn the_maintainer_moving_an_issue_to_ready_stands_whatever_the_case_of_their_login() {
        assert_eq!(gate_ready_transition(Some("xarillian"), "xarillian", Some(Stage::Triage)), StageGate::Allow);
        assert_eq!(gate_ready_transition(Some("Xarillian"), "xarillian", Some(Stage::Triage)), StageGate::Allow);
    }

    #[test]
    fn the_triage_bot_is_no_longer_trusted_to_mark_an_issue_ready() {
        assert!(!may_mark_ready("github-actions[bot]", "xarillian"));
    }

    #[test]
    fn agent_or_other_actor_moving_to_ready_reverts_to_previous_stage_and_names_them() {
        let gate = gate_ready_transition(Some("egregore-servitor[bot]"), "xarillian", Some(Stage::UnderSpecified));
        let StageGate::Revert { target, note } = gate else { panic!("expected revert, got {gate:?}") };

        assert_eq!(target, Stage::UnderSpecified);
        assert!(note.contains("`egregore-servitor[bot]`"), "{note}");
        assert!(note.contains("`under-specified`"), "{note}");
    }

    #[test]
    fn revert_defaults_to_triage_without_a_prior_stage() {
        let gate = gate_ready_transition(Some("mallory"), "xarillian", None);
        let StageGate::Revert { target, note } = gate else { panic!("expected revert, got {gate:?}") };

        assert_eq!(target, Stage::Triage);
        assert!(note.contains("`mallory`"), "{note}");
    }
}
