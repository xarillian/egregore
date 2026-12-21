use std::collections::BTreeSet;

use crate::config::TrackerKind;
use crate::daemon::QueuedIssue;
use crate::daemon::effect::Intent;
use crate::daemon::world::{Observed, ProjectWorld, WorldView};
use crate::ports::{ClosedPullRequest, IssueId, OpenPullRequest, Stage};
use crate::triage::review_rules::linked_issue_number;

use super::Reconciler;

/// Returns an issue to its pickup stage when the pull request closing it closes unmerged, reclaims it on reopen, and
/// moves it to review while its pull request is open on a tracker that holds a review stage.
#[derive(Debug, Clone, Copy, Default)]
pub struct IssueReturn;

impl Reconciler for IssueReturn {
    fn name(&self) -> &'static str {
        "issue return"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let mut intents = Vec::new();
        for project in &world.snapshot.projects {
            let Observed::Fresh(issues) = &project.issues else {
                continue;
            };
            let mut moved = BTreeSet::new();
            if let Observed::Fresh(closed_prs) = &project.closed_prs {
                intents.extend(return_intents(project, issues, closed_prs, &mut moved));
            }
            if let Observed::Fresh(open_prs) = &project.open_prs {
                intents.extend(reclaim_intents(world, project, issues, open_prs, &mut moved));
                if project.tracker.holds(Stage::InReview) {
                    intents.extend(review_intents(project, issues, open_prs, &moved));
                }
            }
        }
        intents
    }
}

/// Returns the issues of pull requests closed unmerged, skipping an issue that a merged pull request in the same batch
/// closes, because claim release takes care of it once it closes.
fn return_intents(
    project: &ProjectWorld,
    issues: &[QueuedIssue],
    closed_prs: &[ClosedPullRequest],
    moved: &mut BTreeSet<IssueId>,
) -> Vec<Intent> {
    let merging: BTreeSet<&IssueId> = closed_prs
        .iter()
        .filter(|pr| pr.merged)
        .filter_map(|pr| linked_issue(issues, project.tracker, &pr.body, &pr.head_ref))
        .map(|issue| &issue.issue_id)
        .collect();
    let mut intents = Vec::new();
    for pr in closed_prs.iter().filter(|pr| !pr.merged) {
        let Some(issue) = linked_issue(issues, project.tracker, &pr.body, &pr.head_ref) else {
            continue;
        };
        if merging.contains(&issue.issue_id) || !issue.stage.is_claimed() || !moved.insert(issue.issue_id.clone()) {
            continue;
        }
        let to = return_stage(issue, project.tracker);
        intents.push(Intent::return_issue(project.repo.clone(), issue.issue_id.clone(), pr, to));
    }
    intents
}

/// Returns the stage a returned issue goes to: its tracker's pickup stage, unless a GitLab issue also carries a human
/// stage label, which then holds it.
fn return_stage(issue: &QueuedIssue, tracker: TrackerKind) -> Stage {
    if tracker.triages_at_pickup() {
        return tracker.pickup_stage();
    }
    let carries =
        |stage: Stage| stage.label().is_some_and(|label| issue.labels.iter().any(|name| name == label.name()));
    [Stage::UnderSpecified, Stage::Triage].into_iter().find(|stage| carries(*stage)).unwrap_or(tracker.pickup_stage())
}

/// Reclaims the unclaimed issues of reopened pull requests whose earlier close returned the issue.
fn reclaim_intents(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    issues: &[QueuedIssue],
    open_prs: &[OpenPullRequest],
    moved: &mut BTreeSet<IssueId>,
) -> Vec<Intent> {
    let repo = &project.repo;
    let mut intents = Vec::new();
    for pr in open_prs {
        let returns = world.returns_of(repo, pr.number);
        if returns == 0 {
            continue;
        }
        let Some(issue) = linked_issue(issues, project.tracker, &pr.body, &pr.head_ref) else {
            continue;
        };
        if !project.tracker.pickup_stages().contains(&issue.stage)
            || world.is_issue_claimed(repo, &issue.issue_id)
            || !moved.insert(issue.issue_id.clone())
        {
            continue;
        }
        intents.push(Intent::reclaim_issue(repo.clone(), issue.issue_id.clone(), pr.number, returns));
    }
    intents
}

/// Moves each in-progress issue whose pull request is open to review, unless this pass already moved it. A reclaimed
/// issue therefore reaches review on the next pass.
fn review_intents(
    project: &ProjectWorld,
    issues: &[QueuedIssue],
    open_prs: &[OpenPullRequest],
    moved: &BTreeSet<IssueId>,
) -> Vec<Intent> {
    let mut reviewed = BTreeSet::new();
    open_prs
        .iter()
        .filter_map(|pr| Some((pr.number, linked_issue(issues, project.tracker, &pr.body, &pr.head_ref)?)))
        .filter(|(_, issue)| {
            issue.stage == Stage::InProgress
                && !moved.contains(&issue.issue_id)
                && reviewed.insert(issue.issue_id.clone())
        })
        .map(|(pr_number, issue)| Intent::review_issue(project.repo.clone(), issue.issue_id.clone(), pr_number))
        .collect()
}

/// Finds the open issue a pull request closes. Linear issues never match, because Linear's own workflow states already
/// move them when a pull request closes.
fn linked_issue<'i>(
    issues: &'i [QueuedIssue],
    tracker: TrackerKind,
    body: &str,
    head_ref: &str,
) -> Option<&'i QueuedIssue> {
    let linked = IssueId::from_number(tracker, linked_issue_number(body, head_ref)?)?;
    issues.iter().find(|issue| issue.issue_id == linked)
}
