//! What one daemon pass knows of the world, read once before any watcher decides: each project's issues, pull
//! requests and worktrees, the live agent terminals, and the harnesses in cooldown.
//!
//! The executor folds each change it makes back into the snapshot, so watchers deciding later in the pass see it
//! without reading the forge again.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::daemon::{IssueStage, QueuedIssue};
use crate::ports::{
    AgentLaunchSpec, ClosedIssue, ClosedPullRequest, IssueId, ManagedWorktree, OpenPullRequest, PullRequestBranchState,
    RepoId, TerminalActivity, TerminalInfo,
};

/// Terminal label naming the harness of an agent the daemon launched.
pub const HARNESS_LABEL: &str = "egregore.harness";
/// Terminal label naming the repository of an agent the daemon launched.
pub const REPO_LABEL: &str = "egregore.repo";
/// Terminal label naming the issue an agent the daemon launched works on.
pub const ISSUE_LABEL: &str = "egregore.issue";
/// Terminal label naming the model of an agent the daemon launched.
pub const MODEL_LABEL: &str = "egregore.model";

/// Everything one pass knows, as of the moment it read the world.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub projects: Vec<ProjectSnapshot>,
    pub terminals: Vec<TerminalInfo>,
    pub cooling_harnesses: BTreeSet<String>,
    pub current_hour: u8,
    pub now_epoch_secs: u64,
    /// Branches this pass launched agents on, which count as busy before any worktree listing shows them.
    pub launched_branches: BTreeSet<(RepoId, String)>,
}

/// One project as the pass read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectSnapshot {
    pub repo: RepoId,
    /// The failed run that turned the default branch red, or `None` while it is green.
    pub default_branch_failure: Option<String>,
    pub issues: Vec<QueuedIssue>,
    pub closed_issues: Vec<ClosedIssue>,
    pub open_prs: Vec<OpenPullRequest>,
    /// Pull requests closed or merged since the previous pass; empty on the first pass.
    pub closed_prs: Vec<ClosedPullRequest>,
    pub worktrees: Vec<WorktreeState>,
}

/// A managed worktree with the state of its branch's pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeState {
    pub worktree: ManagedWorktree,
    pub pull_request: PullRequestBranchState,
    pub dirty: bool,
}

impl Snapshot {
    /// Returns the branches of each project that a working agent occupies.
    #[must_use]
    pub fn busy_branches(&self) -> BTreeSet<(RepoId, String)> {
        let mut busy = self.launched_branches.clone();
        for project in &self.projects {
            for state in &project.worktrees {
                if self.terminals_in(&state.worktree.path).any(|t| is_busy_status(&t.status_state)) {
                    busy.insert((project.repo.clone(), state.worktree.branch.clone()));
                }
            }
        }
        busy
    }

    /// Returns the terminals whose working directory lies inside `root`.
    pub fn terminals_in<'a>(&'a self, root: &'a Path) -> impl Iterator<Item = &'a TerminalInfo> {
        self.terminals.iter().filter(move |t| t.cwd.starts_with(root))
    }

    /// Counts working factory agents per repository.
    #[must_use]
    pub fn active_runs_by_repo(&self) -> BTreeMap<RepoId, usize> {
        let mut counts = BTreeMap::new();
        for term in &self.terminals {
            if is_busy_status(&term.status_state)
                && let Some(repo_str) = term.labels.get(REPO_LABEL)
                && let Ok(repo) = RepoId::parse(repo_str)
            {
                *counts.entry(repo).or_insert(0) += 1;
            }
        }
        counts
    }

    /// Records a worktree the pass removed, with the terminals it killed there.
    pub fn remove_worktree(&mut self, repo: &RepoId, path: &Path, killed: &[String]) {
        if let Some(project) = self.project_mut(repo) {
            project.worktrees.retain(|state| state.worktree.path != path);
        }
        self.terminals.retain(|t| !killed.contains(&t.address));
    }

    /// Records an agent the pass launched in terminal `address`, so later decisions count its harness slot and its
    /// busy branch.
    pub fn add_agent(&mut self, spec: &AgentLaunchSpec, address: String) {
        let labels = BTreeMap::from([
            (HARNESS_LABEL.to_owned(), spec.harness.clone()),
            (REPO_LABEL.to_owned(), spec.repo.to_string()),
        ]);
        let cwd = spec.worktree.clone();
        let status_state = "working".to_owned();
        self.terminals.push(TerminalInfo { address, cwd, status_state, labels, activity: TerminalActivity::default() });
        self.launched_branches.insert((spec.repo.clone(), spec.branch.clone()));
    }

    /// Records that the pass claimed `issue_id`, moving it out of the ready queue.
    pub fn claim_issue(&mut self, repo: &RepoId, issue_id: &IssueId) {
        if let Some(project) = self.project_mut(repo) {
            for issue in project.issues.iter_mut().filter(|issue| &issue.issue_id == issue_id) {
                issue.stage = IssueStage::InProgress;
            }
        }
    }

    /// Records that `harness` hit a rate limit and cools down for the rest of the pass.
    pub fn cool_down(&mut self, harness: &str) {
        self.cooling_harnesses.insert(harness.to_owned());
    }

    fn project_mut(&mut self, repo: &RepoId) -> Option<&mut ProjectSnapshot> {
        self.projects.iter_mut().find(|project| &project.repo == repo)
    }
}

/// Returns whether a terminal in `status_state` is still working, as opposed to `idle`, `done`, or `error`.
#[must_use]
pub fn is_busy_status(status_state: &str) -> bool {
    !matches!(status_state, "idle" | "done" | "error")
}
