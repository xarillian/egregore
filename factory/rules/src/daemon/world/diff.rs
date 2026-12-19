use std::collections::{BTreeMap, BTreeSet};

use crate::ports::{
    ClosedPullRequest, HeadCi, IssueId, LabelActor, LabelChangeKind, ObservedPr, OpenPullRequest, ProjectMirrorState,
    RepoId, StatusVerdict, TerminalInfo, WatchedState,
};
use crate::triage::review_rules::linked_issue_number;

use super::*;

/// What a pull request's earlier CI state says about its current head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CiBaseline {
    /// The pull request was not in the previous pass, so there is nothing to compare against.
    Unseen,
    /// The head moved, so the earlier state belongs to another commit.
    OtherHead,
    /// The CI summary key the same head had in the previous pass.
    Head(String),
}

/// Pull request whose head CI state changed since the previous pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrCiChange {
    pub pr_number: u64,
    pub head_sha: String,
    pub head_ref: String,
    pub previous: CiBaseline,
    pub current: HeadCi,
}

/// Pull request that a pass saw open for the first time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrOpened {
    pub pr_number: u64,
    pub head_ref: String,
    pub head_sha: String,
    /// The issue the pull request closes, when its body or branch names one.
    pub issue: Option<u64>,
}

/// Pull request whose head commit changed since the previous pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrHeadMoved {
    pub pr_number: u64,
    pub from: String,
    pub to: String,
}

/// Pull request whose `Review triage` status changed since the previous pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrTriageChange {
    pub pr_number: u64,
    pub head_sha: String,
    pub head_ref: String,
    pub previous: Option<StatusVerdict>,
    pub current: Option<StatusVerdict>,
}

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

/// Agent terminal that went idle, done, or into error since the previous pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentStatusChange {
    pub address: String,
    pub stage: Option<String>,
    /// The issue (`#11`) or pull request (`pull request #9`) the agent works on.
    pub work: Option<String>,
    pub state: String,
    pub message: Option<String>,
}

/// Changes detected for one repository between the previous persisted mirror and the current snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectDiff {
    pub repo: RepoId,
    pub closed_prs: Vec<ClosedPullRequest>,
    pub opened_prs: Vec<PrOpened>,
    pub moved_heads: Vec<PrHeadMoved>,
    pub ci_changed: Vec<PrCiChange>,
    pub triage_changed: Vec<PrTriageChange>,
    pub label_changes: Vec<LabelChange>,
    /// Issues, by display form, that were listed in the previous pass and are no longer listed.
    pub unlisted_issues: Vec<String>,
    pub agent_changes: Vec<AgentStatusChange>,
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
        let projects = snapshot
            .projects
            .iter()
            .map(|project| {
                let prior = previous.get(&project.repo);
                project_diff(prior, project, &snapshot.terminals)
            })
            .collect();
        Self { projects }
    }
}

fn project_diff(
    previous: Option<&ProjectMirrorState>,
    project: &ProjectWorld,
    terminals: &[TerminalInfo],
) -> ProjectDiff {
    let closed_prs = project.closed_prs.as_ref().cloned().unwrap_or_default();
    let watched = previous.and_then(|state| state.watched.as_ref());
    let mut opened_prs = Vec::new();
    let mut moved_heads = Vec::new();
    let mut ci_changed = Vec::new();
    let mut triage_changed = Vec::new();

    if let Some(open_prs) = project.open_prs.as_ref() {
        for pr in open_prs {
            let prior_pr = previous.and_then(|state| state.observed_prs.iter().find(|obs| obs.number == pr.number));
            if watched.is_some_and(|watched| !watched.pr_labels.contains_key(&pr.number)) {
                opened_prs.push(opened(pr));
            }
            if let Some(obs) = prior_pr.filter(|obs| obs.head_sha != pr.head_sha) {
                moved_heads.push(PrHeadMoved {
                    pr_number: pr.number,
                    from: obs.head_sha.clone(),
                    to: pr.head_sha.clone(),
                });
            }
            let ci_key = pr.ci.summary_key();
            let baseline = ci_baseline(prior_pr, pr);
            if baseline != Some(CiBaseline::Head(ci_key)) {
                ci_changed.push(PrCiChange {
                    pr_number: pr.number,
                    head_sha: pr.head_sha.clone(),
                    head_ref: pr.head_ref.clone(),
                    previous: baseline.unwrap_or(CiBaseline::Unseen),
                    current: pr.ci.clone(),
                });
            }
            if prior_pr.is_some_and(|obs| obs.review_triage != pr.review_triage || obs.head_sha != pr.head_sha)
                && pr.review_triage.is_some()
            {
                triage_changed.push(PrTriageChange {
                    pr_number: pr.number,
                    head_sha: pr.head_sha.clone(),
                    head_ref: pr.head_ref.clone(),
                    previous: prior_pr.and_then(|obs| obs.review_triage.clone()),
                    current: pr.review_triage.clone(),
                });
            }
        }
    }

    let (label_changes, unlisted_issues, agent_changes) = match watched {
        Some(watched) => (
            issue_label_changes(watched, project).into_iter().chain(pr_label_changes(watched, project)).collect(),
            unlisted_issues(watched, project),
            agent_changes(watched, &project.repo, terminals),
        ),
        None => (Vec::new(), Vec::new(), Vec::new()),
    };

    ProjectDiff {
        repo: project.repo.clone(),
        closed_prs,
        opened_prs,
        moved_heads,
        ci_changed,
        triage_changed,
        label_changes,
        unlisted_issues,
        agent_changes,
    }
}

fn opened(pr: &OpenPullRequest) -> PrOpened {
    PrOpened {
        pr_number: pr.number,
        head_ref: pr.head_ref.clone(),
        head_sha: pr.head_sha.clone(),
        issue: linked_issue_number(&pr.body, &pr.head_ref),
    }
}

fn ci_baseline(prior_pr: Option<&ObservedPr>, pr: &OpenPullRequest) -> Option<CiBaseline> {
    let obs = prior_pr?;
    Some(if obs.head_sha == pr.head_sha { CiBaseline::Head(obs.ci_key.clone()) } else { CiBaseline::OtherHead })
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

fn agent_changes(watched: &WatchedState, repo: &RepoId, terminals: &[TerminalInfo]) -> Vec<AgentStatusChange> {
    terminals
        .iter()
        .filter(|terminal| is_agent_of(terminal, repo))
        .filter(|terminal| {
            watched.agent_states.get(&terminal.address).is_some_and(|before| *before != terminal.status_state)
                && is_settled_status(&terminal.status_state)
        })
        .map(|terminal| AgentStatusChange {
            address: terminal.address.clone(),
            stage: terminal.labels.get(STAGE_LABEL).cloned(),
            work: agent_work(terminal),
            state: terminal.status_state.clone(),
            message: terminal.activity.status_message.clone(),
        })
        .collect()
}
