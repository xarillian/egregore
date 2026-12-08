//! What a watcher asks the daemon to do, and the key that keeps the daemon from doing it twice for the same event.

use crate::daemon::{CiRepairCandidate, DispatchPlan};
use crate::daemon_log::CleanupReason;
use crate::ports::{ClosedIssue, IssueId, ManagedWorktree, RepoId};

/// One change a watcher decided on, which only the pass's executor carries out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Removes a finished worktree, its branch, and the factory terminals still open in it.
    RemoveWorktree { repo: RepoId, worktree: ManagedWorktree, reason: CleanupReason, terminals: Vec<String> },
    /// Holds dispatch to a project while its default branch CI is red.
    PauseDispatch { repo: RepoId, failed_run_url: String },
    /// Launches an agent to repair a pull request's failed CI.
    RepairCi { candidate: CiRepairCandidate, harness: String, model: String, effort: String },
    /// Launches an agent on a ready issue. `episode` counts the times the issue was claimed before, so an issue sent
    /// back to the queue launches again.
    Launch { plan: DispatchPlan, episode: u64 },
    /// Marks an issue as claimed by the agent launched on it in the same `episode`.
    Claim { repo: RepoId, issue_id: IssueId, episode: u64 },
    /// Removes the factory stage labels from a closed issue.
    ReleaseIssue { repo: RepoId, issue: ClosedIssue },
}

/// Names one action on one event, such as the second repair of a head commit.
///
/// The ledger keeps every key the daemon applied, so a key seen again, in the same pass or after a restart, is
/// skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionKey {
    pub kind: &'static str,
    pub subject: String,
    pub event: String,
}

/// Kind of the action that claims an issue; its count on an issue tells which dispatch episode the issue is in.
pub const CLAIM: &str = "claim";

impl Action {
    /// Returns the repository the action changes.
    #[must_use]
    pub const fn repo(&self) -> &RepoId {
        match self {
            Self::RemoveWorktree { repo, .. }
            | Self::PauseDispatch { repo, .. }
            | Self::Claim { repo, .. }
            | Self::ReleaseIssue { repo, .. } => repo,
            Self::RepairCi { candidate, .. } => &candidate.repo,
            Self::Launch { plan, .. } => &plan.issue.repo,
        }
    }

    /// Returns the key naming this action on the event that prompted it.
    #[must_use]
    pub fn key(&self) -> ActionKey {
        match self {
            Self::RemoveWorktree { worktree, .. } => {
                key("remove-worktree", worktree.path.display().to_string(), format!("at {}", worktree.head))
            }
            Self::PauseDispatch { repo, failed_run_url } => key("pause", repo.to_string(), failed_run_url.clone()),
            Self::RepairCi { candidate, .. } => key(
                "repair",
                format!("{} pull request {}", candidate.repo, candidate.pr_number),
                format!("{} attempt {}", candidate.head_sha, candidate.attempt),
            ),
            Self::Launch { plan, episode } => {
                key("launch", issue_subject(&plan.issue.repo, &plan.issue.issue_id), episode_event(*episode))
            }
            Self::Claim { repo, issue_id, episode } => {
                key(CLAIM, issue_subject(repo, issue_id), episode_event(*episode))
            }
            Self::ReleaseIssue { repo, issue } => {
                key("release", issue_subject(repo, &issue.id), format!("closed at {}", issue.closed_at))
            }
        }
    }
}

/// Names an issue as the subject of an action key.
#[must_use]
pub fn issue_subject(repo: &RepoId, issue_id: &IssueId) -> String {
    format!("{repo} {issue_id}")
}

fn episode_event(episode: u64) -> String {
    format!("episode {episode}")
}

fn key(kind: &'static str, subject: String, event: String) -> ActionKey {
    ActionKey { kind, subject, event }
}
