//! Factory daemon dispatch scheduling, reconcilers, world snapshots, and stall predicates.

use std::collections::{BTreeMap, BTreeSet};

pub use egregore_config::machine::{
    DEFAULT_STALL_MINUTES, DaemonConfig, GitHubAppConfig, HarnessPoolEntry, Identity, ProjectEntry, ScheduleConfig,
};
pub use egregore_config::persistent::{ArchonConfig, ArchonSource};
pub use egregore_config::roles;
pub use egregore_config::stage::Stage;

use crate::daemon::repair_fingerprint::RepairFingerprint;
use crate::daemon::slots::{HoldReason, SlotCount, Slots};
use crate::daemon::work_state::Condition;
use crate::fingerprint::Fingerprint;
use crate::labels::Priority;
use crate::ports::{IssueId, LabelActor, RepoId, StatusVerdict};
use crate::roles::PoolEntry;
use crate::roles::Role;
use crate::triage::issue_rules::IssueType;
use crate::triage::label_gate::may_mark_ready;

pub mod comment_handover;
pub mod conflict_handover;
pub mod effect;
pub mod failure_streak;
pub mod implementing_agent;
pub mod issue_triage;
pub mod lint_gate;
pub mod mentions;
pub mod merge_queue;
pub mod reconciler;
pub mod repair_fingerprint;
pub mod slots;
pub mod stall;
pub mod triage_runs;
pub mod work_state;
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
    /// Returns what queued issues sort by for dispatch: the higher priority first, then the older issue.
    #[must_use]
    pub fn dispatch_order(&self) -> (Priority, &str) {
        (self.priority, &self.created_at)
    }

    /// Returns the branch the daemon opens for the issue: the tracker's suggestion, else `egregore/<slug>`.
    #[must_use]
    pub fn branch(&self) -> String {
        self.branch_hint.clone().unwrap_or_else(|| self.issue_id.issue_branch())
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
    pub slots: SlotCount,
    /// When the harness's cooldown ends (Unix epoch seconds), while it cools down.
    pub cooldown_until: Option<u64>,
}

/// Chosen dispatch assignment produced by [`select_next_dispatch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchPlan {
    pub issue: QueuedIssue,
    pub entry: PoolEntry,
    pub fingerprint: Fingerprint,
}

/// Ready issue left undispatched and why it waits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingIssue {
    pub issue: QueuedIssue,
    /// Never empty.
    pub conditions: Vec<Condition>,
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
    pub attempt: u32,
    pub fingerprint: RepairFingerprint,
    /// The issue the pull request belongs to.
    pub issue: Option<IssueId>,
    pub cause: RepairCause,
}

/// Why an agent has to change a pull request's head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepairCause {
    Check(FailedCheck),
    /// Review triage sent the change back with this verdict.
    SentBack(StatusVerdict),
}

impl RepairCause {
    /// Returns the wait of a pull request whose agent works on the repair.
    pub(crate) const fn working(&self) -> Condition {
        match self {
            Self::Check(_) => Condition::FixingCi,
            Self::SentBack(_) => Condition::AnsweringReview,
        }
    }
}

/// The CI workflow or `Lints` status that failed on a pull request's head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedCheck {
    pub workflow_name: String,
    pub run_url: String,
    pub run_id: Option<u64>,
    /// When the check failed on the current head.
    pub failed_at_epoch_secs: u64,
    /// When the consecutive failures of the check began, on this head or an earlier one.
    pub failing_since_epoch_secs: u64,
    /// What the lints found, or `None` for a workflow.
    pub lints: Option<FailedLints>,
}

/// What an agent repairing a failed `Lints` status is told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedLints {
    /// The status description, which names the failed lints.
    pub description: String,
    /// The lint report on the head, or `None` when there is none to use.
    pub report: Option<String>,
}

impl FailedLints {
    /// Returns the lint report, or else the status description and how to see the findings.
    #[must_use]
    pub fn findings(&self) -> String {
        self.report
            .clone()
            .unwrap_or_else(|| format!("{}. Run `egregore lint` to see what each failed lint found.", self.description))
    }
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
        .filter(|issue| project_holds(config, &slots.repo_counts, green_repos, issue).is_empty())
        .collect();
    eligible.sort_by(|a, b| a.dispatch_order().cmp(&b.dispatch_order()));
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
            let mut conditions = project_holds(config, &slots.repo_counts, green_repos, issue);
            if conditions.is_empty() {
                conditions.extend(slots.pick(config, launch_role(spec_repos, &issue.repo), current_hour).err());
            }
            (!conditions.is_empty()).then(|| WaitingIssue { issue: issue.clone(), conditions })
        })
        .collect()
}

/// Returns what about `issue`'s project keeps it from launching: a red default branch, open blockers, and a full
/// project.
fn project_holds(
    config: &DaemonConfig,
    active_repo_counts: &BTreeMap<RepoId, usize>,
    green_repos: &BTreeSet<RepoId>,
    issue: &QueuedIssue,
) -> Vec<Condition> {
    let red = (!green_repos.contains(&issue.repo)).then_some(Condition::DefaultBranchRed);
    let blocked = (!issue.open_blockers.is_empty()).then(|| Condition::OpenBlockers(issue.open_blockers.clone()));
    let full =
        full_project_limit(config, active_repo_counts, &issue.repo).map(|limit| Condition::ProjectFull { limit });
    [red, blocked, full].into_iter().flatten().collect()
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
    let (slots, cooldown) = state.map_or((SlotCount::default(), None), |s| (s.slots, s.cooldown_until));
    match cooldown {
        Some(until) => Some(HoldReason::HarnessCooling { harness: pool.name.clone(), until }),
        None => slots.full(limit).map(|slots| HoldReason::HarnessFull { harness: pool.name.clone(), slots }),
    }
}
