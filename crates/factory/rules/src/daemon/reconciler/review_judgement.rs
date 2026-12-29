//! Has the daemon judge each pull request head whose CI passed, and post the verdicts it stored.

use crate::daemon::effect::Intent;
use crate::daemon::world::{HoldRelease, ProjectWorld, WorldView};
use crate::ports::{HeadCi, OpenPullRequest, StatusVerdict};

use super::Reconciler;

/// Judges at most one head of each project in a pass, the lowest pull request number first, where review triage runs in
/// the daemon. A head it failed to judge goes behind the others that are due.
///
/// Also posts each stored verdict that the forge does not show, so a failed post is tried again and a status that
/// someone else posted is replaced.
#[derive(Debug, Clone, Copy, Default)]
pub struct ReviewJudgement;

impl Reconciler for ReviewJudgement {
    fn name(&self) -> &'static str {
        "review judgement"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        world
            .snapshot
            .projects
            .iter()
            .flat_map(|project| [posts(project), next_judgement(world, project)].concat())
            .collect()
    }
}

/// What makes a head due for the daemon's judgement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JudgementCause {
    /// CI passed on a head that no verdict covers.
    CiPassed,
    /// The maintainer released the hold on the head.
    Released(HoldRelease),
}

/// Returns why the daemon has yet to judge `pr`, or `None` when it has judged the head, waits for CI, or leaves review
/// triage to the project's CI.
pub(crate) fn judgement_due(project: &ProjectWorld, pr: &OpenPullRequest) -> Option<JudgementCause> {
    let observed = project.head_reviews.as_ref()?.get(&pr.number)?;
    let ci_passed = pr.ci == HeadCi::Passed;
    match (&pr.review_triage, observed.release) {
        (None, _) => ci_passed.then_some(JudgementCause::CiPassed),
        (Some(verdict), _) if verdict.passed() => None,
        // An approval passes review triage whatever CI says.
        (Some(_), Some(HoldRelease::Approved)) => Some(JudgementCause::Released(HoldRelease::Approved)),
        (Some(_), Some(HoldRelease::Labelled)) => ci_passed.then_some(JudgementCause::Released(HoldRelease::Labelled)),
        (Some(_), None) => None,
    }
}

/// Returns each open pull request of `project` that still waits for a judgement the daemon failed to make, and the
/// reason of the last failure.
#[must_use]
pub fn failed_judgements<'a>(world: &WorldView<'a>, project: &'a ProjectWorld) -> Vec<(&'a OpenPullRequest, &'a str)> {
    let open_prs = project.open_prs.as_ref().map(Vec::as_slice).unwrap_or_default();
    open_prs
        .iter()
        .filter(|pr| judgement_due(project, pr).is_some())
        .filter_map(|pr| Some((pr, world.failed_judgement(&project.repo, pr)?.reason.as_str())))
        .collect()
}

fn next_judgement(world: &WorldView<'_>, project: &ProjectWorld) -> Vec<Intent> {
    let open_prs = project.open_prs.as_ref().map(Vec::as_slice).unwrap_or_default();
    open_prs
        .iter()
        .filter_map(|pr| Some((pr, judgement_due(project, pr)?)))
        .min_by_key(|(pr, _)| (world.failed_judgement(&project.repo, pr).map(|failed| failed.failed_at), pr.number))
        .map(|(pr, cause)| Intent::judge_review(project.repo.clone(), pr.number, pr.head_sha.clone(), cause))
        .into_iter()
        .collect()
}

fn posts(project: &ProjectWorld) -> Vec<Intent> {
    let Some(reviews) = project.head_reviews.as_ref() else {
        return Vec::new();
    };
    let open_prs = project.open_prs.as_ref().map(Vec::as_slice).unwrap_or_default();
    open_prs
        .iter()
        .filter_map(|pr| {
            let stored = pr.review_triage.as_ref()?;
            let posted = reviews.get(&pr.number)?.posted.as_ref();
            let shown = posted.is_some_and(|posted| shows(posted, stored));
            // A due judgement replaces the verdict, and posts the new one.
            let settled = judgement_due(project, pr).is_none();
            (settled && !shown).then(|| {
                Intent::post_review_verdict(project.repo.clone(), pr.number, pr.head_sha.clone(), stored.clone())
            })
        })
        .collect()
}

/// Returns whether `posted` tells people what `stored` says. Forges differ in the word for a state, so only whether each
/// passed counts.
fn shows(posted: &StatusVerdict, stored: &StatusVerdict) -> bool {
    posted.passed() == stored.passed() && posted.description == stored.description
}
