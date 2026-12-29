//! What a pull request head's `Lints` status means to the daemon: whether it lets the change merge, whether an agent
//! repairs it, and whether it waits for the operator.

use crate::config::ForgeKind;
use crate::daemon::world::{LintRequirement, ProjectWorld};
use crate::ports::{CommitStatus, OpenPullRequest};

/// Returns whether the maintainer approved `pr`'s head, which clears its lints.
#[must_use]
pub fn maintainer_approved(pr: &OpenPullRequest, forge: ForgeKind, maintainer: &str) -> bool {
    pr.approval.is_maintainer()
        || pr
            .review_triage
            .as_ref()
            .is_some_and(|v| v.is_maintainer_approval() && v.is_trusted_triage_status(forge, maintainer))
}

/// Returns `pr`'s `Lints` status when a trusted CI actor created it.
fn trusted_lints<'a>(pr: &'a OpenPullRequest, forge: ForgeKind, maintainer: &str) -> Option<&'a CommitStatus> {
    pr.lints.as_ref().filter(|status| status.verdict.is_trusted_triage_status(forge, maintainer))
}

/// Returns whether `pr`'s lints let it merge with no approval: a trusted `Lints` status passed, or none is posted and
/// `requirement` waits for none.
#[must_use]
pub fn lints_passed(pr: &OpenPullRequest, forge: ForgeKind, maintainer: &str, requirement: LintRequirement) -> bool {
    trusted_lints(pr, forge, maintainer)
        .map_or(requirement == LintRequirement::NotRequired, |status| status.verdict.passed())
}

/// Returns whether `pr`'s lints let it merge: they passed, or a maintainer approval of the head clears them.
#[must_use]
pub fn lints_clear(pr: &OpenPullRequest, forge: ForgeKind, maintainer: &str, requirement: LintRequirement) -> bool {
    lints_passed(pr, forge, maintainer, requirement) || maintainer_approved(pr, forge, maintainer)
}

/// Returns `pr`'s trusted `Lints` status when it did not pass and no approval of the head clears it.
#[must_use]
pub fn uncleared_lints<'a>(pr: &'a OpenPullRequest, forge: ForgeKind, maintainer: &str) -> Option<&'a CommitStatus> {
    trusted_lints(pr, forge, maintainer)
        .filter(|status| !status.verdict.passed() && !maintainer_approved(pr, forge, maintainer))
}

impl ProjectWorld {
    /// Returns [`uncleared_lints`] of `pr` in this project.
    #[must_use]
    pub fn uncleared_lints<'a>(&self, pr: &'a OpenPullRequest) -> Option<&'a CommitStatus> {
        uncleared_lints(pr, self.forge, &self.maintainer)
    }

    /// Returns whether `pr`'s `Lints` status, approved or not, keeps its pipeline from passing. A GitLab pipeline
    /// counts the statuses posted on it, so only the run an approval starts clears one.
    #[must_use]
    pub fn lints_hold_pipeline(&self, pr: &OpenPullRequest) -> bool {
        self.forge == ForgeKind::GitLab
            && trusted_lints(pr, self.forge, &self.maintainer).is_some_and(|status| !status.verdict.passed())
    }

    /// Returns [`lints_clear`] of `pr` in this project.
    #[must_use]
    pub fn lints_clear(&self, pr: &OpenPullRequest) -> bool {
        lints_clear(pr, self.forge, &self.maintainer, self.lints)
    }
}
