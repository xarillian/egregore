use std::collections::{BTreeMap, BTreeSet};

use crate::ports::{ClosedPullRequest, IssueId, LabelActor, LabelChangeKind, ProjectMirrorState, RepoId, WatchedState};

use super::*;

/// Issue or pull request whose labels changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LabelSubject {
    Issue(IssueId),
    PullRequest(u64),
}

/// Label applied to or removed from a tracked issue or pull request since the previous pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelChange {
    pub subject: LabelSubject,
    pub label: String,
    pub change: LabelChangeKind,
    /// `None` when the forge does not report who changed the label.
    pub actor: Option<String>,
}

/// Changes detected for one repository between the previous persisted mirror and the current snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectDiff {
    pub repo: RepoId,
    pub closed_prs: Vec<ClosedPullRequest>,
    pub label_changes: Vec<LabelChange>,
    /// Issues, by display form, that were listed in the previous pass and are no longer listed.
    pub unlisted_issues: Vec<String>,
}

/// Typed transition set across all repositories computed once per pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorldDiff {
    pub projects: Vec<ProjectDiff>,
}

impl WorldDiff {
    /// Derives typed transitions by comparing `snapshot` against `previous` persisted mirror state.
    #[must_use]
    pub fn compute(previous: &BTreeMap<RepoId, ProjectMirrorState>, snapshot: &WorldSnapshot) -> Self {
        let projects =
            snapshot.projects.iter().map(|project| project_diff(previous.get(&project.repo), project)).collect();
        Self { projects }
    }
}

fn project_diff(previous: Option<&ProjectMirrorState>, project: &ProjectWorld) -> ProjectDiff {
    let (label_changes, unlisted_issues) = match previous.and_then(|state| state.watched.as_ref()) {
        Some(watched) => (
            issue_label_changes(watched, project).into_iter().chain(pr_label_changes(watched, project)).collect(),
            unlisted_issues(watched, project),
        ),
        None => (Vec::new(), Vec::new()),
    };
    ProjectDiff {
        repo: project.repo.clone(),
        closed_prs: project.closed_prs.as_ref().cloned().unwrap_or_default(),
        label_changes,
        unlisted_issues,
    }
}

fn issue_label_changes(watched: &WatchedState, project: &ProjectWorld) -> Vec<LabelChange> {
    let Some(issues) = project.issues.as_ref() else {
        return Vec::new();
    };
    issues
        .iter()
        .flat_map(|issue| {
            let before = watched.issue_labels.get(&issue.issue_id.to_string()).map_or(&[][..], Vec::as_slice);
            label_diff(&LabelSubject::Issue(issue.issue_id.clone()), before, &issue.labels, &issue.label_actors)
        })
        .collect()
}

fn pr_label_changes(watched: &WatchedState, project: &ProjectWorld) -> Vec<LabelChange> {
    let Some(open_prs) = project.open_prs.as_ref() else {
        return Vec::new();
    };
    open_prs
        .iter()
        .flat_map(|pr| {
            let before = watched.pr_labels.get(&pr.number).map_or(&[][..], Vec::as_slice);
            label_diff(&LabelSubject::PullRequest(pr.number), before, &pr.labels, &pr.label_actors)
        })
        .collect()
}

/// Lists labels in `before` but not `after` as removed, then labels in `after` but not `before` as added.
fn label_diff(subject: &LabelSubject, before: &[String], after: &[String], actors: &[LabelActor]) -> Vec<LabelChange> {
    let removed = before.iter().filter(|label| !after.contains(label)).map(|label| (label, LabelChangeKind::Removed));
    let added = after.iter().filter(|label| !before.contains(label)).map(|label| (label, LabelChangeKind::Added));
    removed
        .chain(added)
        .map(|(label, change)| LabelChange {
            subject: subject.clone(),
            label: label.clone(),
            change,
            actor: actors.iter().find(|a| a.label == *label && a.change == change).map(|a| a.actor.clone()),
        })
        .collect()
}

/// Lists baseline issues missing from this pass's listing. Closing an issue and removing its last stage label both drop
/// it from the listing, and the daemon cannot tell which happened.
fn unlisted_issues(watched: &WatchedState, project: &ProjectWorld) -> Vec<String> {
    let Some(issues) = project.issues.as_ref() else {
        return Vec::new();
    };
    let listed: BTreeSet<String> = issues.iter().map(|issue| issue.issue_id.to_string()).collect();
    watched.issue_labels.keys().filter(|key| !listed.contains(*key)).cloned().collect()
}
