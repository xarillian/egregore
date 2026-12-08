//! Immutable world snapshot, persisted diff transitions, and in-pass overlay for pure daemon reconcilers.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::config::{AutoMergeMode, TrackerKind};
use crate::daemon::comment_handover::comment_key;
use crate::daemon::effect::EffectKey;
pub use crate::daemon::implementing_agent::is_busy_status;
use crate::daemon::implementing_agent::{ImplementingAgent, find_implementing_agent_in};
use crate::daemon::{DaemonConfig, QueuedIssue};
use crate::ports::{
    AgentLaunchSpec, AgentStage, BranchPullRequest, BranchUpdate, Checkout, ClosedIssue, ClosedPullRequest,
    ForgeComment, HeadCi, IssueId, ManagedWorktree, OpenPullRequest, ProjectMirrorState, PullRequestBranchState,
    RepoId, StatusVerdict, TerminalActivity, TerminalInfo,
};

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
            | Resource::MergeState.bit(),
    );

    /// Lightweight resource set inspected by read-only status reporting.
    pub const STATUS: Self = Self(
        Resource::BranchCi.bit() | Resource::OpenIssues.bit() | Resource::OpenPrs.bit() | Resource::Worktrees.bit(),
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
    pub tracker: TrackerKind,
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
}

impl ProjectWorld {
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

/// Pull request whose head CI state changed since the previous pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrCiChange {
    pub pr_number: u64,
    pub head_sha: String,
    pub head_ref: String,
    pub previous: Option<String>,
    pub current: HeadCi,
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

/// Changes detected for one repository between the previous persisted mirror and the current snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectDiff {
    pub repo: RepoId,
    pub closed_prs: Vec<ClosedPullRequest>,
    pub ci_changed: Vec<PrCiChange>,
    pub triage_changed: Vec<PrTriageChange>,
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
                project_diff(prior, project)
            })
            .collect();
        Self { projects }
    }
}

fn project_diff(previous: Option<&ProjectMirrorState>, project: &ProjectWorld) -> ProjectDiff {
    let closed_prs = project.closed_prs.as_ref().cloned().unwrap_or_default();
    let mut ci_changed = Vec::new();
    let mut triage_changed = Vec::new();

    if let Some(open_prs) = project.open_prs.as_ref() {
        for pr in open_prs {
            let prior_pr = previous.and_then(|state| state.observed_prs.iter().find(|obs| obs.number == pr.number));
            let ci_key = pr.ci.summary_key();
            if prior_pr.is_none_or(|obs| obs.ci_key != ci_key || obs.head_sha != pr.head_sha) {
                ci_changed.push(PrCiChange {
                    pr_number: pr.number,
                    head_sha: pr.head_sha.clone(),
                    head_ref: pr.head_ref.clone(),
                    previous: prior_pr.map(|obs| obs.ci_key.clone()),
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

    ProjectDiff { repo: project.repo.clone(), closed_prs, ci_changed, triage_changed }
}

/// Preloaded ledger state read once during observation so reconcilers stay pure and synchronous.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LedgerSnapshot {
    pub cooling_harnesses: BTreeSet<String>,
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
    pub conflict_repair_attempts: BTreeMap<(RepoId, u64, String), u32>,
    /// Latest branch update of each open pull request whose agent has yet to hear of it.
    pub pending_branch_updates: BTreeMap<RepoId, Vec<BranchUpdate>>,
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
    pub cooling_harnesses: BTreeSet<String>,
    pub taken_terminal_names: BTreeSet<String>,
    pub handled_comments: BTreeSet<EffectKey>,
}

impl PassOverlay {
    /// Marks a worktree and its occupied terminals as removed in this pass.
    pub fn remove_worktree(&mut self, repo: &RepoId, path: &Path, killed: &[String]) {
        self.removed_worktrees.insert((repo.clone(), path.to_path_buf()));
        for address in killed {
            self.killed_terminals.insert(address.clone());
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
        labels.extend(spec.work.labels().map(|(key, value)| (key.to_owned(), value)));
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

    /// Records that this pass claimed `issue_id` on `repo`.
    pub fn claim_issue(&mut self, repo: &RepoId, issue_id: &IssueId) {
        self.claimed_issues.insert((repo.clone(), issue_id.clone()));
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

    /// Counts busy factory terminals per repository.
    #[must_use]
    pub fn active_runs_by_repo(&self) -> BTreeMap<RepoId, usize> {
        let mut counts = BTreeMap::new();
        for term in self.active_terminals() {
            if self.is_terminal_busy(term)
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

    /// Returns the active checkout of `branch` in `repo`, if any.
    #[must_use]
    pub fn checkout_for_branch(&self, repo: &RepoId, branch: &str) -> Option<&'a Checkout> {
        self.active_checkouts(repo)?.into_iter().find(|c| c.branch == branch)
    }

    /// Resolves the implementing agent for `branch` in `repo`, returning `None` when checkouts were not read.
    #[must_use]
    pub fn implementing_agent(&self, repo: &RepoId, branch: &str) -> Option<ImplementingAgent<'a>> {
        let checkouts = self.active_checkouts(repo)?;
        if self.overlay.launched_branches.contains(&(repo.clone(), branch.to_owned())) {
            return Some(ImplementingAgent::Busy);
        }
        Some(find_implementing_agent_in(branch, &checkouts, self.active_terminals(), |t| self.is_terminal_busy(t)))
    }

    /// Returns `(repo, branch)` pairs occupied by working agents or launched earlier in this pass.
    #[must_use]
    pub fn busy_branches(&self) -> BTreeSet<(RepoId, String)> {
        let mut busy = self.overlay.launched_branches.clone();
        for project in &self.snapshot.projects {
            let Some(checkouts) = self.active_checkouts(&project.repo) else {
                continue;
            };
            for checkout in &checkouts {
                let agent = find_implementing_agent_in(&checkout.branch, &checkouts, self.active_terminals(), |t| {
                    self.is_terminal_busy(t)
                });
                if matches!(agent, ImplementingAgent::Busy) {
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

    /// Returns prior CI repair attempts recorded for `(repo, pr_number, head_sha)`.
    #[must_use]
    pub fn ci_repair_attempts(&self, repo: &RepoId, pr_number: u64, head_sha: &str) -> u32 {
        self.ledger.ci_repair_attempts.get(&(repo.clone(), pr_number, head_sha.to_owned())).copied().unwrap_or(0)
    }

    /// Returns prior conflict hand-overs recorded for `(repo, pr_number, head_sha)`.
    #[must_use]
    pub fn conflict_repair_attempts(&self, repo: &RepoId, pr_number: u64, head_sha: &str) -> u32 {
        self.ledger.conflict_repair_attempts.get(&(repo.clone(), pr_number, head_sha.to_owned())).copied().unwrap_or(0)
    }

    /// Returns the branch updates in `repo` whose agent has yet to hear of them.
    #[must_use]
    pub fn pending_branch_updates(&self, repo: &RepoId) -> &'a [BranchUpdate] {
        self.ledger.pending_branch_updates.get(repo).map_or(&[], Vec::as_slice)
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
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::PathBuf;

    use crate::config::{AutoMergeMode, TrackerKind};
    use crate::daemon::DaemonConfig;
    use crate::daemon::implementing_agent::ImplementingAgent;
    use crate::ports::Mergeability;
    use crate::ports::{
        AgentLaunchSpec, AgentWork, Checkout, CiFailure, ClosedPullRequest, HeadCi, IssueId, ManagedWorktree,
        ObservedPr, OpenPullRequest, ProjectMirrorState, PullRequestBranchState, RepoId, StatusVerdict,
        TerminalActivity, TerminalInfo,
    };

    use super::{
        HARNESS_LABEL, ISSUE_LABEL, LedgerSnapshot, Observed, PULL_REQUEST_LABEL, PassOverlay, ProjectWorld,
        REPO_LABEL, STAGE_LABEL, SourceFailure, WorktreeState, WorldDiff, WorldSnapshot, WorldView,
    };

    fn repo(slug: &str) -> RepoId {
        RepoId::parse(slug).expect("repo")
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
                    review_triage: Some(StatusVerdict { state: "pending".to_owned(), description: "Wait".to_owned() }),
                }],
            },
        )]);

        let snapshot = WorldSnapshot {
            projects: vec![ProjectWorld {
                auto_merge: AutoMergeMode::Off,
                merge_state: Observed::Skipped,
                repo: green.clone(),
                spec_enabled: false,
                default_branch: "main".to_owned(),
                stacked_prs: Observed::Skipped,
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
                    review_triage: Some(StatusVerdict { state: "success".to_owned(), description: "Pass".to_owned() }),
                }]),
                closed_prs: Observed::Fresh(vec![ClosedPullRequest {
                    number: 5,
                    head_ref: "feat/old".to_owned(),
                    base_ref: "main".to_owned(),
                    labels: Vec::new(),
                    merged: true,
                    closed_at_epoch_secs: 180,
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
        assert_eq!(project.ci_changed[0].previous.as_deref(), Some("passed"));
        assert_eq!(project.triage_changed.len(), 1);
        assert_eq!(project.triage_changed[0].current.as_ref().map(|v| v.state.as_str()), Some("success"));
    }

    #[test]
    fn world_view_applies_overlay_deltas_without_mutating_snapshot() {
        let green = repo("acme/green");
        let wt_path = PathBuf::from("/work/wt-1");
        let snapshot = WorldSnapshot {
            projects: vec![ProjectWorld {
                auto_merge: AutoMergeMode::Off,
                merge_state: Observed::Skipped,
                repo: green.clone(),
                spec_enabled: false,
                default_branch: "main".to_owned(),
                stacked_prs: Observed::Skipped,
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
                    },
                    pull_request: PullRequestBranchState::Open,
                    dirty: false,
                }]),
                comments: Observed::Fresh(Vec::new()),
                checkouts: Observed::Fresh(vec![Checkout {
                    path: wt_path.clone(),
                    branch: "egregore/1".to_owned(),
                    head: "abc".to_owned(),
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
        overlay.remove_worktree(&green, &wt_path, &["t1".to_owned()]);
        overlay.cool_down("claude");
        overlay.claim_issue(&green, &IssueId::GitHub(9));
        overlay.add_agent(
            &AgentLaunchSpec {
                name: "sigil-2".to_owned(),
                title: "#9: Work".to_owned(),
                repo: green.clone(),
                harness: "antigravity".to_owned(),
                model: "gemini".to_owned(),
                effort: "high".to_owned(),
                work: AgentWork::Implement(IssueId::GitHub(9)),
                prompt: "go".to_owned(),
                worktree: PathBuf::from("/work/wt-9"),
                branch: "egregore/9".to_owned(),
                cargo_target_dir: None,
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
                repo: repo("acme/green"),
                harness: "claude".to_owned(),
                model: "opus".to_owned(),
                effort: "high".to_owned(),
                work: AgentWork::Repair { pr_number: 47 },
                prompt: "repair".to_owned(),
                worktree: PathBuf::from("/work/pr-47"),
                branch: "fix/ci".to_owned(),
                cargo_target_dir: None,
            },
            "t3".to_owned(),
        );

        let labels = &overlay.launched_agents[0].labels;

        assert_eq!(labels.get(STAGE_LABEL).map(String::as_str), Some("repair"));
        assert_eq!(labels.get(PULL_REQUEST_LABEL).map(String::as_str), Some("47"));
        assert_eq!(labels.get(ISSUE_LABEL), None);
    }

    #[test]
    fn world_view_resolves_checkouts_implementing_agents_and_messaged_terminals() {
        let green = repo("acme/green");
        let main_path = PathBuf::from("/repo");
        let wt_path = PathBuf::from("/repo/.agents/worktrees/issue-7");
        let snapshot = WorldSnapshot {
            projects: vec![ProjectWorld {
                auto_merge: AutoMergeMode::Off,
                merge_state: Observed::Skipped,
                repo: green.clone(),
                spec_enabled: false,
                default_branch: "main".to_owned(),
                stacked_prs: Observed::Skipped,
                tracker: TrackerKind::GitHub,
                default_branch_failure: Observed::Fresh(None),
                issues: Observed::Fresh(Vec::new()),
                closed_issues: Observed::Fresh(Vec::new()),
                open_prs: Observed::Fresh(Vec::new()),
                closed_prs: Observed::Fresh(Vec::new()),
                worktrees: Observed::Fresh(Vec::new()),
                comments: Observed::Fresh(Vec::new()),
                checkouts: Observed::Fresh(vec![
                    Checkout { path: main_path.clone(), branch: "hand-branch".to_owned(), head: "aaa".to_owned() },
                    Checkout { path: wt_path.clone(), branch: "egregore/7".to_owned(), head: "bbb".to_owned() },
                ]),
            }],
            terminals: vec![
                TerminalInfo {
                    address: "t-shell".to_owned(),
                    name: None,
                    cwd: main_path.clone(),
                    status_state: String::new(),
                    labels: BTreeMap::new(),
                    activity: TerminalActivity::default(),
                },
                TerminalInfo {
                    address: "t-hand".to_owned(),
                    name: Some("hand".to_owned()),
                    cwd: main_path.join("crates"),
                    status_state: "idle".to_owned(),
                    labels: BTreeMap::from([
                        (HARNESS_LABEL.to_owned(), "claude".to_owned()),
                        (REPO_LABEL.to_owned(), green.to_string()),
                    ]),
                    activity: TerminalActivity::default(),
                },
                TerminalInfo {
                    address: "t-wt".to_owned(),
                    name: Some("wt".to_owned()),
                    cwd: wt_path,
                    status_state: "working".to_owned(),
                    labels: BTreeMap::from([
                        (HARNESS_LABEL.to_owned(), "claude".to_owned()),
                        (REPO_LABEL.to_owned(), green.to_string()),
                    ]),
                    activity: TerminalActivity::default(),
                },
            ],
            current_hour: 14,
            now_epoch_secs: 200,
        };

        let cfg = DaemonConfig::parse("").expect("default");
        let diff = WorldDiff::default();
        let ledger = LedgerSnapshot::default();
        let mut overlay = PassOverlay::default();
        let view = WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };

        assert_eq!(
            view.checkout_for_branch(&green, "hand-branch").map(|c| c.path.as_path()),
            Some(main_path.as_path())
        );
        assert_eq!(view.checkout_for_branch(&green, "missing"), None);
        assert!(
            matches!(view.implementing_agent(&green, "hand-branch"), Some(ImplementingAgent::Ready(t)) if t.address == "t-hand")
        );
        assert_eq!(view.implementing_agent(&green, "egregore/7"), Some(ImplementingAgent::Busy));
        assert_eq!(view.busy_branches(), BTreeSet::from([(green.clone(), "egregore/7".to_owned())]));
        assert_eq!(view.active_runs_by_repo().get(&green).copied(), Some(1));

        // Messaging t-hand marks it busy in the pass overlay without mutating snapshot.
        overlay.message_terminal("t-hand");
        let view_after =
            WorldView { config: &cfg, snapshot: &snapshot, diff: &diff, ledger: &ledger, overlay: &overlay };
        assert!(view_after.is_terminal_busy(&snapshot.terminals[1]));
        assert_eq!(view_after.implementing_agent(&green, "hand-branch"), Some(ImplementingAgent::Busy));
        assert_eq!(
            view_after.busy_branches(),
            BTreeSet::from([(green.clone(), "hand-branch".to_owned()), (green.clone(), "egregore/7".to_owned())])
        );
        assert_eq!(view_after.active_runs_by_repo().get(&green).copied(), Some(2));
    }

    #[test]
    fn world_view_returns_none_checkouts_when_checkouts_not_fresh() {
        let green = repo("acme/green");
        let snapshot = WorldSnapshot {
            projects: vec![ProjectWorld {
                auto_merge: AutoMergeMode::Off,
                merge_state: Observed::Skipped,
                repo: green.clone(),
                spec_enabled: false,
                default_branch: "main".to_owned(),
                stacked_prs: Observed::Skipped,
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
        assert_eq!(view.checkout_for_branch(&green, "main"), None);
        assert_eq!(view.implementing_agent(&green, "main"), None);
        assert!(view.busy_branches().is_empty());
    }
}
