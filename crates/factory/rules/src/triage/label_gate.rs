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

/// Returns the stage that a move to [`Stage::Ready`] by an untrusted `actor` is reverted to, and the note that says why.
///
/// Falls back to [`Stage::Triage`] when `previous` is absent or is not a pre-ready stage.
#[must_use]
pub fn revert_ready(actor: &str, previous: Option<Stage>) -> (Stage, String) {
    let target = revert_target(previous);
    let note = format!(
        "Only the maintainer may move an issue to ready. `{actor}` moved this issue to ready, so egregore reverted it \
         to `{}`.",
        target.as_str()
    );
    (target, note)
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
    use super::{may_mark_ready, revert_ready};
    use crate::ports::Stage;

    #[test]
    fn the_maintainer_may_mark_an_issue_ready_whatever_the_case_of_their_login() {
        assert!(may_mark_ready("xarillian", "xarillian"));
        assert!(may_mark_ready("Xarillian", "xarillian"));
    }

    #[test]
    fn the_triage_bot_is_no_longer_trusted_to_mark_an_issue_ready() {
        assert!(!may_mark_ready("github-actions[bot]", "xarillian"));
    }

    #[test]
    fn agent_or_other_actor_moving_to_ready_reverts_to_previous_stage_and_names_them() {
        let (target, note) = revert_ready("egregore-servitor[bot]", Some(Stage::UnderSpecified));

        assert_eq!(target, Stage::UnderSpecified);
        assert!(note.contains("`egregore-servitor[bot]`"), "{note}");
        assert!(note.contains("`under-specified`"), "{note}");
    }

    #[test]
    fn revert_defaults_to_triage_without_a_prior_stage() {
        let (target, note) = revert_ready("mallory", None);

        assert_eq!(target, Stage::Triage);
        assert!(note.contains("`mallory`"), "{note}");
    }
}
