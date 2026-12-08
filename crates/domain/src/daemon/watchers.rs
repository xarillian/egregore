//! Watchers turn one pass's snapshot into actions. Each reads the snapshot and the ledger and nothing else, so adding a
//! watcher adds no forge, tracker, or terminal calls to the pass.

use std::collections::{BTreeMap, BTreeSet};

use crate::daemon::action::{Action, CLAIM, issue_subject};
use crate::daemon::snapshot::{HARNESS_LABEL, Snapshot, WorktreeState, is_busy_status};
use crate::daemon::{
    ActiveHarnessState, DaemonConfig, DispatchForecast, IssueStage, QueuedIssue, select_ci_repairs,
    select_next_dispatch, select_repair_harness, waiting_issues,
};
use crate::daemon_log::CleanupReason;
use crate::error::Result;
use crate::ports::{HeadCi, LedgerStore, OpenPrCiStatus, PullRequestBranchState, RepoId};

/// Decides what should happen from what one pass read.
pub trait Watcher {
    /// Returns the name the daemon log gives this watcher.
    fn name(&self) -> &'static str;

    /// Returns the actions the snapshot calls for, in the order the executor should apply them.
    ///
    /// # Errors
    ///
    /// Returns an error if the ledger cannot be read.
    fn watch(&self, config: &DaemonConfig, snapshot: &Snapshot, ledger: &dyn LedgerStore) -> Result<Vec<Action>>;
}

/// The watchers every pass runs, in order: release and cleanup tidy closed issues and finished worktrees, and cleanup
/// frees slots before repairs and dispatch claim them.
pub const DEFAULT_WATCHERS: [&dyn Watcher; 4] = [&ClaimRelease, &WorktreeCleanup, &CiRepair, &Dispatch];

/// Removes the factory stage labels from closed issues.
#[derive(Debug, Clone, Copy, Default)]
pub struct ClaimRelease;

/// Removes clean worktrees whose pull request merged or closed.
#[derive(Debug, Clone, Copy, Default)]
pub struct WorktreeCleanup;

/// Launches repair agents on pull requests whose CI stayed red.
#[derive(Debug, Clone, Copy, Default)]
pub struct CiRepair;

/// Pauses projects with a red default branch and launches agents on ready issues.
#[derive(Debug, Clone, Copy, Default)]
pub struct Dispatch;

impl Watcher for ClaimRelease {
    fn name(&self) -> &'static str {
        "claim release"
    }

    fn watch(&self, _config: &DaemonConfig, snapshot: &Snapshot, _ledger: &dyn LedgerStore) -> Result<Vec<Action>> {
        let releases = snapshot.projects.iter().flat_map(|project| {
            let repo = &project.repo;
            project.closed_issues.iter().map(|issue| Action::ReleaseIssue { repo: repo.clone(), issue: issue.clone() })
        });
        Ok(releases.collect())
    }
}

impl Watcher for WorktreeCleanup {
    fn name(&self) -> &'static str {
        "worktree cleanup"
    }

    fn watch(&self, _config: &DaemonConfig, snapshot: &Snapshot, _ledger: &dyn LedgerStore) -> Result<Vec<Action>> {
        let mut actions = Vec::new();
        for project in &snapshot.projects {
            for state in &project.worktrees {
                if let Some(action) = removal(snapshot, &project.repo, state) {
                    actions.push(action);
                }
            }
        }
        Ok(actions)
    }
}

/// Returns the removal of a finished, clean worktree that no one but factory agents occupies.
fn removal(snapshot: &Snapshot, repo: &RepoId, state: &WorktreeState) -> Option<Action> {
    let reason = cleanup_reason(state.pull_request)?;
    if state.dirty {
        return None;
    }
    let occupying: Vec<_> = snapshot.terminals_in(&state.worktree.path).collect();
    if occupying.iter().any(|t| !t.labels.contains_key(HARNESS_LABEL)) {
        return None;
    }
    let terminals = occupying.iter().map(|t| t.address.clone()).collect();
    Some(Action::RemoveWorktree { repo: repo.clone(), worktree: state.worktree.clone(), reason, terminals })
}

const fn cleanup_reason(state: PullRequestBranchState) -> Option<CleanupReason> {
    match state {
        PullRequestBranchState::Merged => Some(CleanupReason::PullRequestMerged),
        PullRequestBranchState::Closed => Some(CleanupReason::PullRequestClosed),
        PullRequestBranchState::Open | PullRequestBranchState::None => None,
    }
}

impl Watcher for CiRepair {
    fn name(&self) -> &'static str {
        "CI repair"
    }

    fn watch(&self, config: &DaemonConfig, snapshot: &Snapshot, ledger: &dyn LedgerStore) -> Result<Vec<Action>> {
        let repairs = select_ci_repairs(
            &failed_prs(snapshot, ledger)?,
            &snapshot.busy_branches(),
            config.ci_repair_delay_minutes,
            config.max_ci_repair_attempts,
            snapshot.now_epoch_secs,
        );
        let mut slots = Slots::count(config, snapshot);
        let mut actions = Vec::new();
        for candidate in repairs {
            let picked = select_repair_harness(
                config,
                &slots.harnesses,
                &slots.repo_counts,
                &candidate.repo,
                snapshot.current_hour,
            );
            let Some((harness, model, effort)) = picked else {
                break;
            };
            slots.occupy(&harness, &candidate.repo);
            actions.push(Action::RepairCi { candidate, harness, model, effort });
        }
        Ok(actions)
    }
}

/// Lists each open pull request whose head CI failed, with the repairs already spent on that head.
fn failed_prs(snapshot: &Snapshot, ledger: &dyn LedgerStore) -> Result<Vec<(RepoId, OpenPrCiStatus, u32)>> {
    let mut failed = Vec::new();
    for project in &snapshot.projects {
        for pr in &project.open_prs {
            let HeadCi::Failed(failure) = &pr.ci else {
                continue;
            };
            let attempts = ledger.ci_repair_attempts(&project.repo.to_string(), pr.number, &pr.head_sha)?;
            let status = OpenPrCiStatus {
                pr_number: pr.number,
                head_sha: pr.head_sha.clone(),
                head_ref: pr.head_ref.clone(),
                workflow_name: failure.workflow_name.clone(),
                run_url: failure.run_url.clone(),
                failed_at_epoch_secs: failure.failed_at_epoch_secs,
                has_newer_run: failure.has_newer_run,
            };
            failed.push((project.repo.clone(), status, attempts));
        }
    }
    Ok(failed)
}

impl Watcher for Dispatch {
    fn name(&self) -> &'static str {
        "dispatch"
    }

    fn watch(&self, config: &DaemonConfig, snapshot: &Snapshot, ledger: &dyn LedgerStore) -> Result<Vec<Action>> {
        let mut actions: Vec<Action> = snapshot
            .projects
            .iter()
            .filter_map(|project| {
                let failed_run_url = project.default_branch_failure.clone()?;
                Some(Action::PauseDispatch { repo: project.repo.clone(), failed_run_url })
            })
            .collect();
        for plan in forecast_dispatch(config, snapshot).dispatched {
            let (repo, issue_id) = (plan.issue.repo.clone(), plan.issue.issue_id.clone());
            // An issue claimed and later sent back to the queue starts a new episode, so it can launch again.
            let episode = ledger.count_actions(CLAIM, &issue_subject(&repo, &issue_id))?;
            actions.push(Action::Launch { plan, episode });
            actions.push(Action::Claim { repo, issue_id, episode });
        }
        Ok(actions)
    }
}

/// Plans the launches dispatch would make from `snapshot`, in order, and names why each other ready issue waits.
#[must_use]
pub fn forecast_dispatch(config: &DaemonConfig, snapshot: &Snapshot) -> DispatchForecast {
    let green_repos: BTreeSet<RepoId> = snapshot
        .projects
        .iter()
        .filter(|project| project.default_branch_failure.is_none())
        .map(|project| project.repo.clone())
        .collect();
    let mut queued: Vec<QueuedIssue> = snapshot
        .projects
        .iter()
        .flat_map(|project| &project.issues)
        .filter(|issue| issue.stage == IssueStage::Ready)
        .cloned()
        .collect();
    let mut slots = Slots::count(config, snapshot);
    let mut dispatched = Vec::new();
    while let Some(plan) =
        select_next_dispatch(config, &slots.harnesses, &slots.repo_counts, &green_repos, &queued, snapshot.current_hour)
    {
        slots.occupy(&plan.harness, &plan.issue.repo);
        queued.retain(|q| !(q.repo == plan.issue.repo && q.issue_id == plan.issue.issue_id));
        dispatched.push(plan);
    }
    let waiting =
        waiting_issues(config, &slots.harnesses, &slots.repo_counts, &green_repos, &queued, snapshot.current_hour);
    DispatchForecast { dispatched, waiting }
}

/// Busy harness slots and per-repository run counts, updated as a watcher plans launches.
struct Slots {
    harnesses: Vec<ActiveHarnessState>,
    repo_counts: BTreeMap<RepoId, usize>,
}

impl Slots {
    fn count(config: &DaemonConfig, snapshot: &Snapshot) -> Self {
        let harnesses = config
            .harnesses
            .iter()
            .map(|pool| ActiveHarnessState {
                name: pool.name.clone(),
                busy_slots: snapshot
                    .terminals
                    .iter()
                    .filter(|t| {
                        t.labels.get(HARNESS_LABEL).is_some_and(|h| h == &pool.name) && is_busy_status(&t.status_state)
                    })
                    .count(),
                cooldown_active: snapshot.cooling_harnesses.contains(&pool.name),
            })
            .collect();
        Self { harnesses, repo_counts: snapshot.active_runs_by_repo() }
    }

    fn occupy(&mut self, harness: &str, repo: &RepoId) {
        if let Some(state) = self.harnesses.iter_mut().find(|state| state.name == harness) {
            state.busy_slots += 1;
        }
        *self.repo_counts.entry(repo.clone()).or_insert(0) += 1;
    }
}
