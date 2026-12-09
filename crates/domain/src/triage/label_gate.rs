//! Who may move an issue to [`Stage::Ready`] across trackers.

use crate::config::TrackerKind;
use crate::labels::EgregoreLabel;
use crate::ports::Stage;

/// The login GitHub gives issue triage, which applies labels with a workflow's `GITHUB_TOKEN`.
pub const ISSUE_TRIAGE_LOGIN: &str = "github-actions[bot]";

/// Returns whether `applier` may mark an issue ready on GitHub: only `maintainer` or issue triage may.
/// GitHub logins ignore case.
#[must_use]
pub fn may_mark_ready(applier: &str, maintainer: &str) -> bool {
    may_mark_ready_on(applier, maintainer, TrackerKind::GitHub)
}

/// Returns whether `actor` may move an issue to `Ready` on `tracker`.
///
/// The maintainer may always move an issue to `Ready`. On GitHub, `github-actions[bot]` (issue triage) may as well.
/// Every other actor, including the agent identity, is untrusted.
#[must_use]
pub fn may_mark_ready_on(actor: &str, maintainer: &str, tracker: TrackerKind) -> bool {
    actor.eq_ignore_ascii_case(maintainer) || (tracker == TrackerKind::GitHub && actor == ISSUE_TRIAGE_LOGIN)
}

/// A label applied to an issue, who applied it, and who maintains the repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppliedLabel<'a> {
    pub label: EgregoreLabel,
    pub sender: &'a str,
    pub maintainer: &'a str,
}

impl AppliedLabel<'_> {
    /// Returns whether the maintainer applied the label. Logins ignore case.
    #[must_use]
    pub fn by_maintainer(&self) -> bool {
        self.sender.eq_ignore_ascii_case(self.maintainer)
    }
}

/// What egregore does about an issue reaching [`Stage::Ready`] (or another label being applied).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageGate {
    /// The transition stands without further writes (for example, issue triage moving the issue to `Ready`).
    Allow,
    /// The maintainer moved the issue to `Ready`, skipping triage; strip any other stage labels to keep one stage.
    AllowMaintainerSkip,
    /// An unauthorized actor moved the issue to `Ready`; revert it to `target` and post `note`.
    Revert { target: Stage, note: String },
}

/// Decides whether a move to [`Stage::Ready`] by `actor` stands or must be reverted to `previous`.
///
/// Falls back to [`Stage::Triage`] when `previous` is absent or is not a pre-ready stage.
#[must_use]
pub fn gate_ready_transition(
    actor: Option<&str>,
    maintainer: &str,
    previous: Option<Stage>,
    tracker: TrackerKind,
) -> StageGate {
    match actor {
        Some(who) if who.eq_ignore_ascii_case(maintainer) => StageGate::AllowMaintainerSkip,
        Some(who) if tracker == TrackerKind::GitHub && who == ISSUE_TRIAGE_LOGIN => StageGate::Allow,
        other => {
            let target = revert_target(previous);
            let who = other.unwrap_or("an unknown actor");
            let note = format!(
                "Only the maintainer or issue triage may move an issue to ready. `{who}` moved this issue to ready, \
                 so egregore reverted it to `{}`.",
                target.as_str()
            );
            StageGate::Revert { target, note }
        }
    }
}

/// Decides what egregore does when `applied` arrives on an issue whose prior stage was `previous`.
#[must_use]
pub fn gate_issue_label(applied: AppliedLabel<'_>, previous: Option<Stage>, tracker: TrackerKind) -> StageGate {
    match applied.label {
        EgregoreLabel::Implementation => {
            gate_ready_transition(Some(applied.sender), applied.maintainer, previous, tracker)
        }
        EgregoreLabel::Triage
        | EgregoreLabel::UnderSpecified
        | EgregoreLabel::InProgress
        | EgregoreLabel::Review
        | EgregoreLabel::Duplicate
        | EgregoreLabel::AwaitingDecision => StageGate::Allow,
    }
}

const fn revert_target(previous: Option<Stage>) -> Stage {
    match previous {
        Some(Stage::UnderSpecified) => Stage::UnderSpecified,
        Some(Stage::Triage | Stage::Ready | Stage::InProgress | Stage::Closed) | None => Stage::Triage,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AppliedLabel, ISSUE_TRIAGE_LOGIN, StageGate, gate_issue_label, gate_ready_transition, may_mark_ready_on,
    };
    use crate::config::TrackerKind;
    use crate::labels::EgregoreLabel;
    use crate::ports::Stage;

    fn applied(label: EgregoreLabel, sender: &str, previous: Option<Stage>) -> StageGate {
        gate_issue_label(AppliedLabel { label, sender, maintainer: "xarillian" }, previous, TrackerKind::GitHub)
    }

    #[test]
    fn maintainer_implementation_label_skips_triage_whatever_its_case() {
        assert_eq!(
            applied(EgregoreLabel::Implementation, "xarillian", Some(Stage::Triage)),
            StageGate::AllowMaintainerSkip
        );
        assert_eq!(
            applied(EgregoreLabel::Implementation, "Xarillian", Some(Stage::Triage)),
            StageGate::AllowMaintainerSkip
        );
    }

    #[test]
    fn issue_triage_implementation_label_stays_on_github_only() {
        assert_eq!(applied(EgregoreLabel::Implementation, ISSUE_TRIAGE_LOGIN, Some(Stage::Triage)), StageGate::Allow);
        assert!(!may_mark_ready_on(ISSUE_TRIAGE_LOGIN, "xarillian", TrackerKind::GitLab));
        assert!(!may_mark_ready_on(ISSUE_TRIAGE_LOGIN, "xarillian", TrackerKind::Linear));
    }

    #[test]
    fn agent_or_other_actor_moving_to_ready_reverts_to_previous_stage_and_names_them() {
        let gate = applied(EgregoreLabel::Implementation, "egregore-servitor[bot]", Some(Stage::UnderSpecified));
        let StageGate::Revert { target, note } = gate else { panic!("expected revert, got {gate:?}") };

        assert_eq!(target, Stage::UnderSpecified);
        assert!(note.contains("`egregore-servitor[bot]`"), "{note}");
        assert!(note.contains("`under-specified`"), "{note}");
    }

    #[test]
    fn revert_defaults_to_triage_without_a_prior_stage() {
        let gate = gate_ready_transition(Some("mallory"), "xarillian", None, TrackerKind::Linear);
        let StageGate::Revert { target, note } = gate else { panic!("expected revert, got {gate:?}") };

        assert_eq!(target, Stage::Triage);
        assert!(note.contains("`mallory`"), "{note}");
    }

    #[test]
    fn a_user_named_like_the_triage_bot_without_its_suffix_is_reverted() {
        assert!(matches!(
            applied(EgregoreLabel::Implementation, "github-actions", Some(Stage::Triage)),
            StageGate::Revert { .. }
        ));
    }

    #[test]
    fn other_labels_stay_whoever_applies_them() {
        assert_eq!(applied(EgregoreLabel::Triage, "mallory", None), StageGate::Allow);
        assert_eq!(applied(EgregoreLabel::Duplicate, "mallory", None), StageGate::Allow);
    }
}
