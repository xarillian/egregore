//! Immutable world snapshot, persisted diff transitions, and in-pass overlay for pure daemon reconcilers.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::config::{AutoMergeMode, ForgeKind, TrackerKind, TriageOnFail};
use crate::daemon::comment_handover::comment_key;
use crate::daemon::effect::EffectKey;
pub use crate::daemon::implementing_agent::is_busy_status;
use crate::daemon::implementing_agent::{ImplementingAgent, classify_agents, innermost_checkout};
use crate::daemon::{DaemonConfig, QueuedIssue, WaitReason};
use crate::daemon_log::ClosedTerminal;
use crate::demiurge::{DEMIURGE_ROLE_LABEL, DEMIURGE_ROLE_VALUE, is_demiurge_terminal};
use crate::fingerprint::Fingerprint;
use crate::labels::EgregoreLabel;
use crate::ports::{
    ActivityMark, AgentLaunchSpec, AgentStage, BranchPullRequest, BranchUpdate, Checkout, ClosedIssue,
    ClosedPullRequest, DemiurgeLaunchSpec, FailedTriageRun, ForgeComment, HeadCi, IssueId, LabelActor, LabelChangeKind,
    ManagedWorktree, ObservedPr, OpenPullRequest, ProjectMirrorState, PullRequestBranchState, RepoId, StatusVerdict,
    TerminalActivity, TerminalInfo, WatchedState,
};
use crate::triage::review_rules::linked_issue_number;

/// Terminal label naming the harness of an agent launched by the daemon.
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

/// Preloaded ledger state read once during observation so reconcilers stay pure and synchronous.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LedgerSnapshot {
    pub cooling_harnesses: BTreeSet<String>,
    /// `(harness, model)` pairs of role pool entries cooling down after a rate limit.
    pub cooling_models: BTreeSet<(String, String)>,
    pub ci_repair_attempts: BTreeMap<(RepoId, u64, String), u32>,
    pub claim_episodes: BTreeMap<(RepoId, IssueId), u64>,
    /// Claimed issues whose spec was submitted in their current claim episode, by that episode, until an implementing
    /// agent takes over.
    pub awaiting_handover: BTreeMap<(RepoId, IssueId), u64>,
    /// Branches of managed worktrees whose issue an agent closed as already solved in the issue's current claim
    /// episode, leaving out branches with commits beyond the default branch.
    pub resolved_branches: BTreeSet<(RepoId, String)>,
    /// Keys of snapshot comments already handed to an agent or skipped.
    pub handled_comments: BTreeSet<EffectKey>,
    /// Conflict hand-overs per conflicting open pull request's head, counted apart from `ci_repair_attempts`.
    pub conflict_repair_attempts: BTreeMap<(RepoId, u64, String), u64>,
    /// Latest branch update of each open pull request whose agent has yet to hear of it.
    pub pending_branch_updates: BTreeMap<RepoId, Vec<BranchUpdate>>,
    /// Closes of each open pull request that returned its issue to implementation, by repository and number.
    pub returns: BTreeMap<(RepoId, u64), u64>,
    /// Claimed issues in spec-enabled projects whose current claim episode has no submitted spec, by that episode.
    pub unspecced: BTreeMap<(RepoId, IssueId), u64>,
    /// Activity marks of live agent terminals, advanced to this pass, by terminal address.
    pub activity: BTreeMap<String, ActivityMark>,
    /// When the stall watch nudged an agent, by stall subject and event.
    pub nudges: BTreeMap<(String, String), u64>,
    /// Claim episodes whose submitted spec has been reviewed (`approved` or `revised`) by the demiurge.
    pub spec_reviewed: BTreeSet<(RepoId, IssueId, u64)>,
    /// When the daemon asked the demiurge to review `(repo, issue, episode)` (Unix epoch seconds).
    pub spec_review_requested_at: BTreeMap<(RepoId, IssueId, u64), u64>,
    /// Fingerprint stored for each issue the daemon launched an agent for.
    pub fingerprints: BTreeMap<(RepoId, IssueId), Fingerprint>,
}

/// Mutable in-pass delta applied by the executor so later reconcilers see earlier effects without mutating
/// [`WorldSnapshot`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PassOverlay {
    pub removed_worktrees: BTreeSet<(RepoId, PathBuf)>,
    pub killed_terminals: BTreeSet<String>,
    pub launched_agents: Vec<TerminalInfo>,
    pub launched_branches: BTreeSet<(RepoId, String)>,
    pub messaged_terminals: BTreeSet<String>,
    pub claimed_issues: BTreeSet<(RepoId, IssueId)>,
    pub reverted_issues: BTreeSet<(RepoId, IssueId)>,
    /// Offered issues that passed issue triage in this pass and wait for dispatch to claim them.
    pub passed_triage: BTreeSet<(RepoId, IssueId)>,
    /// Offered issues that issue triage sent back to the maintainer in this pass, so they left the queue.
    pub sent_back: BTreeSet<(RepoId, IssueId)>,
    pub cooling_harnesses: BTreeSet<String>,
    pub taken_terminal_names: BTreeSet<String>,
    pub handled_comments: BTreeSet<EffectKey>,
    /// Fingerprints minted for issues whose first agent launched in this pass.
    pub minted: BTreeMap<(RepoId, IssueId), Fingerprint>,
}

impl PassOverlay {
    /// Marks a worktree and its occupied terminals as removed in this pass.
    pub fn remove_worktree(&mut self, repo: &RepoId, path: &Path, killed: &[ClosedTerminal]) {
        self.removed_worktrees.insert((repo.clone(), path.to_path_buf()));
        for terminal in killed {
            self.killed_terminals.insert(terminal.address.clone());
        }
    }

    /// Marks terminals closed in this pass so later reconcilers no longer see them.
    pub fn close_terminals(&mut self, addresses: &[String]) {
        self.killed_terminals.extend(addresses.iter().cloned());
    }

    /// Reserves a terminal display name before launching so failover retries never collide on a failed handle.
    pub fn reserve_terminal_name(&mut self, name: String) {
        self.taken_terminal_names.insert(name);
    }

    /// Records an agent launched in this pass so later reconcilers count its slot and occupied branch.
    pub fn add_agent(&mut self, spec: &AgentLaunchSpec, address: String) {
        let mut labels = BTreeMap::from([
            (HARNESS_LABEL.to_owned(), spec.harness.clone()),
            (REPO_LABEL.to_owned(), spec.repo.to_string()),
            (MODEL_LABEL.to_owned(), spec.model.clone()),
        ]);
        labels.extend(spec.work_labels().map(|(key, value)| (key.to_owned(), value)));
        self.taken_terminal_names.insert(spec.name.clone());
        self.launched_agents.push(TerminalInfo {
            address,
            name: Some(spec.name.clone()),
            cwd: spec.worktree.clone(),
            status_state: "working".to_owned(),
            labels,
            activity: TerminalActivity::default(),
        });
        self.launched_branches.insert((spec.repo.clone(), spec.branch.clone()));
    }

    /// Records a demiurge terminal launched in this pass. Leaves `egregore.harness` off so it holds no slot.
    pub fn add_demiurge(&mut self, spec: &DemiurgeLaunchSpec, address: String) {
        let mut labels = BTreeMap::from([(DEMIURGE_ROLE_LABEL.to_owned(), DEMIURGE_ROLE_VALUE.to_owned())]);
        if !spec.model.trim().is_empty() {
            labels.insert(MODEL_LABEL.to_owned(), spec.model.clone());
        }
        self.taken_terminal_names.insert(spec.name.clone());
        self.launched_agents.push(TerminalInfo {
            address,
            name: Some(spec.name.clone()),
            cwd: spec.cwd.clone(),
            status_state: "working".to_owned(),
            labels,
            activity: TerminalActivity::default(),
        });
    }

    /// Records the fingerprint stored for `issue_id` in `repo` when its agent launched in this pass.
    pub fn mint(&mut self, repo: &RepoId, issue_id: &IssueId, fingerprint: Fingerprint) {
        self.minted.insert((repo.clone(), issue_id.clone()), fingerprint);
    }

    /// Records that this pass claimed `issue_id` on `repo`.
    pub fn claim_issue(&mut self, repo: &RepoId, issue_id: &IssueId) {
        self.claimed_issues.insert((repo.clone(), issue_id.clone()));
    }

    /// Records that `issue_id` in `repo` passed issue triage in this pass.
    pub fn pass_triage(&mut self, repo: &RepoId, issue_id: &IssueId) {
        self.passed_triage.insert((repo.clone(), issue_id.clone()));
    }

    /// Records that issue triage sent `issue_id` in `repo` back to the maintainer in this pass.
    pub fn send_back(&mut self, repo: &RepoId, issue_id: &IssueId) {
        self.sent_back.insert((repo.clone(), issue_id.clone()));
    }

    /// Records that this pass reverted an unauthorized move to `Ready` on `issue_id` in `repo`.
    pub fn revert_issue(&mut self, repo: &RepoId, issue_id: &IssueId) {
        self.reverted_issues.insert((repo.clone(), issue_id.clone()));
    }

    /// Records that `harness` hit a rate limit and should cool down for the rest of this pass.
    pub fn cool_down(&mut self, harness: &str) {
        self.cooling_harnesses.insert(harness.to_owned());
    }

    /// Records that a terminal was sent a prompt in this pass so later reconcilers treat it as busy.
    pub fn message_terminal(&mut self, address: impl Into<String>) {
        self.messaged_terminals.insert(address.into());
    }

    /// Records comments handed to an agent or skipped in this pass, by key.
    pub fn handle_comments(&mut self, keys: impl IntoIterator<Item = EffectKey>) {
        self.handled_comments.extend(keys);
    }
}

/// Combined read-only view over the pass config, snapshot, diff, ledger snapshot, and in-pass overlay.
#[derive(Debug)]
pub struct WorldView<'a> {
    pub config: &'a DaemonConfig,
    pub snapshot: &'a WorldSnapshot,
    pub diff: &'a WorldDiff,
    pub ledger: &'a LedgerSnapshot,
    pub overlay: &'a PassOverlay,
}

impl<'a> WorldView<'a> {
    /// Iterates over all live terminals, including agents launched earlier in this pass and excluding killed ones.
    pub fn active_terminals(&self) -> impl Iterator<Item = &'a TerminalInfo> {
        self.snapshot
            .terminals
            .iter()
            .chain(self.overlay.launched_agents.iter())
            .filter(|t| !self.overlay.killed_terminals.contains(&t.address))
    }

    /// Returns active terminals whose working directory equals or lies inside `root`.
    pub fn terminals_in(&self, root: &'a Path) -> impl Iterator<Item = &'a TerminalInfo> {
        self.active_terminals().filter(move |t| t.cwd == root || t.cwd.starts_with(root))
    }

    /// Returns the live agents at `stage` labelled with `issue_id` in `repo`.
    pub fn agents_on(
        &self,
        repo: &RepoId,
        issue_id: &IssueId,
        stage: AgentStage,
    ) -> impl Iterator<Item = &'a TerminalInfo> {
        let (repo, issue, stage) = (repo.to_string(), issue_id.to_string(), stage.as_str());
        self.active_terminals().filter(move |t| {
            let label = |key: &str| t.labels.get(key).map(String::as_str);
            label(REPO_LABEL) == Some(repo.as_str())
                && label(ISSUE_LABEL) == Some(issue.as_str())
                && label(STAGE_LABEL) == Some(stage)
        })
    }

    /// Returns whether `terminal` is actively working or was messaged earlier in this pass.
    #[must_use]
    pub fn is_terminal_busy(&self, terminal: &TerminalInfo) -> bool {
        is_busy_status(&terminal.status_state) || self.overlay.messaged_terminals.contains(&terminal.address)
    }

    /// Returns whether `terminal` holds a slot on its harness: a daemon agent holds one while it works or once the
    /// daemon messaged it this pass, and gives it up when it goes idle, done, or into error, though its terminal and
    /// claim stay.
    #[must_use]
    pub fn holds_slot(&self, terminal: &TerminalInfo) -> bool {
        terminal.labels.contains_key(HARNESS_LABEL) && self.is_terminal_busy(terminal)
    }

    /// Counts the agents holding a slot per repository.
    #[must_use]
    pub fn active_runs_by_repo(&self) -> BTreeMap<RepoId, usize> {
        let mut counts = BTreeMap::new();
        for term in self.active_terminals() {
            if self.holds_slot(term)
                && let Some(repo_str) = term.labels.get(REPO_LABEL)
                && let Ok(repo) = RepoId::parse(repo_str)
            {
                *counts.entry(repo).or_insert(0) += 1;
            }
        }
        counts
    }

    /// Returns all live branch checkouts in `repo`, excluding worktrees removed earlier in this pass.
    ///
    /// Returns `None` when `repo` is unknown or its checkouts were not freshly read.
    #[must_use]
    pub fn active_checkouts(&self, repo: &RepoId) -> Option<Vec<&'a Checkout>> {
        let project = self.snapshot.projects.iter().find(|p| &p.repo == repo)?;
        let checkouts = project.checkouts.as_ref()?;
        Some(checkouts.iter().filter(|c| !self.is_worktree_removed(repo, &c.path)).collect())
    }

    /// Returns the fingerprint stored for `issue_id` in `repo`, or minted for it earlier in this pass.
    #[must_use]
    pub fn issue_fingerprint(&self, repo: &RepoId, issue_id: &IssueId) -> Option<&'a Fingerprint> {
        let key = (repo.clone(), issue_id.clone());
        self.ledger.fingerprints.get(&key).or_else(|| self.overlay.minted.get(&key))
    }

    /// Returns the fingerprint `pr`'s body carries when it names work the daemon launched in `repo` and no other open
    /// pull request there carries it. A marker copied into a hand-made pull request names no such work, or names work
    /// two pull requests now claim, and either way counts as none, so the copy never draws an agent to the wrong branch.
    #[must_use]
    pub fn pr_fingerprint(&self, repo: &RepoId, pr: &OpenPullRequest) -> Option<&'a Fingerprint> {
        let fingerprint = Fingerprint::in_body(&pr.body)?;
        let mut known = self.ledger.fingerprints.iter().chain(&self.overlay.minted);
        let stored =
            known.find(|((owner, _), stored)| owner == repo && **stored == fingerprint).map(|(_, stored)| stored)?;
        let open_prs = self.snapshot.projects.iter().find(|project| project.repo == *repo)?.open_prs.as_ref()?;
        let shared = open_prs
            .iter()
            .any(|other| other.number != pr.number && Fingerprint::in_body(&other.body).as_ref() == Some(stored));
        (!shared).then_some(stored)
    }

    /// Resolves the agent carrying `pr`'s fingerprint. A pull request without one has no agent.
    #[must_use]
    pub fn pr_agent(&self, repo: &RepoId, pr: &OpenPullRequest) -> ImplementingAgent<'a> {
        self.pr_fingerprint(repo, pr)
            .map_or(ImplementingAgent::Absent, |fingerprint| self.fingerprinted_agent(fingerprint))
    }

    /// Returns the live agents labelled with `fingerprint`, in any status, `error` included. A terminal without an
    /// agent status is a shell and never counts.
    pub fn live_agents_with(&self, fingerprint: &Fingerprint) -> impl Iterator<Item = &'a TerminalInfo> {
        let fingerprint = fingerprint.as_str().to_owned();
        self.active_terminals().filter(move |t| {
            !t.status_state.is_empty() && t.labels.get(FINGERPRINT_LABEL).is_some_and(|label| *label == fingerprint)
        })
    }

    /// Resolves the agent carrying `fingerprint`, counting agents messaged earlier in this pass as busy.
    #[must_use]
    pub fn fingerprinted_agent(&self, fingerprint: &Fingerprint) -> ImplementingAgent<'a> {
        classify_agents(self.live_agents_with(fingerprint), |t| self.is_terminal_busy(t))
    }

    /// Returns where an agent for work carrying `fingerprint` on `branch` starts in `repo`: the checkout of `branch`
    /// whose git directory carries the fingerprint, or `None` when `branch` is checked out nowhere.
    ///
    /// # Errors
    ///
    /// Returns [`WaitReason::CheckedOutElsewhere`] when `branch` is checked out only without the fingerprint, where
    /// no agent may start and git refuses a second worktree.
    pub fn launch_checkout(
        &self,
        repo: &RepoId,
        fingerprint: &Fingerprint,
        branch: &str,
    ) -> Result<Option<&'a Checkout>, WaitReason> {
        let on_branch: Vec<&'a Checkout> =
            self.active_checkouts(repo).unwrap_or_default().into_iter().filter(|c| c.branch == branch).collect();
        if let Some(carrying) = on_branch.iter().find(|c| c.fingerprint.as_ref() == Some(fingerprint)) {
            return Ok(Some(carrying));
        }
        match on_branch.first() {
            Some(other) => Err(WaitReason::CheckedOutElsewhere { branch: branch.to_owned(), path: other.path.clone() }),
            None => Ok(None),
        }
    }

    /// Returns `(repo, branch)` pairs occupied by working agents or launched earlier in this pass.
    #[must_use]
    pub fn busy_branches(&self) -> BTreeSet<(RepoId, String)> {
        let mut busy = self.overlay.launched_branches.clone();
        for project in &self.snapshot.projects {
            let Some(checkouts) = self.active_checkouts(&project.repo) else {
                continue;
            };
            let working = self.active_terminals().filter(|t| !t.status_state.is_empty() && self.is_terminal_busy(t));
            for terminal in working {
                if let Some(checkout) = innermost_checkout(&terminal.cwd, &checkouts) {
                    busy.insert((project.repo.clone(), checkout.branch.clone()));
                }
            }
        }
        busy
    }

    /// Returns whether `harness` is cooling down in either persisted ledger state or this pass's overlay.
    #[must_use]
    pub fn is_harness_cooling(&self, harness: &str) -> bool {
        self.ledger.cooling_harnesses.contains(harness) || self.overlay.cooling_harnesses.contains(harness)
    }

    /// Returns whether `model` on `harness` is cooling down in persisted ledger state.
    #[must_use]
    pub fn is_model_cooling(&self, harness: &str, model: &str) -> bool {
        self.ledger.cooling_models.iter().any(|(h, m)| h == harness && m == model)
    }

    /// Collects all terminal names currently in use or reserved during this pass.
    #[must_use]
    pub fn taken_terminal_names(&self) -> BTreeSet<String> {
        let mut names = self.overlay.taken_terminal_names.clone();
        for term in self.active_terminals() {
            if let Some(name) = &term.name {
                names.insert(name.clone());
            }
        }
        names
    }

    /// Returns whether `worktree_path` in `repo` has already been removed in this pass.
    #[must_use]
    pub fn is_worktree_removed(&self, repo: &RepoId, worktree_path: &Path) -> bool {
        self.overlay.removed_worktrees.contains(&(repo.clone(), worktree_path.to_path_buf()))
    }

    /// Returns whether `issue_id` in `repo` was claimed earlier in this pass.
    #[must_use]
    pub fn is_issue_claimed(&self, repo: &RepoId, issue_id: &IssueId) -> bool {
        self.overlay.claimed_issues.contains(&(repo.clone(), issue_id.clone()))
    }

    /// Returns whether `issue_id` in `repo` passed issue triage earlier in this pass.
    #[must_use]
    pub fn passed_triage(&self, repo: &RepoId, issue_id: &IssueId) -> bool {
        self.overlay.passed_triage.contains(&(repo.clone(), issue_id.clone()))
    }

    /// Returns whether issue triage sent `issue_id` in `repo` back to the maintainer earlier in this pass.
    #[must_use]
    pub fn was_sent_back(&self, repo: &RepoId, issue_id: &IssueId) -> bool {
        self.overlay.sent_back.contains(&(repo.clone(), issue_id.clone()))
    }

    /// Returns whether `issue_id` in `repo` had an unauthorized `Ready` stage reverted earlier in this pass.
    #[must_use]
    pub fn is_issue_reverted(&self, repo: &RepoId, issue_id: &IssueId) -> bool {
        self.overlay.reverted_issues.contains(&(repo.clone(), issue_id.clone()))
    }

    /// Returns prior CI repair attempts recorded for `(repo, pr_number, head_sha)`.
    #[must_use]
    pub fn ci_repair_attempts(&self, repo: &RepoId, pr_number: u64, head_sha: &str) -> u32 {
        self.ledger.ci_repair_attempts.get(&(repo.clone(), pr_number, head_sha.to_owned())).copied().unwrap_or(0)
    }

    /// Returns prior conflict hand-overs recorded for `(repo, pr_number, head_sha)`.
    #[must_use]
    pub fn conflict_repair_attempts(&self, repo: &RepoId, pr_number: u64, head_sha: &str) -> u64 {
        self.ledger.conflict_repair_attempts.get(&(repo.clone(), pr_number, head_sha.to_owned())).copied().unwrap_or(0)
    }

    /// Returns the branch updates in `repo` whose agent has yet to hear of them.
    #[must_use]
    pub fn pending_branch_updates(&self, repo: &RepoId) -> &'a [BranchUpdate] {
        self.ledger.pending_branch_updates.get(repo).map_or(&[], Vec::as_slice)
    }

    /// Counts the closes of pull request `pr_number` in `repo` that returned its issue, or 0 for a pull request the
    /// mirror did not list as open.
    #[must_use]
    pub fn returns_of(&self, repo: &RepoId, pr_number: u64) -> u64 {
        self.ledger.returns.get(&(repo.clone(), pr_number)).copied().unwrap_or(0)
    }

    /// Returns whether `repo`'s manifest enables the `[spec]` stage.
    #[must_use]
    pub fn is_spec_enabled(&self, repo: &RepoId) -> bool {
        self.snapshot.projects.iter().any(|project| &project.repo == repo && project.spec_enabled)
    }

    /// Returns the claim episode whose submitted spec still waits for an implementing agent on `(repo, issue_id)`.
    #[must_use]
    pub fn awaiting_handover(&self, repo: &RepoId, issue_id: &IssueId) -> Option<u64> {
        self.ledger.awaiting_handover.get(&(repo.clone(), issue_id.clone())).copied()
    }

    /// Returns whether an agent closed the issue on `branch` in `repo` as already solved in its current claim episode
    /// and the branch holds no commits beyond the default branch.
    #[must_use]
    pub fn is_branch_resolved(&self, repo: &RepoId, branch: &str) -> bool {
        self.ledger.resolved_branches.contains(&(repo.clone(), branch.to_owned()))
    }

    /// Returns whether the comment under `key` was handed to an agent or skipped, in an earlier pass or this one.
    #[must_use]
    pub fn is_comment_handled(&self, key: &EffectKey) -> bool {
        self.ledger.handled_comments.contains(key) || self.overlay.handled_comments.contains(key)
    }

    /// Returns when the earliest of `repo`'s snapshot comments that still waits for its agent was created.
    #[must_use]
    pub fn pending_comment_floor(&self, repo: &RepoId) -> Option<u64> {
        let project = self.snapshot.projects.iter().find(|project| &project.repo == repo)?;
        project
            .comments
            .as_ref()?
            .iter()
            .filter(|comment| !self.is_comment_handled(&comment_key(repo, comment)))
            .map(|comment| comment.created_at_epoch_secs)
            .min()
    }

    /// Returns the dispatch episode count for `(repo, issue_id)`.
    #[must_use]
    pub fn claim_episode(&self, repo: &RepoId, issue_id: &IssueId) -> u64 {
        self.ledger.claim_episodes.get(&(repo.clone(), issue_id.clone())).copied().unwrap_or(0)
    }

    /// Returns the live demiurge terminal, if one is running.
    #[must_use]
    pub fn active_demiurge(&self) -> Option<&'a TerminalInfo> {
        self.active_terminals().find(|t| is_demiurge_terminal(t))
    }

    /// Returns whether a demiurge terminal is currently live.
    #[must_use]
    pub fn is_demiurge_live(&self) -> bool {
        self.active_demiurge().is_some()
    }

    /// Returns whether `(repo, issue_id, episode)` has already been reviewed by the demiurge.
    #[must_use]
    pub fn is_spec_reviewed(&self, repo: &RepoId, issue_id: &IssueId, episode: u64) -> bool {
        self.ledger.spec_reviewed.contains(&(repo.clone(), issue_id.clone(), episode))
    }

    /// Returns when the daemon requested a demiurge spec review for `(repo, issue_id, episode)`, if it did.
    #[must_use]
    pub fn spec_review_requested_at(&self, repo: &RepoId, issue_id: &IssueId, episode: u64) -> Option<u64> {
        self.ledger.spec_review_requested_at.get(&(repo.clone(), issue_id.clone(), episode)).copied()
    }
}

/// Test fixtures shared by the reconciler tests.
#[cfg(test)]
pub(crate) mod testing {
    use std::path::Path;

    use super::{FINGERPRINT_LABEL, LedgerSnapshot, Observed, WorldSnapshot};
    use crate::daemon::comment_handover::branch_issue;
    use crate::daemon::implementing_agent::innermost_checkout;
    use crate::fingerprint::{Fingerprint, with_marker};
    use crate::ports::{Checkout, IssueId};

    /// Returns the fingerprint the fixtures give the work on `branch`.
    pub(crate) fn branch_fingerprint(branch: &str) -> Fingerprint {
        let name: String =
            branch.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
        Fingerprint::parse(&format!("{name}-aaaaaa")).unwrap_or_else(|| panic!("no fingerprint for `{branch}`"))
    }

    /// Makes the work in every managed worktree, under `.agents/worktrees/`, the factory's: the worktree, the agents
    /// in it, the open pull requests on its branch and the ledger all carry the branch's fingerprint. The main checkout
    /// stays unfingerprinted, as a hand-made checkout is.
    pub(crate) fn fingerprint_factory_work(snapshot: &mut WorldSnapshot, ledger: &mut LedgerSnapshot) {
        let mut managed: Vec<Checkout> = Vec::new();
        for project in &mut snapshot.projects {
            let issues = project.issues.as_ref().cloned().unwrap_or_default();
            let tracker = project.tracker;
            let Observed::Fresh(checkouts) = &mut project.checkouts else {
                continue;
            };
            for (index, checkout) in checkouts.iter_mut().filter(|c| is_managed(&c.path)).enumerate() {
                let fingerprint = branch_fingerprint(&checkout.branch);
                checkout.fingerprint = Some(fingerprint.clone());
                let issue = branch_issue(&checkout.branch, &issues, tracker)
                    .unwrap_or_else(|| IssueId::Linear(format!("WORK-{index}")));
                ledger.fingerprints.insert((project.repo.clone(), issue), fingerprint.clone());
                if let Observed::Fresh(open_prs) = &mut project.open_prs {
                    for pr in open_prs.iter_mut().filter(|pr| pr.head_ref == checkout.branch) {
                        pr.body = with_marker(&pr.body, &fingerprint);
                    }
                }
                managed.push(checkout.clone());
            }
        }
        let managed: Vec<&Checkout> = managed.iter().collect();
        for terminal in &mut snapshot.terminals {
            if let Some(fingerprint) = innermost_checkout(&terminal.cwd, &managed).and_then(|c| c.fingerprint.as_ref())
            {
                terminal.labels.insert(FINGERPRINT_LABEL.to_owned(), fingerprint.to_string());
            }
        }
    }

    fn is_managed(path: &Path) -> bool {
        path.to_string_lossy().contains("/.agents/worktrees/")
    }
}

#[cfg(test)]
mod tests {
    use crate::fingerprint::Fingerprint;
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};

    use crate::config::{AutoMergeMode, TrackerKind};
    use crate::daemon::implementing_agent::ImplementingAgent;
    use crate::daemon::{DaemonConfig, QueuedIssue, Stage, WaitReason};
    use crate::labels::Priority;
    use crate::ports::Mergeability;
    use crate::ports::{
        AgentLaunchSpec, AgentWork, Checkout, CiFailure, ClosedPullRequest, HeadCi, IssueId, LabelActor,
        LabelChangeKind, ManagedWorktree, ObservedPr, OpenPullRequest, ProjectMirrorState, PullRequestBranchState,
        RepoId, StatusVerdict, TerminalActivity, TerminalInfo, WatchedState,
    };

    use super::{
        AgentStatusChange, CiBaseline, ClosedTerminal, FINGERPRINT_LABEL, HARNESS_LABEL, ISSUE_LABEL, LabelChange,
        LabelSubject, LedgerSnapshot, Observed, PULL_REQUEST_LABEL, PassOverlay, PrHeadMoved, PrOpened, ProjectWorld,
        REPO_LABEL, STAGE_LABEL, SourceFailure, WorktreeState, WorldDiff, WorldSnapshot, WorldView, watched_state,
    };

    fn repo(slug: &str) -> RepoId {
        RepoId::parse(slug).expect("repo")
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    fn queued(number: u64, labels: &[&str], label_actors: Vec<LabelActor>) -> QueuedIssue {
        QueuedIssue {
            repo: repo("acme/green"),
            issue_id: IssueId::GitHub(number),
            stage: Stage::Triage,
            title: "Work".to_owned(),
            priority: Priority::Unset,
            issue_type: None,
            labels: strings(labels),
            created_at: "2026-12-07T00:00:00Z".to_owned(),
            branch_hint: None,
            open_blockers: Vec::new(),
            stage_actor: None,
            previous_stage: None,
            label_actors,
        }
    }

    fn open_pr(number: u64, labels: &[&str]) -> OpenPullRequest {
        OpenPullRequest {
            number,
            title: "Work".to_owned(),
            head_sha: "sha".to_owned(),
            head_ref: format!("egregore/issue-{number}"),
            base_ref: "main".to_owned(),
            labels: strings(labels),
            ci: HeadCi::Passed,
            review_triage: None,
            body: String::new(),
            label_actors: Vec::new(),
            mergeable: Mergeability::Unknown,
            unresolved_threads: false,
        }
    }

    fn green_world(issues: Observed<Vec<QueuedIssue>>, open_prs: Vec<OpenPullRequest>) -> ProjectWorld {
        ProjectWorld {
            repo: repo("acme/green"),
            spec_enabled: false,
            triage_on_fail: crate::config::TriageOnFail::default(),
            default_branch: "main".to_owned(),
            forge: crate::config::ForgeKind::GitHub,
            tracker: TrackerKind::GitHub,
            maintainer: "acme".to_owned(),
            default_branch_failure: Observed::Fresh(None),
            issues,
            closed_issues: Observed::Fresh(Vec::new()),
            open_prs: Observed::Fresh(open_prs),
            closed_prs: Observed::Fresh(Vec::new()),
            worktrees: Observed::Fresh(Vec::new()),
            checkouts: Observed::Fresh(Vec::new()),
            comments: Observed::Fresh(Vec::new()),
            stacked_prs: Observed::Skipped,
            auto_merge: AutoMergeMode::Off,
            merge_state: Observed::Skipped,
            failed_runs: Observed::Skipped,
        }
    }

    fn agent(address: &str, slug: &str, state: &str) -> TerminalInfo {
        TerminalInfo {
            address: address.to_owned(),
            name: None,
            cwd: PathBuf::from("/work"),
            status_state: state.to_owned(),
            labels: BTreeMap::from([
                (HARNESS_LABEL.to_owned(), "claude".to_owned()),
                (REPO_LABEL.to_owned(), slug.to_owned()),
                (STAGE_LABEL.to_owned(), "implement".to_owned()),
                (ISSUE_LABEL.to_owned(), "#11".to_owned()),
            ]),
            activity: TerminalActivity { status_message: Some("overloaded".to_owned()), ..TerminalActivity::default() },
        }
    }

    fn diff_since(
        watched: Option<WatchedState>,
        project: ProjectWorld,
        terminals: Vec<TerminalInfo>,
    ) -> super::ProjectDiff {
        let previous =
            BTreeMap::from([(project.repo.clone(), ProjectMirrorState { watched, ..ProjectMirrorState::default() })]);
        let snapshot = WorldSnapshot { projects: vec![project], terminals, current_hour: 14, now_epoch_secs: 200 };
        WorldDiff::compute(&previous, &snapshot).projects.remove(0)
    }

    fn watching_issue_12(labels: &[&str]) -> WatchedState {
        WatchedState { issue_labels: BTreeMap::from([("#12".to_owned(), strings(labels))]), ..WatchedState::default() }
    }

    #[test]
    fn a_label_added_names_its_actor_and_one_removed_without_a_reported_actor_names_none() {
        let actors = vec![LabelActor {
            label: "egregore:implementation".to_owned(),
            change: LabelChangeKind::Added,
            actor: "github-actions[bot]".to_owned(),
            at_epoch_secs: 150,
        }];
        let now = queued(12, &["egregore:implementation", "p2"], actors);

        let diff = diff_since(
            Some(watching_issue_12(&["egregore:triage", "p2"])),
            green_world(Observed::Fresh(vec![now]), Vec::new()),
            Vec::new(),
        );

        let issue = LabelSubject::Issue(IssueId::GitHub(12));
        assert_eq!(
            diff.label_changes,
            [
                LabelChange {
                    subject: issue.clone(),
                    label: "egregore:triage".to_owned(),
                    change: LabelChangeKind::Removed,
                    actor: None,
                },
                LabelChange {
                    subject: issue,
                    label: "egregore:implementation".to_owned(),
                    change: LabelChangeKind::Added,
                    actor: Some("github-actions[bot]".to_owned()),
                },
            ]
        );
    }

    #[test]
    fn a_newly_listed_issue_or_pull_request_logs_its_labels_as_added_and_a_dropped_issue_is_unlisted() {
        let watched = WatchedState {
            issue_labels: BTreeMap::from([("#12".to_owned(), strings(&["egregore:triage"]))]),
            pr_labels: BTreeMap::from([(9, strings(&["egregore:bypass"]))]),
            agent_states: BTreeMap::new(),
        };
        let world = green_world(
            Observed::Fresh(vec![queued(13, &["egregore:triage"], Vec::new())]),
            vec![open_pr(9, &["egregore:bypass"]), open_pr(10, &["egregore:bypass"])],
        );

        let diff = diff_since(Some(watched), world, Vec::new());

        let subjects: Vec<(&LabelSubject, &str, LabelChangeKind)> =
            diff.label_changes.iter().map(|c| (&c.subject, c.label.as_str(), c.change)).collect();
        assert_eq!(
            subjects,
            [
                (&LabelSubject::Issue(IssueId::GitHub(13)), "egregore:triage", LabelChangeKind::Added),
                (&LabelSubject::PullRequest(10), "egregore:bypass", LabelChangeKind::Added),
            ]
        );
        assert_eq!(diff.unlisted_issues, ["#12"]);
    }

    #[test]
    fn no_baseline_or_a_failed_issue_listing_reports_no_label_or_agent_changes() {
        let issues = || Observed::Fresh(vec![queued(12, &["egregore:triage"], Vec::new())]);
        let failed = Observed::Failed(SourceFailure { call: "list open issues", message: "502".to_owned() });
        let idle = || vec![agent("t7", "acme/green", "idle")];

        let unwatched = diff_since(None, green_world(issues(), vec![open_pr(9, &["x"])]), idle());
        let after_failure = diff_since(Some(watching_issue_12(&["p2"])), green_world(failed, Vec::new()), idle());

        assert!(unwatched.label_changes.is_empty(), "{:?}", unwatched.label_changes);
        assert!(unwatched.unlisted_issues.is_empty());
        assert!(unwatched.agent_changes.is_empty());
        assert!(after_failure.label_changes.is_empty(), "{:?}", after_failure.label_changes);
        assert!(after_failure.unlisted_issues.is_empty());
    }

    #[test]
    fn an_agent_that_goes_idle_done_or_into_error_is_reported_and_other_moves_are_not() {
        let watched = WatchedState {
            agent_states: [
                ("t1", "working"),
                ("t2", "working"),
                ("t3", "working"),
                ("t4", "idle"),
                ("t5", "idle"),
                ("t7", "working"),
            ]
            .into_iter()
            .map(|(address, state)| (address.to_owned(), state.to_owned()))
            .collect(),
            ..WatchedState::default()
        };
        let terminals = vec![
            agent("t1", "acme/green", "idle"),
            agent("t2", "acme/green", "error"),
            agent("t3", "acme/green", "done"),
            agent("t4", "acme/green", "idle"),
            agent("t5", "acme/green", "working"),
            agent("t6", "acme/green", "idle"),
            agent("t7", "acme/red", "idle"),
        ];

        let diff = diff_since(Some(watched), green_world(Observed::Fresh(Vec::new()), Vec::new()), terminals);

        let reported: Vec<(&str, &str)> =
            diff.agent_changes.iter().map(|c| (c.address.as_str(), c.state.as_str())).collect();
        assert_eq!(reported, [("t1", "idle"), ("t2", "error"), ("t3", "done")]);
        assert_eq!(
            diff.agent_changes[1],
            AgentStatusChange {
                address: "t2".to_owned(),
                stage: Some("implement".to_owned()),
                work: Some("#11".to_owned()),
                state: "error".to_owned(),
                message: Some("overloaded".to_owned()),
            }
        );
    }

    #[test]
    fn the_saved_baseline_keeps_earlier_issue_labels_when_the_listing_failed_and_only_this_repos_agents() {
        let previous = watching_issue_12(&["egregore:triage"]);
        let failed = Observed::Failed(SourceFailure { call: "list open issues", message: "502".to_owned() });
        let terminals = [agent("t1", "acme/green", "working"), agent("t2", "acme/red", "idle")];

        let after_failure =
            watched_state(Some(&previous), &green_world(failed.clone(), vec![open_pr(9, &["x"])]), terminals.iter())
                .expect("a baseline carries forward");
        let fresh =
            watched_state(Some(&previous), &green_world(Observed::Fresh(Vec::new()), Vec::new()), terminals.iter())
                .expect("a fresh listing makes a baseline");
        let first_after_failure = watched_state(None, &green_world(failed, Vec::new()), terminals.iter());

        assert_eq!(after_failure.issue_labels, previous.issue_labels);
        assert_eq!(after_failure.pr_labels, BTreeMap::from([(9, strings(&["x"]))]));
        assert_eq!(after_failure.agent_states, BTreeMap::from([("t1".to_owned(), "working".to_owned())]));
        assert!(fresh.issue_labels.is_empty());
        assert_eq!(first_after_failure, None, "the first baseline waits for a fresh listing");
    }

    #[test]
    fn world_diff_detects_ci_triage_and_closed_pr_transitions() {
        let green = repo("acme/green");
        let previous = BTreeMap::from([(
            green.clone(),
            ProjectMirrorState {
                comments_cursor: Some(100),
                closed_prs_cursor: Some(100),
                observed_prs: vec![ObservedPr {
                    number: 7,
                    head_sha: "sha-1".to_owned(),
                    head_ref: "feat/x".to_owned(),
                    base_ref: "main".to_owned(),
                    ci_key: "passed".to_owned(),
                    review_triage: Some(StatusVerdict {
                        state: "pending".to_owned(),
                        description: "Wait".to_owned(),
                        creator: Some("github-actions[bot]".to_owned()),
                    }),
                }],
                watched: None,
            },
        )]);

        let snapshot = WorldSnapshot {
            projects: vec![ProjectWorld {
                auto_merge: AutoMergeMode::Off,
                merge_state: Observed::Skipped,
                failed_runs: Observed::Skipped,
                repo: green.clone(),
                maintainer: green.owner.clone(),
                spec_enabled: false,
                triage_on_fail: crate::config::TriageOnFail::default(),
                default_branch: "main".to_owned(),
                stacked_prs: Observed::Skipped,
                forge: crate::config::ForgeKind::GitHub,
                tracker: TrackerKind::GitHub,
                default_branch_failure: Observed::Fresh(None),
                issues: Observed::Fresh(Vec::new()),
                closed_issues: Observed::Fresh(Vec::new()),
                open_prs: Observed::Fresh(vec![OpenPullRequest {
                    mergeable: Mergeability::Unknown,
                    unresolved_threads: false,
                    number: 7,
                    title: "Add feature".to_owned(),
                    head_sha: "sha-1".to_owned(),
                    head_ref: "feat/x".to_owned(),
                    base_ref: "main".to_owned(),
                    labels: Vec::new(),
                    ci: HeadCi::Failed(CiFailure {
                        workflow_name: "CI".to_owned(),
                        run_url: "https://ci.example/9".to_owned(),
                        failed_at_epoch_secs: 150,
                        has_newer_run: false,
                    }),
                    review_triage: Some(StatusVerdict {
                        state: "success".to_owned(),
                        description: "Pass".to_owned(),
                        creator: Some("github-actions[bot]".to_owned()),
                    }),
                    body: String::new(),
                    label_actors: Vec::new(),
                }]),
                closed_prs: Observed::Fresh(vec![ClosedPullRequest {
                    number: 5,
                    head_ref: "feat/old".to_owned(),
                    base_ref: "main".to_owned(),
                    labels: Vec::new(),
                    merged: true,
                    closed_at_epoch_secs: 180,
                    body: String::new(),
                }]),
                worktrees: Observed::Fresh(Vec::new()),
                comments: Observed::Fresh(Vec::new()),
                checkouts: Observed::Fresh(Vec::new()),
            }],
            terminals: Vec::new(),
            current_hour: 14,
            now_epoch_secs: 200,
        };

        let diff = WorldDiff::compute(&previous, &snapshot);
        assert_eq!(diff.projects.len(), 1);
        let project = &diff.projects[0];
        assert_eq!(project.closed_prs.len(), 1);
        assert_eq!(project.ci_changed.len(), 1);
        assert_eq!(project.ci_changed[0].previous, CiBaseline::Head("passed".to_owned()));
        assert_eq!(project.triage_changed.len(), 1);
        assert_eq!(project.triage_changed[0].current.as_ref().map(|v| v.state.as_str()), Some("success"));
    }

    fn observed_pr(number: u64, head_sha: &str, ci_key: &str) -> ObservedPr {
        ObservedPr {
            number,
            head_sha: head_sha.to_owned(),
            head_ref: format!("egregore/issue-{number}"),
            base_ref: "main".to_owned(),
            ci_key: ci_key.to_owned(),
            review_triage: None,
        }
    }

    fn pr_at(number: u64, head_sha: &str) -> OpenPullRequest {
        OpenPullRequest { head_sha: head_sha.to_owned(), ..open_pr(number, &[]) }
    }

    fn mirror_with(observed: Vec<ObservedPr>, watched: Option<WatchedState>) -> ProjectMirrorState {
        ProjectMirrorState { observed_prs: observed, watched, ..ProjectMirrorState::default() }
    }

    fn diff_against(previous: ProjectMirrorState, open_prs: Vec<OpenPullRequest>) -> super::ProjectDiff {
        let world = green_world(Observed::Fresh(Vec::new()), open_prs);
        let previous = BTreeMap::from([(world.repo.clone(), previous)]);
        let snapshot =
            WorldSnapshot { projects: vec![world], terminals: Vec::new(), current_hour: 14, now_epoch_secs: 200 };
        WorldDiff::compute(&previous, &snapshot).projects.remove(0)
    }

    #[test]
    fn a_pull_request_missing_from_the_watched_baseline_is_opened_with_the_issue_its_branch_names() {
        let watched = WatchedState { pr_labels: BTreeMap::from([(9, Vec::new())]), ..WatchedState::default() };

        let diff =
            diff_against(mirror_with(Vec::new(), Some(watched)), vec![pr_at(9, "aaaaaaa1"), pr_at(148, "1a2b3c4d")]);

        assert_eq!(
            diff.opened_prs,
            [PrOpened {
                pr_number: 148,
                head_ref: "egregore/issue-148".to_owned(),
                head_sha: "1a2b3c4d".to_owned(),
                issue: Some(148),
            }]
        );
    }

    #[test]
    fn an_opened_pull_request_whose_branch_and_body_name_no_issue_closes_none() {
        let mut pr = pr_at(5, "1a2b3c4d");
        pr.head_ref = "scratch".to_owned();

        let diff = diff_against(mirror_with(Vec::new(), Some(WatchedState::default())), vec![pr]);

        assert_eq!(diff.opened_prs.len(), 1);
        assert_eq!(diff.opened_prs[0].issue, None);
    }

    #[test]
    fn a_moved_head_with_passing_ci_on_both_heads_logs_the_move_and_a_ci_change_with_no_earlier_state() {
        let previous = mirror_with(vec![observed_pr(167, "7d1f6e0aa", "passed")], None);

        let diff = diff_against(previous, vec![pr_at(167, "b8c019eaa")]);

        assert_eq!(
            diff.moved_heads,
            [PrHeadMoved { pr_number: 167, from: "7d1f6e0aa".to_owned(), to: "b8c019eaa".to_owned() }]
        );
        assert_eq!(diff.ci_changed.len(), 1);
        assert_eq!(diff.ci_changed[0].previous, CiBaseline::OtherHead);
    }

    #[test]
    fn an_unmoved_head_with_unchanged_ci_reports_neither_a_move_nor_a_ci_change() {
        let previous = mirror_with(vec![observed_pr(167, "7d1f6e0aa", "passed")], None);

        let diff = diff_against(previous, vec![pr_at(167, "7d1f6e0aa")]);

        assert!(diff.moved_heads.is_empty());
        assert!(diff.ci_changed.is_empty());
    }

    #[test]
    fn the_first_pass_with_no_baseline_logs_no_opened_or_moved_pull_request() {
        let diff = diff_against(ProjectMirrorState::default(), vec![pr_at(168, "1a2b3c4d")]);

        assert!(diff.opened_prs.is_empty());
        assert!(diff.moved_heads.is_empty());
        assert_eq!(diff.ci_changed[0].previous, CiBaseline::Unseen);
    }

    #[test]
    fn world_view_applies_overlay_deltas_without_mutating_snapshot() {
        let green = repo("acme/green");
        let wt_path = PathBuf::from("/work/wt-1");
        let snapshot = WorldSnapshot {
            projects: vec![ProjectWorld {
                auto_merge: AutoMergeMode::Off,
                merge_state: Observed::Skipped,
                failed_runs: Observed::Skipped,
                repo: green.clone(),
                maintainer: green.owner.clone(),
                spec_enabled: false,
                triage_on_fail: crate::config::TriageOnFail::default(),
                default_branch: "main".to_owned(),
                stacked_prs: Observed::Skipped,
                forge: crate::config::ForgeKind::GitHub,
                tracker: TrackerKind::GitHub,
                default_branch_failure: Observed::Fresh(None),
                issues: Observed::Fresh(Vec::new()),
                closed_issues: Observed::Fresh(Vec::new()),
                open_prs: Observed::Fresh(Vec::new()),
                closed_prs: Observed::Fresh(Vec::new()),
                worktrees: Observed::Fresh(vec![WorktreeState {
                    worktree: ManagedWorktree {
                        path: wt_path.clone(),
                        branch: "egregore/1".to_owned(),
                        head: "abc".to_owned(),
                        fingerprint: None,
                    },
                    pull_request: PullRequestBranchState::Open,
                    dirty: false,
                }]),
                comments: Observed::Fresh(Vec::new()),
                checkouts: Observed::Fresh(vec![Checkout {
                    path: wt_path.clone(),
                    branch: "egregore/1".to_owned(),
                    head: "abc".to_owned(),
                    fingerprint: None,
                }]),
            }],
            terminals: vec![TerminalInfo {
                address: "t1".to_owned(),
                name: Some("sigil".to_owned()),
                cwd: wt_path.clone(),
                status_state: "working".to_owned(),
                labels: BTreeMap::from([
                    (HARNESS_LABEL.to_owned(), "claude".to_owned()),
                    (REPO_LABEL.to_owned(), green.to_string()),
                ]),
                activity: TerminalActivity::default(),
            }],
            current_hour: 14,
            now_epoch_secs: 200,
        };

        let mut overlay = PassOverlay::default();
        overlay.remove_worktree(
            &green,
            &wt_path,
            &[ClosedTerminal { address: "t1".to_owned(), sigil: None, stage: None }],
        );
        overlay.cool_down("claude");
        overlay.claim_issue(&green, &IssueId::GitHub(9));
        overlay.add_agent(
            &AgentLaunchSpec {
                name: "sigil-2".to_owned(),
                title: "#9: Work".to_owned(),
                heading: "(#9) Work".to_owned(),
                repo: green.clone(),
                harness: "antigravity".to_owned(),
                model: "gemini".to_owned(),
                effort: "high".to_owned(),
                work: AgentWork::Implement(IssueId::GitHub(9)),
                prompt: "go".to_owned(),
                worktree: PathBuf::from("/work/wt-9"),
                branch: "egregore/9".to_owned(),
                cargo_target_dir: None,
                environment: crate::environment::AgentEnvironment::demiurge_outside_projects(),
                fingerprint: Fingerprint::parse("tst-abc123").expect("fingerprint"),
            },
            "t2".to_owned(),
        );

        let cfg = DaemonConfig::parse("").expect("default");
        let diff = WorldDiff::default();
        let ledger = LedgerSnapshot::default();
        let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

        assert!(view.is_worktree_removed(&green, &wt_path));
        assert!(view.is_harness_cooling("claude"));
        assert!(view.is_issue_claimed(&green, &IssueId::GitHub(9)));
        assert_eq!(view.fingerprinted_agent(&fingerprint("tst-abc123")), ImplementingAgent::Busy, "launched this pass");
        assert_eq!(view.active_runs_by_repo().get(&green).copied(), Some(1));
        assert_eq!(view.busy_branches(), BTreeSet::from([(green, "egregore/9".to_owned())]));
        assert_eq!(view.taken_terminal_names(), BTreeSet::from(["sigil-2".to_owned()]));
        assert_eq!(snapshot.terminals.len(), 1);
    }

    #[test]
    fn a_repair_agent_launched_this_pass_names_its_pull_request_and_no_issue() {
        let mut overlay = PassOverlay::default();
        overlay.add_agent(
            &AgentLaunchSpec {
                name: "fxc".to_owned(),
                title: "PR #47: Fix CI".to_owned(),
                heading: "(PR #47) Fix CI".to_owned(),
                repo: repo("acme/green"),
                harness: "claude".to_owned(),
                model: "opus".to_owned(),
                effort: "high".to_owned(),
                work: AgentWork::Repair { pr_number: 47 },
                prompt: "repair".to_owned(),
                worktree: PathBuf::from("/work/pr-47"),
                branch: "fix/ci".to_owned(),
                cargo_target_dir: None,
                environment: crate::environment::AgentEnvironment::demiurge_outside_projects(),
                fingerprint: Fingerprint::parse("tst-abc123").expect("fingerprint"),
            },
            "t3".to_owned(),
        );

        let labels = &overlay.launched_agents[0].labels;

        assert_eq!(labels.get(STAGE_LABEL).map(String::as_str), Some("repair"));
        assert_eq!(labels.get(PULL_REQUEST_LABEL).map(String::as_str), Some("47"));
        assert_eq!(labels.get(ISSUE_LABEL), None);
        assert_eq!(labels.get(FINGERPRINT_LABEL).map(String::as_str), Some("tst-abc123"));
    }

    fn fingerprint(raw: &str) -> Fingerprint {
        Fingerprint::parse(raw).expect("fingerprint")
    }

    fn terminal(address: &str, cwd: &Path, status: &str, fingerprint: Option<&str>) -> TerminalInfo {
        let mut labels = BTreeMap::from([
            (HARNESS_LABEL.to_owned(), "claude".to_owned()),
            (REPO_LABEL.to_owned(), "acme/green".to_owned()),
        ]);
        if let Some(fingerprint) = fingerprint {
            labels.insert(FINGERPRINT_LABEL.to_owned(), fingerprint.to_owned());
        }
        TerminalInfo {
            address: address.to_owned(),
            name: Some(address.to_owned()),
            cwd: cwd.to_path_buf(),
            status_state: status.to_owned(),
            labels,
            activity: TerminalActivity::default(),
        }
    }

    /// A main checkout with a hand-started agent, and a worktree carrying `wrk-aaaaaa` with its agent.
    fn fingerprinted_world(agent_status: &str) -> WorldSnapshot {
        let main_path = PathBuf::from("/repo");
        let wt_path = PathBuf::from("/repo/.agents/worktrees/issue-7");
        let main = Checkout {
            path: main_path.clone(),
            branch: "hand-branch".to_owned(),
            head: "aaa".to_owned(),
            fingerprint: None,
        };
        let worktree = Checkout {
            path: wt_path.clone(),
            branch: "egregore/7".to_owned(),
            head: "bbb".to_owned(),
            fingerprint: Some(fingerprint("wrk-aaaaaa")),
        };
        WorldSnapshot {
            projects: vec![ProjectWorld {
                auto_merge: AutoMergeMode::Off,
                merge_state: Observed::Skipped,
                failed_runs: Observed::Skipped,
                repo: repo("acme/green"),
                maintainer: "acme".to_owned(),
                spec_enabled: false,
                triage_on_fail: crate::config::TriageOnFail::default(),
                default_branch: "main".to_owned(),
                stacked_prs: Observed::Skipped,
                forge: crate::config::ForgeKind::GitHub,
                tracker: TrackerKind::GitHub,
                default_branch_failure: Observed::Fresh(None),
                issues: Observed::Fresh(Vec::new()),
                closed_issues: Observed::Fresh(Vec::new()),
                open_prs: Observed::Fresh(Vec::new()),
                closed_prs: Observed::Fresh(Vec::new()),
                worktrees: Observed::Fresh(Vec::new()),
                comments: Observed::Fresh(Vec::new()),
                checkouts: Observed::Fresh(vec![main, worktree]),
            }],
            terminals: vec![
                terminal("t-shell", &wt_path, "", Some("wrk-aaaaaa")),
                terminal("t-hand", &main_path.join("crates"), "working", None),
                terminal("t-wt", &wt_path, agent_status, Some("wrk-aaaaaa")),
            ],
            current_hour: 14,
            now_epoch_secs: 200,
        }
    }

    fn ledger_with(issue: u64, raw: &str) -> LedgerSnapshot {
        let fingerprints = BTreeMap::from([((repo("acme/green"), IssueId::GitHub(issue)), fingerprint(raw))]);
        LedgerSnapshot { fingerprints, ..LedgerSnapshot::default() }
    }

    fn marked(body: &str) -> OpenPullRequest {
        OpenPullRequest {
            number: 3,
            title: "Fix".to_owned(),
            head_sha: "sha".to_owned(),
            head_ref: "egregore/7".to_owned(),
            base_ref: "main".to_owned(),
            labels: Vec::new(),
            ci: crate::ports::HeadCi::Passed,
            review_triage: None,
            body: body.to_owned(),
            label_actors: Vec::new(),
            mergeable: crate::ports::Mergeability::Clean,
            unresolved_threads: false,
        }
    }

    #[test]
    fn the_agent_carrying_a_fingerprint_answers_for_it_and_a_shell_or_hand_started_agent_never_does() {
        let (green, snapshot) = (repo("acme/green"), fingerprinted_world("idle"));
        let (cfg, diff, ledger) =
            (DaemonConfig::parse("").expect("default"), WorldDiff::default(), ledger_with(7, "wrk-aaaaaa"));
        let mut overlay = PassOverlay::default();
        let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

        assert_eq!(
            view.fingerprinted_agent(&fingerprint("wrk-aaaaaa")),
            ImplementingAgent::Ready(&snapshot.terminals[2])
        );
        assert_eq!(view.fingerprinted_agent(&fingerprint("thr-bbbbbb")), ImplementingAgent::Absent);
        let launch = |fingerprint: &Fingerprint, branch: &str| {
            view.launch_checkout(&green, fingerprint, branch).map(|c| c.map(|c| c.branch.clone()))
        };
        assert_eq!(launch(&fingerprint("wrk-aaaaaa"), "egregore/7"), Ok(Some("egregore/7".to_owned())));
        assert_eq!(launch(&fingerprint("wrk-aaaaaa"), "feature/unchecked"), Ok(None));
        assert!(
            matches!(launch(&fingerprint("thr-bbbbbb"), "egregore/7"), Err(WaitReason::CheckedOutElsewhere { .. })),
            "a checkout carrying other work takes no agent for this one"
        );
        assert!(matches!(
            launch(&fingerprint("wrk-aaaaaa"), "hand-branch"),
            Err(WaitReason::CheckedOutElsewhere { branch, .. }) if branch == "hand-branch"
        ));
        assert_eq!(view.busy_branches(), BTreeSet::from([(green.clone(), "hand-branch".to_owned())]));

        overlay.message_terminal("t-wt");
        let messaged = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };
        assert_eq!(messaged.fingerprinted_agent(&fingerprint("wrk-aaaaaa")), ImplementingAgent::Busy);
        assert_eq!(
            messaged.busy_branches(),
            BTreeSet::from([(green.clone(), "hand-branch".to_owned()), (green, "egregore/7".to_owned())])
        );
    }

    #[test]
    fn an_agent_that_stopped_on_an_error_keeps_its_fingerprint() {
        let snapshot = fingerprinted_world("error");
        let (cfg, diff, ledger, overlay) = (
            DaemonConfig::parse("").expect("default"),
            WorldDiff::default(),
            LedgerSnapshot::default(),
            PassOverlay::default(),
        );
        let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

        assert_eq!(
            view.fingerprinted_agent(&fingerprint("wrk-aaaaaa")),
            ImplementingAgent::Errored(&snapshot.terminals[2])
        );
        assert_eq!(
            view.live_agents_with(&fingerprint("wrk-aaaaaa")).map(|t| t.address.as_str()).collect::<Vec<_>>(),
            ["t-wt"]
        );
    }

    #[test]
    fn a_pull_request_carries_a_fingerprint_only_when_its_marker_names_work_the_daemon_launched() {
        let (green, snapshot) = (repo("acme/green"), fingerprinted_world("idle"));
        let (cfg, diff, ledger) =
            (DaemonConfig::parse("").expect("default"), WorldDiff::default(), ledger_with(7, "wrk-aaaaaa"));
        let mut overlay = PassOverlay::default();
        let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };
        let known = marked(&fingerprint("wrk-aaaaaa").marker());
        let copied = marked(&fingerprint("cpd-cccccc").marker());

        assert_eq!(view.pr_fingerprint(&green, &known), Some(&fingerprint("wrk-aaaaaa")));
        assert_eq!(view.pr_fingerprint(&repo("acme/other"), &known), None);
        assert_eq!(view.pr_fingerprint(&green, &copied), None);
        assert_eq!(view.pr_fingerprint(&green, &marked("Closes #7.")), None);

        overlay.mint(&green, &IssueId::GitHub(8), fingerprint("cpd-cccccc"));
        let minted = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };
        assert_eq!(minted.pr_fingerprint(&green, &copied), Some(&fingerprint("cpd-cccccc")));
        assert_eq!(minted.issue_fingerprint(&green, &IssueId::GitHub(8)), Some(&fingerprint("cpd-cccccc")));
        assert_eq!(minted.issue_fingerprint(&green, &IssueId::GitHub(7)), Some(&fingerprint("wrk-aaaaaa")));
        assert_eq!(minted.issue_fingerprint(&green, &IssueId::GitHub(9)), None);
    }

    #[test]
    fn a_marker_two_open_pull_requests_carry_names_neither_of_them() {
        let green = repo("acme/green");
        let factory = marked(&fingerprint("wrk-aaaaaa").marker());
        let copy = OpenPullRequest { number: 40, head_ref: "hand/x".to_owned(), ..factory.clone() };
        let with_prs = |open_prs: Vec<OpenPullRequest>| {
            let mut snapshot = fingerprinted_world("idle");
            snapshot.projects[0].open_prs = Observed::Fresh(open_prs);
            snapshot
        };
        let (alone, shared) = (with_prs(vec![factory.clone()]), with_prs(vec![factory.clone(), copy.clone()]));
        let (cfg, diff, ledger, overlay) = (
            DaemonConfig::parse("").expect("default"),
            WorldDiff::default(),
            ledger_with(7, "wrk-aaaaaa"),
            PassOverlay::default(),
        );
        let view = |snapshot| WorldView { config: &cfg, snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

        assert_eq!(view(&alone).pr_fingerprint(&green, &factory), Some(&fingerprint("wrk-aaaaaa")));
        assert_eq!(view(&shared).pr_fingerprint(&green, &factory), None);
        assert_eq!(view(&shared).pr_fingerprint(&green, &copy), None);
        assert_eq!(view(&shared).pr_agent(&green, &copy), ImplementingAgent::Absent);
    }

    #[test]
    fn world_view_returns_none_checkouts_when_checkouts_not_fresh() {
        let green = repo("acme/green");
        let snapshot = WorldSnapshot {
            projects: vec![ProjectWorld {
                auto_merge: AutoMergeMode::Off,
                merge_state: Observed::Skipped,
                failed_runs: Observed::Skipped,
                repo: green.clone(),
                maintainer: green.owner.clone(),
                spec_enabled: false,
                triage_on_fail: crate::config::TriageOnFail::default(),
                default_branch: "main".to_owned(),
                stacked_prs: Observed::Skipped,
                forge: crate::config::ForgeKind::GitHub,
                tracker: TrackerKind::GitHub,
                default_branch_failure: Observed::Fresh(None),
                issues: Observed::Fresh(Vec::new()),
                closed_issues: Observed::Fresh(Vec::new()),
                open_prs: Observed::Fresh(Vec::new()),
                closed_prs: Observed::Fresh(Vec::new()),
                worktrees: Observed::Skipped,
                comments: Observed::Fresh(Vec::new()),
                checkouts: Observed::Failed(SourceFailure { call: "list checkouts", message: "git failed".to_owned() }),
            }],
            terminals: Vec::new(),
            current_hour: 14,
            now_epoch_secs: 200,
        };
        let cfg = DaemonConfig::parse("").expect("default");
        let diff = WorldDiff::default();
        let ledger = LedgerSnapshot::default();
        let overlay = PassOverlay::default();
        let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

        assert_eq!(view.active_checkouts(&green), None);
        assert_eq!(view.launch_checkout(&green, &fingerprint("mn-aaaaaa"), "main"), Ok(None));
        assert!(view.busy_branches().is_empty());
    }
}
