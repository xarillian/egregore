//! Factory daemon dispatch scheduling, reconcilers, world snapshots, and stall predicates.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;

pub use egregore_config::machine::{
    DEFAULT_STALL_MINUTES, DaemonConfig, DigestConfig, GitHubAppConfig, HarnessPoolEntry, Identity, ProjectEntry,
    ScheduleConfig,
};
pub use egregore_config::roles;
pub use egregore_config::stage::Stage;

use crate::daemon::slots::{HoldReason, SkippedEntry, Slots};
use crate::fingerprint::Fingerprint;
use crate::labels::Priority;
use crate::ports::{IssueId, LabelActor, OpenPrCiStatus, RepoId};
use crate::roles::PoolEntry;
use crate::roles::Role;
use crate::triage::issue_rules::IssueType;
use crate::triage::label_gate::may_mark_ready;

pub mod comment_handover;
pub mod conflict_handover;
pub mod effect;
pub mod implementing_agent;
pub mod issue_triage;
pub mod merge_queue;
pub mod reconciler;
pub mod slots;
pub mod stall;
pub mod triage_runs;
pub mod world;

/// Issue candidate at an egregore stage collected from a project's tracker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedIssue {
    pub repo: RepoId,
    pub issue_id: IssueId,
    pub stage: Stage,
    pub title: String,
    pub priority: Priority,
    pub issue_type: Option<IssueType>,
    pub labels: Vec<String>,
    pub created_at: String,
    pub branch_hint: Option<String>,
    pub open_blockers: Vec<String>,
    pub stage_actor: Option<String>,
    pub previous_stage: Option<Stage>,
    pub label_actors: Vec<LabelActor>,
}

impl QueuedIssue {
    /// Returns the branch the daemon opens for the issue: the tracker's suggestion, else `egregore/<slug>`.
    #[must_use]
    pub fn branch(&self) -> String {
        self.branch_hint.clone().unwrap_or_else(|| comment_handover::issue_branch(&self.issue_id))
    }

    /// Returns who moved the issue to `Ready` when that actor was not `maintainer`.
    #[must_use]
    pub fn untrusted_ready_marker(&self, maintainer: &str) -> Option<&str> {
        if self.stage != Stage::Ready {
            return None;
        }
        self.stage_actor.as_deref().filter(|actor| !may_mark_ready(actor, maintainer))
    }
}

/// Live slot usage and cooldown state for one harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveHarnessState {
    pub name: String,
    pub busy_slots: usize,
    pub cooldown_active: bool,
}

/// Chosen dispatch assignment produced by [`select_next_dispatch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchPlan {
    pub issue: QueuedIssue,
    pub entry: PoolEntry,
    pub fingerprint: Fingerprint,
}

/// Reason a ready issue waits instead of being dispatched in a pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitReason {
    DefaultBranchRed,
    OpenBlockers(Vec<String>),
    ProjectFull { limit: usize },
    NoFreeSlot { role: Role, skipped: Vec<SkippedEntry> },
    FingerprintLive { terminal: String },
    AgentErrored { terminal: String },
    NoFingerprint,
    CheckedOutElsewhere { branch: String, path: PathBuf },
    WorktreeCarriesOther { path: PathBuf, fingerprint: Fingerprint },
}

impl fmt::Display for WaitReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DefaultBranchRed => f.write_str("default branch CI is red"),
            Self::OpenBlockers(blockers) => write!(f, "blocked by {}", blockers.join(", ")),
            Self::ProjectFull { limit } => write!(f, "project already runs its max_concurrent of {limit}"),
            Self::NoFreeSlot { role, skipped } => {
                if skipped.is_empty() {
                    return write!(f, "no free {role} slot: its pool has no entries");
                }
                let skipped: Vec<String> = skipped.iter().map(ToString::to_string).collect();
                write!(f, "no free {role} slot: {}", skipped.join("; "))
            }
            Self::FingerprintLive { terminal } => write!(f, "agent {terminal} already carries its fingerprint"),
            Self::AgentErrored { terminal } => {
                write!(f, "agent {terminal} carries its fingerprint and stopped on an error; close it to free the work")
            }
            Self::NoFingerprint => {
                f.write_str("it has no fingerprint, since it was claimed before fingerprints existed")
            }
            Self::CheckedOutElsewhere { branch, path } => {
                write!(
                    f,
                    "its branch {branch} is checked out in {}, which does not carry its fingerprint",
                    path.display()
                )
            }
            Self::WorktreeCarriesOther { path, fingerprint } => {
                write!(f, "its worktree {} carries fingerprint {fingerprint} of other work", path.display())
            }
        }
    }
}

/// Ready issue left undispatched and why it waits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingIssue {
    pub issue: QueuedIssue,
    pub reason: WaitReason,
}

/// Ready-queue forecast split into launches planned now and remaining issues with wait reasons.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DispatchForecast {
    pub dispatched: Vec<DispatchPlan>,
    pub waiting: Vec<WaitingIssue>,
}

/// Stale failed PR eligible for closed-loop CI repair dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiRepairCandidate {
    pub repo: RepoId,
    pub pr_number: u64,
    pub title: String,
    pub head_sha: String,
    pub head_ref: String,
    pub workflow_name: String,
    pub run_url: String,
    pub run_id: Option<u64>,
    pub failed_at_epoch_secs: u64,
    pub attempt: u32,
    pub fingerprint: Fingerprint,
}

/// Filters failed open PRs that stayed red past `delay_minutes` without newer CI runs or active workers.
#[must_use]
pub fn select_ci_repairs(
    candidates: &[(RepoId, OpenPrCiStatus, u32)],
    busy_branches: &BTreeSet<(RepoId, String)>,
    delay_minutes: u64,
    max_attempts: u32,
    now_epoch_secs: u64,
) -> Vec<CiRepairCandidate> {
    let min_age_secs = delay_minutes.saturating_mul(60);
    let mut selected = Vec::new();
    for (repo, status, attempts) in candidates {
        if status.workflow_name.eq_ignore_ascii_case("review triage")
            || status.has_newer_run
            || *attempts >= max_attempts
            || busy_branches.contains(&(repo.clone(), status.head_ref.clone()))
        {
            continue;
        }
        let ready_at = status.failed_at_epoch_secs.saturating_add(min_age_secs);
        if now_epoch_secs < ready_at {
            continue;
        }
        selected.push(CiRepairCandidate {
            repo: repo.clone(),
            pr_number: status.pr_number,
            title: status.title.clone(),
            head_sha: status.head_sha.clone(),
            head_ref: status.head_ref.clone(),
            workflow_name: status.workflow_name.clone(),
            run_url: status.run_url.clone(),
            run_id: status.run_id,
            failed_at_epoch_secs: status.failed_at_epoch_secs,
            attempt: attempts.saturating_add(1),
            fingerprint: status.fingerprint.clone(),
        });
    }
    selected
}

/// Returns the role a newly claimed issue in `repo` launches for: `spec` when its project runs the spec stage.
#[must_use]
pub fn launch_role(spec_repos: &BTreeSet<RepoId>, repo: &RepoId) -> Role {
    if spec_repos.contains(repo) { Role::Spec } else { Role::Implementation }
}

/// Selects the highest-priority eligible issue and the first free entry in its role's pool.
#[must_use]
pub fn select_next_dispatch(
    config: &DaemonConfig,
    slots: &Slots,
    green_repos: &BTreeSet<RepoId>,
    spec_repos: &BTreeSet<RepoId>,
    queued_issues: &[QueuedIssue],
    current_hour: u8,
    fingerprint: impl Fn(&QueuedIssue) -> Fingerprint,
) -> Option<DispatchPlan> {
    let mut eligible: Vec<&QueuedIssue> = queued_issues
        .iter()
        .filter(|issue| green_repos.contains(&issue.repo) && issue.open_blockers.is_empty())
        .filter(|issue| project_full(config, &slots.repo_counts, &issue.repo).is_none())
        .collect();
    eligible.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.created_at.cmp(&b.created_at)));
    eligible.into_iter().find_map(|issue| {
        let entry = slots.pick(config, launch_role(spec_repos, &issue.repo), current_hour).ok()?;
        Some(DispatchPlan { issue: issue.clone(), entry, fingerprint: fingerprint(issue) })
    })
}

/// Explains why each remaining ready issue in `queued_issues` is not dispatched right now.
#[must_use]
pub fn waiting_issues(
    config: &DaemonConfig,
    slots: &Slots,
    green_repos: &BTreeSet<RepoId>,
    spec_repos: &BTreeSet<RepoId>,
    queued_issues: &[QueuedIssue],
    current_hour: u8,
) -> Vec<WaitingIssue> {
    queued_issues
        .iter()
        .filter_map(|issue| {
            let reason = project_hold(config, &slots.repo_counts, green_repos, issue)
                .or_else(|| slots.pick(config, launch_role(spec_repos, &issue.repo), current_hour).err())?;
            Some(WaitingIssue { issue: issue.clone(), reason })
        })
        .collect()
}

fn project_hold(
    config: &DaemonConfig,
    active_repo_counts: &BTreeMap<RepoId, usize>,
    green_repos: &BTreeSet<RepoId>,
    issue: &QueuedIssue,
) -> Option<WaitReason> {
    if !green_repos.contains(&issue.repo) {
        return Some(WaitReason::DefaultBranchRed);
    }
    if !issue.open_blockers.is_empty() {
        return Some(WaitReason::OpenBlockers(issue.open_blockers.clone()));
    }
    project_full(config, active_repo_counts, &issue.repo)
}

pub(crate) fn project_full(
    config: &DaemonConfig,
    active_repo_counts: &BTreeMap<RepoId, usize>,
    repo: &RepoId,
) -> Option<WaitReason> {
    full_project_limit(config, active_repo_counts, repo).map(|limit| WaitReason::ProjectFull { limit })
}

/// Returns `repo`'s `max_concurrent` when its runs in `active_repo_counts` have reached it.
pub(crate) fn full_project_limit(
    config: &DaemonConfig,
    active_repo_counts: &BTreeMap<RepoId, usize>,
    repo: &RepoId,
) -> Option<usize> {
    let limit = config.projects.iter().find(|p| p.repo == repo.to_string()).and_then(|p| p.max_concurrent)?;
    (active_repo_counts.get(repo).copied().unwrap_or(0) >= limit.get()).then_some(limit.get())
}

/// Returns why `pool` has no slot to give at `current_hour`, or `None` when it has one.
pub(crate) fn harness_hold(
    config: &DaemonConfig,
    active_harnesses: &[ActiveHarnessState],
    pool: &HarnessPoolEntry,
    current_hour: u8,
) -> Option<HoldReason> {
    let limit = pool.slot_limit(config.schedule, current_hour);
    let state = active_harnesses.iter().find(|s| s.name == pool.name);
    let (held, cooling) = state.map_or((0, false), |s| (s.busy_slots, s.cooldown_active));
    if cooling {
        Some(HoldReason::HarnessCooling { harness: pool.name.clone() })
    } else if held >= limit {
        Some(HoldReason::HarnessFull { harness: pool.name.clone(), held, limit })
    } else {
        None
    }
}
