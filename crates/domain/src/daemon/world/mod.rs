//! Point-in-time world snapshot, diff, overlay, and unified read view for daemon passes.

mod diff;
mod view;

#[cfg(test)]
pub(crate) mod testing;
#[cfg(test)]
mod tests;

pub use diff::*;
pub use view::*;

use std::collections::BTreeSet;

use crate::config::{AutoMergeMode, CiConfig, ForgeKind, TrackerKind, TriageOnFail};
use crate::fingerprint::Fingerprint;
use crate::labels::EgregoreLabel;
use crate::ports::{
    BranchPullRequest, Checkout, ClosedIssue, ClosedPullRequest, FailedTriageRun, ForgeComment, ManagedWorktree,
    OpenPullRequest, PullRequestBranchState, RepoId, TerminalInfo, WatchedState,
};

use crate::daemon::QueuedIssue;
pub use crate::daemon::implementing_agent::is_busy_status;

pub const HARNESS_LABEL: &str = "egregore.harness";
/// Terminal label naming the repository of an agent launched by the daemon.
pub const REPO_LABEL: &str = "egregore.repo";
/// Terminal label naming the issue an agent works on.
pub const ISSUE_LABEL: &str = "egregore.issue";
/// Terminal label naming the pull request a CI repair agent works on, by number.
pub const PULL_REQUEST_LABEL: &str = "egregore.pull_request";
/// Terminal label naming an agent's stage: `spec`, `implement`, or `repair`.
pub const STAGE_LABEL: &str = "egregore.stage";
/// Terminal label naming the model of an agent launched by the daemon.
pub const MODEL_LABEL: &str = "egregore.model";
/// Terminal label carrying the fingerprint of an agent's work.
pub const FINGERPRINT_LABEL: &str = "egregore.fingerprint";

/// Individual mirror slice refreshed by [`ResourceSet`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resource {
    BranchCi,
    OpenIssues,
    ClosedIssues,
    OpenPrs,
    Comments,
    ClosedPrs,
    Worktrees,
    StackedPrs,
    MergeState,
    FailedRuns,
}

impl Resource {
    const fn bit(self) -> u16 {
        match self {
            Self::BranchCi => 1 << 0,
            Self::OpenIssues => 1 << 1,
            Self::ClosedIssues => 1 << 2,
            Self::OpenPrs => 1 << 3,
            Self::Comments => 1 << 4,
            Self::ClosedPrs => 1 << 5,
            Self::Worktrees => 1 << 6,
            Self::StackedPrs => 1 << 7,
            Self::MergeState => 1 << 8,
            Self::FailedRuns => 1 << 9,
        }
    }
}

/// Resource slices requested when refreshing the central mirrors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceSet(u16);

impl ResourceSet {
    /// Full resource set refreshed by every daemon pass.
    pub const DAEMON_PASS: Self = Self(
        Resource::BranchCi.bit()
            | Resource::OpenIssues.bit()
            | Resource::ClosedIssues.bit()
            | Resource::OpenPrs.bit()
            | Resource::Comments.bit()
            | Resource::ClosedPrs.bit()
            | Resource::Worktrees.bit()
            | Resource::StackedPrs.bit()
            | Resource::MergeState.bit()
            | Resource::FailedRuns.bit(),
    );

    /// Lightweight resource set inspected by read-only status reporting.
    pub const STATUS: Self = Self(
        Resource::BranchCi.bit()
            | Resource::OpenIssues.bit()
            | Resource::OpenPrs.bit()
            | Resource::Worktrees.bit()
            | Resource::FailedRuns.bit(),
    );

    /// Returns whether `resource` is included in this refresh set.
    #[must_use]
    pub const fn includes(self, resource: Resource) -> bool {
        (self.0 & resource.bit()) != 0
    }
}

/// Call name and error message recorded when refreshing one mirror slice fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFailure {
    pub call: &'static str,
    pub message: String,
}

/// Outcome of reading a single resource slice for a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Observed<T> {
    Fresh(T),
    Failed(SourceFailure),
    Skipped,
}

impl<T> Observed<T> {
    /// Returns the observed value when this slice was read without error.
    #[must_use]
    pub const fn as_ref(&self) -> Option<&T> {
        match self {
            Self::Fresh(value) => Some(value),
            Self::Failed(_) | Self::Skipped => None,
        }
    }

    /// Returns the failure details when reading this slice failed.
    #[must_use]
    pub const fn failure(&self) -> Option<&SourceFailure> {
        match self {
            Self::Failed(failure) => Some(failure),
            Self::Fresh(_) | Self::Skipped => None,
        }
    }
}

/// Managed worktree with the pull request state of its branch and whether dirty files exist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeState {
    pub worktree: ManagedWorktree,
    pub pull_request: PullRequestBranchState,
    pub dirty: bool,
}

/// Open pull request the ledger recorded as stacked, with the pull request whose head is its recorded base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackedPullRequest {
    pub pr_number: u64,
    pub recorded_base: String,
    /// `None` when no pull request has the recorded base as its head.
    pub underneath: Option<BranchPullRequest>,
}

/// Default branch tip and the merge candidates whose head already contains it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeState {
    pub default_tip: String,
    /// Numbers of the merge candidates built on `default_tip`.
    pub current: BTreeSet<u64>,
}

/// Observed state for one managed repository at the start of a pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectWorld {
    pub repo: RepoId,
    /// Whether the project's manifest enables the `[spec]` stage.
    pub spec_enabled: bool,
    /// Minutes a spec hand-over waits for the demiurge's review, from the manifest's `[spec].review_minutes`.
    pub spec_review_minutes: u64,
    /// When and how often the daemon repairs the project's CI, from the manifest's `[ci]`.
    pub ci: CiConfig,
    /// How the daemon merges the project's pull requests, from the manifest's `[review].auto_merge`.
    pub auto_merge: AutoMergeMode,
    pub default_branch: String,
    pub forge: ForgeKind,
    pub tracker: TrackerKind,
    /// What issue triage does to an issue it fails, from the manifest's `[triage].on_fail`.
    pub triage_on_fail: TriageOnFail,
    /// Maintainer login/name for this project (`[tracker].maintainer` or `repo.owner`).
    pub maintainer: String,
    pub default_branch_failure: Observed<Option<String>>,
    pub issues: Observed<Vec<QueuedIssue>>,
    pub closed_issues: Observed<Vec<ClosedIssue>>,
    pub open_prs: Observed<Vec<OpenPullRequest>>,
    pub closed_prs: Observed<Vec<ClosedPullRequest>>,
    pub worktrees: Observed<Vec<WorktreeState>>,
    pub checkouts: Observed<Vec<Checkout>>,
    /// New comments on the pull requests and issues an agent's checkout works on, read after the checkouts.
    pub comments: Observed<Vec<ForgeComment>>,
    pub stacked_prs: Observed<Vec<StackedPullRequest>>,
    /// Read only when a clean merge candidate or a conflicting pull request needs it, and `Skipped` otherwise.
    pub merge_state: Observed<MergeState>,
    /// The Egregore workflow runs that finished as failed, newest first.
    pub failed_runs: Observed<Vec<FailedTriageRun>>,
}

impl ProjectWorld {
    /// Returns whether issue triage already judged `issue` and left it in Todo: the project only comments on a failed
    /// issue, which GitHub marks `egregore:under-specified`. The maintainer lifts the label to have it triaged again.
    #[must_use]
    pub fn left_judged_in_place(&self, issue: &QueuedIssue) -> bool {
        self.tracker.triages_at_pickup()
            && self.triage_on_fail == TriageOnFail::Comment
            && issue.labels.iter().any(|label| label == EgregoreLabel::UnderSpecified.name())
    }

    /// Returns whether the default branch's CI was read and passed.
    #[must_use]
    pub const fn is_default_branch_green(&self) -> bool {
        matches!(self.default_branch_failure, Observed::Fresh(None))
    }

    /// Returns the open pull requests whose head branch has a managed worktree.
    #[must_use]
    pub fn factory_pull_requests(&self) -> Vec<&OpenPullRequest> {
        let Some(open_prs) = self.open_prs.as_ref() else {
            return Vec::new();
        };
        let worktrees = self.worktrees.as_ref().map_or(&[][..], Vec::as_slice);
        open_prs.iter().filter(|pr| worktrees.iter().any(|state| state.worktree.branch == pr.head_ref)).collect()
    }
}

/// Immutable point-in-time snapshot across all managed projects and live terminals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorldSnapshot {
    pub projects: Vec<ProjectWorld>,
    pub terminals: Vec<TerminalInfo>,
    pub current_hour: u8,
    pub now_epoch_secs: u64,
}

/// Returns the fingerprint `terminal`'s label carries, `None` for a terminal without a well-formed one.
#[must_use]
pub fn fingerprint_of(terminal: &TerminalInfo) -> Option<Fingerprint> {
    terminal.labels.get(FINGERPRINT_LABEL).and_then(|label| Fingerprint::parse(label))
}

/// Returns whether `terminal` is an agent the daemon launched for `repo`.
#[must_use]
pub fn is_agent_of(terminal: &TerminalInfo, repo: &RepoId) -> bool {
    terminal.labels.contains_key(HARNESS_LABEL)
        && terminal.labels.get(REPO_LABEL).is_some_and(|label| *label == repo.to_string())
}

/// Returns whether an agent reported a state it stopped working in: `idle`, `done`, or `error`.
fn is_settled_status(status_state: &str) -> bool {
    !status_state.is_empty() && !is_busy_status(status_state)
}

fn agent_work(terminal: &TerminalInfo) -> Option<String> {
    work_label(terminal.labels.get(PULL_REQUEST_LABEL), terminal.labels.get(ISSUE_LABEL))
}

/// Names an agent's work as its pull request (`pull request #9`) or, failing that, its issue (`#11`).
#[must_use]
pub fn work_label(pull_request: Option<&String>, issue: Option<&String>) -> Option<String> {
    match (pull_request, issue) {
        (Some(pr), _) => Some(format!("pull request #{pr}")),
        (None, issue) => issue.cloned(),
    }
}

/// Builds the labels and agent states to compare the next pass against.
///
/// A slice that was not freshly read keeps its `previous` entries, so one failed listing does not report every label
/// as added on the pass after it. Returns `None` while there is no baseline and a slice was not freshly read, so the
/// first baseline never starts from an empty listing.
#[must_use]
pub fn watched_state<'a>(
    previous: Option<&WatchedState>,
    project: &ProjectWorld,
    terminals: impl Iterator<Item = &'a TerminalInfo>,
) -> Option<WatchedState> {
    let issue_labels = match project.issues.as_ref() {
        Some(issues) => issues.iter().map(|issue| (issue.issue_id.to_string(), issue.labels.clone())).collect(),
        None => previous?.issue_labels.clone(),
    };
    let pr_labels = match project.open_prs.as_ref() {
        Some(prs) => prs.iter().map(|pr| (pr.number, pr.labels.clone())).collect(),
        None => previous?.pr_labels.clone(),
    };
    let agent_states = terminals
        .filter(|terminal| is_agent_of(terminal, &project.repo))
        .map(|terminal| (terminal.address.clone(), terminal.status_state.clone()))
        .collect();
    Some(WatchedState { issue_labels, pr_labels, agent_states })
}
