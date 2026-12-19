use crate::daemon::effect::Intent;
use crate::daemon::world::{HARNESS_LABEL, Observed, STAGE_LABEL, WorktreeState, WorldView};
use crate::daemon_log::{CleanupReason, ClosedTerminal};
use crate::ports::{PullRequestBranchState, RepoId};

use super::Reconciler;

/// Reconciles finished managed worktrees whose pull requests merged or closed, or whose issue an agent closed as
/// already solved.
#[derive(Debug, Clone, Copy, Default)]
pub struct WorktreeCleanup;

impl Reconciler for WorktreeCleanup {
    fn name(&self) -> &'static str {
        "worktree cleanup"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let mut intents = Vec::new();
        for project in &world.snapshot.projects {
            let Observed::Fresh(worktrees) = &project.worktrees else {
                continue;
            };
            for state in worktrees {
                if !world.is_worktree_removed(&project.repo, &state.worktree.path)
                    && let Some(intent) = removal_intent(world, &project.repo, state)
                {
                    intents.push(intent);
                }
            }
        }
        intents
    }
}

fn removal_intent(world: &WorldView<'_>, repo: &RepoId, state: &WorktreeState) -> Option<Intent> {
    let reason = cleanup_reason(world, repo, state)?;
    if state.dirty {
        return None;
    }
    let occupying: Vec<_> = world.terminals_in(&state.worktree.path).collect();
    if occupying.iter().any(|t| !t.labels.contains_key(HARNESS_LABEL)) {
        return None;
    }
    let terminals = occupying
        .iter()
        .map(|t| ClosedTerminal {
            address: t.address.clone(),
            sigil: t.name.clone(),
            stage: t.labels.get(STAGE_LABEL).cloned(),
        })
        .collect();
    Some(Intent::remove_worktree(repo.clone(), state.worktree.clone(), reason, terminals))
}

fn cleanup_reason(world: &WorldView<'_>, repo: &RepoId, state: &WorktreeState) -> Option<CleanupReason> {
    match state.pull_request {
        PullRequestBranchState::Merged => Some(CleanupReason::PullRequestMerged),
        PullRequestBranchState::Closed => Some(CleanupReason::PullRequestClosed),
        PullRequestBranchState::None if world.is_branch_resolved(repo, &state.worktree.branch) => {
            Some(CleanupReason::IssueResolved)
        }
        PullRequestBranchState::Open | PullRequestBranchState::None => None,
    }
}
