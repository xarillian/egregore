//! Point-in-time world snapshot, diff, overlay, and unified read view for daemon passes.

mod choices;
mod diff;
mod reviews;
mod view;

#[cfg(test)]
pub(crate) mod testing;
#[cfg(test)]
mod tests;

pub use diff::*;
pub use view::*;

use std::collections::{BTreeMap, BTreeSet};

use crate::config::{
    AdversarialReviewConfig, AutoMergeMode, CiConfig, ForgeKind, ReviewRuns, SpecApproval, TrackerKind, TriageOnFail,
};
use crate::fingerprint::Fingerprint;
use crate::labels::EgregoreLabel;
use crate::ports::{
    AgentStage, BranchPullRequest, Checkout, ClosedIssue, ClosedPullRequest, CommitStatus, FailedTriageRun,
    ForgeComment, IssueId, OpenPullRequest, PullRequestBranchState, RepoId, StatusVerdict, TerminalInfo, WatchedState,
};

use crate::daemon::QueuedIssue;

pub use crate::ports::{ISSUE_LABEL, PULL_REQUEST_LABEL};
pub use egregore_contracts::{FINGERPRINT_LABEL, HARNESS_LABEL, MODEL_LABEL, REPO_LABEL, STAGE_LABEL, is_busy_status};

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
    TriageStatuses,
    LintReports,
    QueueIssues,
    FailingSince,
    MentionedIssues,
}

/// Resource slices requested when refreshing the central mirrors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceSet(&'static [Resource]);

impl ResourceSet {
    /// Full resource set refreshed by every daemon pass.
    pub const DAEMON_PASS: Self = Self(&[
        Resource::BranchCi,
        Resource::OpenIssues,
        Resource::ClosedIssues,
        Resource::OpenPrs,
        Resource::Comments,
        Resource::ClosedPrs,
        Resource::Worktrees,
        Resource::StackedPrs,
        Resource::MergeState,
        Resource::FailedRuns,
        Resource::TriageStatuses,
        Resource::LintReports,
        Resource::QueueIssues,
        Resource::FailingSince,
        Resource::MentionedIssues,
    ]);

    /// Lightweight resource set inspected by read-only status reporting.
    pub const STATUS: Self = Self(&[
        Resource::BranchCi,
        Resource::OpenIssues,
        Resource::OpenPrs,
        Resource::Worktrees,
        Resource::FailedRuns,
        Resource::QueueIssues,
        Resource::FailingSince,
        Resource::MentionedIssues,
    ]);

    /// Returns whether `resource` is included in this refresh set.
    #[must_use]
    pub fn includes(self, resource: Resource) -> bool {
        self.0.contains(&resource)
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

impl<T> Observed<Vec<T>> {
    /// Returns the observed items, and none when this slice was not read.
    #[must_use]
    pub fn as_slice(&self) -> &[T] {
        self.as_ref().map_or(&[][..], Vec::as_slice)
    }
}

/// Managed worktree with the pull request state of its branch and whether dirty files exist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeState {
    pub worktree: Checkout,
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

/// Whether a project's merges wait for a passing `Lints` status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LintRequirement {
    /// The project runs lints in CI.
    Required,
    NotRequired,
}

/// How the maintainer released a head that the daemon's review triage held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldRelease {
    /// By approving the head.
    Approved,
    /// By adding `egregore:review` to a fork pull request that waited for the label.
    Labelled,
}

/// What the forge shows of a head that the daemon judges, apart from the verdict it stored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HeadReview {
    /// The `Review triage` status on the head, whoever posted it. No decision reads it.
    pub posted: Option<StatusVerdict>,
    /// Read only for a head that the stored verdict holds.
    pub release: Option<HoldRelease>,
}

/// The state in the tracker of an issue the operator mentioned, or of one whose pull request reopened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MentionedIssue {
    Closed,
    Open,
    /// The tracker has no such issue, or the number is of a pull request.
    Unknown,
}

/// Observed state for one managed repository at the start of a pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectWorld {
    pub repo: RepoId,
    /// Whether the project's manifest enables the `[spec]` stage.
    pub spec_enabled: bool,
    /// Who approves the project's specs, from the manifest's `[spec].approval`. [`WorldView::spec_approval`] applies the
    /// machine's `[aeon]` to it.
    pub spec_approval: SpecApproval,
    /// Who reviews a change before its pull request opens, from the manifest's `[adversarial_review]`.
    pub adversarial_review: AdversarialReviewConfig,
    /// When and how often the daemon hands a pull request to an agent for repair, from the manifest's `[ci]`.
    pub ci: CiConfig,
    /// How the daemon merges the project's pull requests, from the manifest's `[review].auto_merge`.
    pub auto_merge: AutoMergeMode,
    /// Where review triage runs. In the daemon, [`OpenPullRequest::review_triage`] is the verdict the ledger stores for
    /// the head, and what the forge shows is in `head_reviews`.
    pub review_runs: ReviewRuns,
    pub default_branch: String,
    pub forge: ForgeKind,
    pub tracker: TrackerKind,
    /// What issue triage does to an issue it fails, from the manifest's `[triage].on_fail`.
    pub triage_on_fail: TriageOnFail,
    /// Maintainer login/name for this project (`[tracker].maintainer` or `repo.owner`).
    pub maintainer: String,
    /// The text of the `comment-signature` template in use for the project.
    pub comment_signature: String,
    pub default_branch_failure: Observed<Option<String>>,
    pub issues: Observed<Vec<QueuedIssue>>,
    /// Those of `issues` that the operator added or started and that the tracker has at no stage. Each reads as
    /// [`Stage::Triage`](crate::daemon::Stage::Triage).
    pub unstaged: BTreeSet<IssueId>,
    /// The issues that pass `[queue]` among those of
    /// [`issues_to_check`](crate::daemon::repair_fingerprint::issues_to_check), read after the ledger.
    pub queue_issues: Observed<BTreeSet<IssueId>>,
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
    /// `Review triage` verdicts by pull request number, from the forge in CI and from the ledger in the daemon, read only
    /// on heads whose ready agent may not have heard the verdict, and `Skipped` otherwise.
    pub triage_statuses: Observed<BTreeMap<u64, CommitStatus>>,
    /// When the consecutive failures of the failed workflow on each open pull request began (Unix epoch seconds), by
    /// pull request number, read after the ledger. A pull request has an entry only while its repair would otherwise
    /// wait out the repair delay and its runs could be read.
    pub failing_since: Observed<BTreeMap<u64, u64>>,
    /// The state of each issue of [`issues_to_look_up`](crate::daemon::mentions::issues_to_look_up) and
    /// [`returned_issues_to_look_up`](crate::daemon::reconciler::returned_issues_to_look_up), read after the ledger.
    pub mentioned_issues: Observed<BTreeMap<IssueId, MentionedIssue>>,
    /// What the forge shows of each open pull request's head, by number, where review triage runs in the daemon.
    pub head_reviews: Observed<BTreeMap<u64, HeadReview>>,
    /// Whether the project's merges wait for `Lints`, from its lints and `[lint] run`.
    pub lints: LintRequirement,
    /// The lint report on each open pull request head whose lints failed or hold it, by pull request number. A head
    /// with no report that can be used reads `None`, and one whose report could not be read has no entry.
    pub lint_reports: Observed<BTreeMap<u64, Option<String>>>,
}

impl ProjectWorld {
    /// Returns whether issue triage already judged `issue` and left it in Todo: the project only comments on a failed
    /// issue, which GitHub marks `egregore:under-specified`. The maintainer lifts the label to have it triaged again.
    #[must_use]
    pub fn left_judged_in_place(&self, issue: &QueuedIssue) -> bool {
        self.tracker.triages_queued_issues()
            && self.triage_on_fail == TriageOnFail::Comment
            && issue.labels.iter().any(|label| label == EgregoreLabel::UnderSpecified.name())
    }

    /// Returns whether the tracker said that `issue`, which the listing leaves out, is open.
    #[must_use]
    pub fn is_known_open(&self, issue: &IssueId) -> bool {
        let looked_up = self.mentioned_issues.as_ref();
        looked_up.is_some_and(|issues| issues.get(issue) == Some(&MentionedIssue::Open))
    }

    /// Returns whether the default branch's CI was read and passed.
    #[must_use]
    pub const fn is_default_branch_green(&self) -> bool {
        matches!(self.default_branch_failure, Observed::Fresh(None))
    }

    /// Returns the listed issue `issue_id` names.
    #[must_use]
    pub fn listed_issue(&self, issue_id: &IssueId) -> Option<&QueuedIssue> {
        self.issues.as_ref()?.iter().find(|listed| &listed.issue_id == issue_id)
    }

    /// Returns the open pull request `number` names.
    #[must_use]
    pub fn open_pull_request(&self, number: u64) -> Option<&OpenPullRequest> {
        self.open_prs.as_ref()?.iter().find(|pr| pr.number == number)
    }

    /// Returns the open pull requests whose head branch has a managed worktree.
    #[must_use]
    pub fn factory_pull_requests(&self) -> Vec<&OpenPullRequest> {
        let Some(open_prs) = self.open_prs.as_ref() else {
            return Vec::new();
        };
        let worktrees = self.worktrees.as_slice();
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

impl WorldSnapshot {
    /// Returns `repo`'s project as this pass observed it.
    #[must_use]
    pub fn project(&self, repo: &RepoId) -> Option<&ProjectWorld> {
        self.projects.iter().find(|project| &project.repo == repo)
    }
}

/// Returns the fingerprint `terminal`'s label carries, `None` for a terminal without a well-formed one.
#[must_use]
pub fn fingerprint_of(terminal: &TerminalInfo) -> Option<Fingerprint> {
    terminal.labels.get(FINGERPRINT_LABEL).and_then(|label| Fingerprint::parse(label))
}

/// Returns whether `terminal` is an agent that reviews the change of another agent.
#[must_use]
pub fn is_reviewer(terminal: &TerminalInfo) -> bool {
    terminal.labels.get(STAGE_LABEL).is_some_and(|stage| stage == AgentStage::Review.as_str())
}

/// Returns whether `terminal` is the reviewer launched for `review`.
///
/// Checks the review's terminal address alongside its stage, repository, and issue labels, so a reused terminal address
/// is never mistaken for an ended reviewer.
#[must_use]
pub fn is_reviewer_of(terminal: &TerminalInfo, review: &crate::adversarial_review::ChangeReview) -> bool {
    let crate::adversarial_review::ClaimedChange { repo, issue, .. } = &review.id.change;
    review.terminal.as_deref() == Some(terminal.address.as_str())
        && is_reviewer(terminal)
        && terminal.labels.get(REPO_LABEL).is_some_and(|label| *label == repo.to_string())
        && terminal.labels.get(ISSUE_LABEL).is_some_and(|label| *label == issue.to_string())
}

/// Returns whether `terminal` is an agent the daemon launched for `repo`.
#[must_use]
pub fn is_agent_of(terminal: &TerminalInfo, repo: &RepoId) -> bool {
    terminal.labels.contains_key(HARNESS_LABEL)
        && terminal.labels.get(REPO_LABEL).is_some_and(|label| *label == repo.to_string())
}

/// Names an agent's work as its pull request (`pull request #9`) or, failing that, its issue (`#11`).
#[must_use]
pub fn work_label(pull_request: Option<&String>, issue: Option<&String>) -> Option<String> {
    match (pull_request, issue) {
        (Some(pr), _) => Some(format!("pull request #{pr}")),
        (None, issue) => issue.cloned(),
    }
}

/// Builds the labels to compare the next pass against.
///
/// A slice that was not freshly read keeps its `previous` entries, so one failed listing does not report every label
/// as added on the pass after it. Returns `None` while there is no baseline and a slice was not freshly read, so the
/// first baseline never starts from an empty listing.
#[must_use]
pub fn watched_state(previous: Option<&WatchedState>, project: &ProjectWorld) -> Option<WatchedState> {
    let issue_labels = match project.issues.as_ref() {
        Some(issues) => issues.iter().map(|issue| (issue.issue_id.to_string(), issue.labels.clone())).collect(),
        None => previous?.issue_labels.clone(),
    };
    let pr_labels = match project.open_prs.as_ref() {
        Some(prs) => prs.iter().map(|pr| (pr.number, pr.labels.clone())).collect(),
        None => previous?.pr_labels.clone(),
    };
    Some(WatchedState { issue_labels, pr_labels })
}
