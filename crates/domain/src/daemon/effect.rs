//! Primitive side effects emitted by reconcilers and idempotency keys tracked by the executor.

use crate::daemon::{CiRepairCandidate, DispatchPlan};
use crate::daemon_log::CleanupReason;
use crate::ports::{ClosedIssue, IssueId, ManagedWorktree, RepoId};

/// Effect kind used to count launch/claim episodes per issue.
pub const CLAIM: &str = "claim";

/// Unique key preventing an effect from running twice for the same underlying event, including after restarts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectKey {
    pub kind: &'static str,
    pub subject: String,
    pub event: String,
}

/// Agent launch parameters for either queued issue implementation or CI repair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchIntent {
    Issue(DispatchPlan),
    CiRepair { candidate: CiRepairCandidate, harness: String, model: String, effort: String },
}

/// Primitive port mutation executed by the daemon pass executor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    RemoveWorktree { worktree: ManagedWorktree, reason: CleanupReason, terminals: Vec<String> },
    LaunchAgent(Box<LaunchIntent>),
    ClaimIssue { issue_id: IssueId },
    RemoveIssueLabels { issue_id: IssueId, labels: Vec<String> },
    RecordPause { failed_run_url: String },
}

/// Effect targeted at one repository with an optional idempotency key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Intent {
    pub repo: RepoId,
    pub key: Option<EffectKey>,
    pub effect: Effect,
}

impl Intent {
    /// Constructs a worktree-removal intent keyed by the worktree's head commit.
    #[must_use]
    pub fn remove_worktree(
        repo: RepoId,
        worktree: ManagedWorktree,
        reason: CleanupReason,
        terminals: Vec<String>,
    ) -> Self {
        let key = EffectKey {
            kind: "remove-worktree",
            subject: worktree.path.display().to_string(),
            event: format!("at {}", worktree.head),
        };
        Self { repo, key: Some(key), effect: Effect::RemoveWorktree { worktree, reason, terminals } }
    }

    /// Constructs a red-branch pause intent keyed by the failing default-branch CI run URL.
    #[must_use]
    pub fn record_pause(repo: RepoId, failed_run_url: String) -> Self {
        let key = EffectKey { kind: "pause", subject: repo.to_string(), event: failed_run_url.clone() };
        Self { repo, key: Some(key), effect: Effect::RecordPause { failed_run_url } }
    }

    /// Constructs a CI-repair launch intent keyed by pull request, head SHA, and attempt number.
    #[must_use]
    pub fn repair_ci(candidate: CiRepairCandidate, harness: String, model: String, effort: String) -> Self {
        let repo = candidate.repo.clone();
        let key = EffectKey {
            kind: "repair",
            subject: format!("{repo} pull request {}", candidate.pr_number),
            event: format!("{} attempt {}", candidate.head_sha, candidate.attempt),
        };
        Self {
            repo,
            key: Some(key),
            effect: Effect::LaunchAgent(Box::new(LaunchIntent::CiRepair { candidate, harness, model, effort })),
        }
    }

    /// Constructs an issue-implementation launch intent keyed by issue and dispatch episode.
    #[must_use]
    pub fn launch_issue(plan: DispatchPlan, episode: u64) -> Self {
        let repo = plan.issue.repo.clone();
        let key = EffectKey {
            kind: "launch",
            subject: issue_subject(&repo, &plan.issue.issue_id),
            event: format!("episode {episode}"),
        };
        Self { repo, key: Some(key), effect: Effect::LaunchAgent(Box::new(LaunchIntent::Issue(plan))) }
    }

    /// Constructs an issue-claim intent keyed by issue and dispatch episode.
    #[must_use]
    pub fn claim_issue(repo: RepoId, issue_id: IssueId, episode: u64) -> Self {
        let key =
            EffectKey { kind: CLAIM, subject: issue_subject(&repo, &issue_id), event: format!("episode {episode}") };
        Self { repo, key: Some(key), effect: Effect::ClaimIssue { issue_id } }
    }

    /// Constructs a closed-issue label release intent keyed by issue and close timestamp.
    #[must_use]
    pub fn release_issue(repo: RepoId, issue: ClosedIssue) -> Self {
        let key = EffectKey {
            kind: "release",
            subject: issue_subject(&repo, &issue.id),
            event: format!("closed at {}", issue.closed_at),
        };
        Self { repo, key: Some(key), effect: Effect::RemoveIssueLabels { issue_id: issue.id, labels: issue.labels } }
    }
}

/// Formats `repo` and `issue_id` as the ledger subject string for issue-scoped effects.
#[must_use]
pub fn issue_subject(repo: &RepoId, issue_id: &IssueId) -> String {
    format!("{repo} {issue_id}")
}
