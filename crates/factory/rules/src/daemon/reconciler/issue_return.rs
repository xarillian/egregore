use std::collections::BTreeSet;

use crate::daemon::QueuedIssue;
use crate::daemon::effect::Intent;
use crate::daemon::work_state::{issue_of_closed_pull_request, issue_of_pull_request};
use crate::daemon::world::{Observed, ProjectWorld, WorldView};
use crate::ports::{ClosedPullRequest, IssueId, OpenPullRequest, Stage};

use super::Reconciler;

/// Moves an issue to the backlog when the pull request closing it closes unmerged, reclaims it on reopen, and moves it to
/// review while its pull request is open on a tracker that holds a review stage. An issue in the backlog waits until the
/// operator offers it again.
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
                intents.extend(return_intents(world, project, issues, closed_prs, &mut moved));
            }
            if let Observed::Fresh(open_prs) = &project.open_prs {
                intents.extend(reclaim_intents(world, project, issues, open_prs, &mut moved));
                if project.tracker.holds(Stage::InReview) {
                    intents.extend(review_intents(world, project, issues, open_prs, &moved));
                }
            }
        }
        intents
    }
}

/// Returns the issues of pull requests closed unmerged. Skips an issue that a merged pull request in the same batch
/// closes, because claim release takes care of it once it closes, and one whose work goes on in another pull request.
fn return_intents(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    issues: &[QueuedIssue],
    closed_prs: &[ClosedPullRequest],
    moved: &mut BTreeSet<IssueId>,
) -> Vec<Intent> {
    let merging: BTreeSet<IssueId> = closed_prs
        .iter()
        .filter(|pr| pr.merged)
        .filter_map(|pr| issue_of_closed_pull_request(world, project, pr))
        .collect();
    let open_prs = project.open_prs.as_ref().into_iter().flatten();
    let underway: BTreeSet<IssueId> = open_prs.filter_map(|pr| issue_of_pull_request(world, project, pr)).collect();
    let goes_on = |issue: &IssueId| merging.contains(issue) || underway.contains(issue);
    let mut intents = Vec::new();
    for pr in closed_prs.iter().filter(|pr| !pr.merged) {
        let returned = issue_of_closed_pull_request(world, project, pr);
        let Some(issue) = returned.and_then(|issue| listed(issues, &issue)) else {
            continue;
        };
        if goes_on(&issue.issue_id) || !issue.stage.is_claimed() || !moved.insert(issue.issue_id.clone()) {
            continue;
        }
        intents.push(Intent::return_issue(project.repo.clone(), issue.issue_id.clone(), pr));
    }
    intents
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
        let Some(issue) = issue_of_pull_request(world, project, pr) else {
            continue;
        };
        let is_unclaimed = match listed(issues, &issue) {
            Some(listed) => !listed.stage.is_claimed(),
            None => project.is_known_open(&issue),
        };
        if !is_unclaimed || world.is_issue_claimed(repo, &issue) || !moved.insert(issue.clone()) {
            continue;
        }
        intents.push(Intent::reclaim_issue(repo.clone(), issue, pr.number, returns));
    }
    intents
}

/// Moves each in-progress issue whose pull request is open to review, unless this pass already moved it. A reclaimed
/// issue therefore reaches review on the next pass.
fn review_intents(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    issues: &[QueuedIssue],
    open_prs: &[OpenPullRequest],
    moved: &BTreeSet<IssueId>,
) -> Vec<Intent> {
    let mut reviewed = BTreeSet::new();
    open_prs
        .iter()
        .filter_map(|pr| Some((pr.number, listed(issues, &issue_of_pull_request(world, project, pr)?)?)))
        .filter(|(_, issue)| {
            issue.stage == Stage::InProgress
                && !moved.contains(&issue.issue_id)
                && reviewed.insert(issue.issue_id.clone())
        })
        .map(|(pr_number, issue)| Intent::review_issue(project.repo.clone(), issue.issue_id.clone(), pr_number))
        .collect()
}

/// Returns the issues in the backlog that a reopened pull request may take back. The listing of open issues leaves the
/// backlog out, so the tracker has to say which of them are open.
#[must_use]
pub fn returned_issues_to_look_up(world: &WorldView<'_>, project: &ProjectWorld) -> BTreeSet<IssueId> {
    let issues = project.issues.as_slice();
    let open_prs = project.open_prs.as_ref().into_iter().flatten();
    open_prs
        .filter(|pr| world.returns_of(&project.repo, pr.number) > 0)
        .filter_map(|pr| issue_of_pull_request(world, project, pr))
        .filter(|issue| listed(issues, issue).is_none())
        .collect()
}

fn listed<'i>(issues: &'i [QueuedIssue], wanted: &IssueId) -> Option<&'i QueuedIssue> {
    issues.iter().find(|issue| issue.issue_id == *wanted)
}
