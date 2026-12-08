//! What `egregore status` reports: each project's running agents, claimed issues no agent runs, ready issues and why
//! each waits, and open factory pull requests with their CI and review triage results.

use egregore_domain::daemon::snapshot::{
    HARNESS_LABEL, ISSUE_LABEL, MODEL_LABEL, ProjectSnapshot, REPO_LABEL, Snapshot,
};
use egregore_domain::daemon::watchers::forecast_dispatch;
use egregore_domain::daemon::{DaemonConfig, DispatchForecast, IssueStage, QueuedIssue};
use egregore_domain::error::Result;
use egregore_domain::ports::{CommitMessage, HeadCi, OpenPullRequest, RepoId, StatusVerdict, TerminalInfo};

use crate::daemon::{DaemonDeps, ProjectHandle, snapshot};

/// The state of every configured project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactoryStatus {
    pub projects: Vec<ProjectStatus>,
}

/// One project's agents, stalled claims, dispatch queue, and factory pull requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectStatus {
    pub repo: RepoId,
    pub default_branch_green: bool,
    pub agents: Vec<RunningAgent>,
    pub stalled: Vec<StalledIssue>,
    pub queue: DispatchForecast,
    pub pull_requests: Vec<OpenPullRequest>,
}

/// Live agent terminal the factory launched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningAgent {
    pub issue: Option<String>,
    pub terminal: String,
    pub harness: String,
    pub model: Option<String>,
    pub state: String,
    pub running_secs: Option<u64>,
    pub state_secs: Option<u64>,
    pub message: Option<String>,
}

/// Claimed issue that no agent runs, and the commits its worktree has not pushed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StalledIssue {
    pub issue: QueuedIssue,
    /// `None` when the issue has no worktree.
    pub unpushed: Option<UnpushedWork>,
}

/// Commits on a worktree's branch that no remote holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnpushedWork {
    pub branch: String,
    pub commits: Vec<CommitMessage>,
}

/// Reads the state of every project the way a daemon pass would, without recording a pass or changing anything.
///
/// # Errors
///
/// Returns an error when a forge, tracker, git, launcher, or ledger query fails.
pub fn collect_status(
    config: &DaemonConfig,
    projects: &[ProjectHandle<'_>],
    deps: &DaemonDeps<'_>,
    current_hour: u8,
    now_epoch_secs: u64,
) -> Result<FactoryStatus> {
    let snapshot = snapshot::read(config, projects, deps, None, current_hour, now_epoch_secs)?;
    let forecast = forecast_dispatch(config, &snapshot);
    let projects = snapshot
        .projects
        .iter()
        .map(|project| project_status(project, &snapshot, &forecast, deps))
        .collect::<Result<_>>()?;
    Ok(FactoryStatus { projects })
}

fn project_status(
    project: &ProjectSnapshot,
    snapshot: &Snapshot,
    forecast: &DispatchForecast,
    deps: &DaemonDeps<'_>,
) -> Result<ProjectStatus> {
    let agents: Vec<&TerminalInfo> = snapshot.terminals.iter().filter(|t| is_agent_for(t, &project.repo)).collect();
    let in_repo = |issue: &QueuedIssue| issue.repo == project.repo;
    Ok(ProjectStatus {
        repo: project.repo.clone(),
        default_branch_green: project.default_branch_failure.is_none(),
        agents: agents.iter().map(|t| running_agent(t, snapshot.now_epoch_secs)).collect(),
        stalled: stalled_issues(project, &agents, deps)?,
        queue: DispatchForecast {
            dispatched: forecast.dispatched.iter().filter(|plan| in_repo(&plan.issue)).cloned().collect(),
            waiting: forecast.waiting.iter().filter(|waiting| in_repo(&waiting.issue)).cloned().collect(),
        },
        pull_requests: factory_pull_requests(project),
    })
}

fn is_agent_for(terminal: &TerminalInfo, repo: &RepoId) -> bool {
    terminal.labels.contains_key(HARNESS_LABEL)
        && terminal.labels.get(REPO_LABEL).is_some_and(|r| *r == repo.to_string())
}

fn running_agent(terminal: &TerminalInfo, now_epoch_secs: u64) -> RunningAgent {
    let label = |key: &str| terminal.labels.get(key).cloned();
    let since = |at: Option<u64>| at.map(|at| now_epoch_secs.saturating_sub(at));
    RunningAgent {
        issue: label(ISSUE_LABEL),
        terminal: terminal.address.clone(),
        harness: label(HARNESS_LABEL).unwrap_or_else(|| "?".to_owned()),
        model: label(MODEL_LABEL),
        state: terminal.status_state.clone(),
        running_secs: since(terminal.activity.started_at_epoch_secs),
        state_secs: since(terminal.activity.status_since_epoch_secs),
        message: terminal.activity.status_message.clone(),
    }
}

/// Lists the issues claimed for this project that no agent terminal works on, with what their worktrees hold unpushed.
fn stalled_issues(
    project: &ProjectSnapshot,
    agents: &[&TerminalInfo],
    deps: &DaemonDeps<'_>,
) -> Result<Vec<StalledIssue>> {
    let mut stalled = Vec::new();
    for issue in project.issues.iter().filter(|issue| issue.stage == IssueStage::InProgress) {
        let id = issue.issue_id.to_string();
        if agents.iter().any(|t| t.labels.get(ISSUE_LABEL) == Some(&id)) {
            continue;
        }
        let slug = issue.issue_id.worktree_slug();
        let worktree = project.worktrees.iter().map(|state| &state.worktree).find(|wt| wt.path.ends_with(&slug));
        let unpushed = match worktree {
            Some(wt) => {
                let commits = deps.worktrees.unpushed_commits(&wt.path);
                let commits = deps.check(Some(&project.repo), "list unpushed commits", commits)?;
                Some(UnpushedWork { branch: wt.branch.clone(), commits })
            }
            None => None,
        };
        stalled.push(StalledIssue { issue: issue.clone(), unpushed });
    }
    Ok(stalled)
}

/// Keeps the open pull requests whose branch a factory worktree checks out.
fn factory_pull_requests(project: &ProjectSnapshot) -> Vec<OpenPullRequest> {
    let from_worktree =
        |pr: &&OpenPullRequest| project.worktrees.iter().any(|state| state.worktree.branch == pr.head_ref);
    project.open_prs.iter().filter(from_worktree).cloned().collect()
}

impl FactoryStatus {
    /// Renders the status as indented lines, one section per project.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        self.projects.iter().flat_map(ProjectStatus::lines).collect()
    }
}

impl ProjectStatus {
    fn lines(&self) -> Vec<String> {
        let branch = if self.default_branch_green { "green" } else { "red" };
        let mut lines = vec![format!("{} (default branch {branch})", self.repo)];
        section(&mut lines, "Agents", self.agents.iter().map(|agent| vec![agent.line()]));
        section(&mut lines, "Stalled", self.stalled.iter().map(StalledIssue::lines));
        let dispatched = self
            .queue
            .dispatched
            .iter()
            .map(|plan| vec![queue_line(&plan.issue, &format!("dispatches next pass on {}", plan.harness))]);
        let waiting = self.queue.waiting.iter().map(|w| vec![queue_line(&w.issue, &w.reason.to_string())]);
        section(&mut lines, "Queue", dispatched.chain(waiting));
        section(&mut lines, "Pull requests", self.pull_requests.iter().map(|pr| vec![pull_request_line(pr)]));
        lines
    }
}

/// Appends a heading and each entry's lines, or the heading and `none` when there are no entries.
fn section(lines: &mut Vec<String>, heading: &str, entries: impl Iterator<Item = Vec<String>>) {
    let start = lines.len();
    lines.push(format!("  {heading}"));
    lines.extend(entries.flatten().map(|line| format!("    {line}")));
    if lines.len() == start + 1 {
        lines[start] = format!("  {heading}: none");
    }
}

fn queue_line(issue: &QueuedIssue, outlook: &str) -> String {
    format!("{} {}: {outlook}", issue.issue_id, issue.title)
}

impl RunningAgent {
    fn line(&self) -> String {
        let issue = self.issue.as_deref().unwrap_or("unlabelled issue");
        let model = self.model.as_deref().unwrap_or("default model");
        let running = self.running_secs.map(|secs| format!(", running {}", duration(secs))).unwrap_or_default();
        let state = match self.state_secs {
            Some(secs) => format!("{} for {}", self.state, duration(secs)),
            None => self.state.clone(),
        };
        let message = self.message.as_deref().map(|msg| format!(": {msg}")).unwrap_or_default();
        format!("{issue} in {}: {}, {model}{running}, {state}{message}", self.terminal, self.harness)
    }
}

impl StalledIssue {
    fn lines(&self) -> Vec<String> {
        let head = format!("{} {}: claimed, but no agent runs it", self.issue.issue_id, self.issue.title);
        match &self.unpushed {
            None => vec![format!("{head}; no worktree")],
            Some(UnpushedWork { branch, commits }) if commits.is_empty() => {
                vec![format!("{head}; nothing unpushed on {branch}")]
            }
            Some(UnpushedWork { branch, commits }) => {
                std::iter::once(format!("{head}; {} unpushed on {branch}:", commits.len()))
                    .chain(commits.iter().map(|c| format!("  {} {}", c.sha, c.message.lines().next().unwrap_or(""))))
                    .collect()
            }
        }
    }
}

fn pull_request_line(pr: &OpenPullRequest) -> String {
    let ci = match &pr.ci {
        HeadCi::Unfinished => "CI unfinished".to_owned(),
        HeadCi::Passed => "CI passed".to_owned(),
        HeadCi::Failed(failure) => format!("CI failed in {}", failure.run_url),
        HeadCi::Other(conclusion) => format!("CI {conclusion}"),
    };
    let triage = match &pr.review_triage {
        None => "review triage not posted".to_owned(),
        Some(StatusVerdict { state, description }) if description.is_empty() => format!("review triage {state}"),
        Some(StatusVerdict { state, description }) => format!("review triage {state}: {description}"),
    };
    format!("#{} ({}): {ci}, {triage}", pr.number, pr.head_ref)
}

/// Formats seconds as the two largest units, such as `1h12m` or `45s`.
fn duration(secs: u64) -> String {
    let (days, hours, minutes) = (secs / 86_400, secs % 86_400 / 3600, secs % 3600 / 60);
    match (days, hours, minutes) {
        (0, 0, 0) => format!("{secs}s"),
        (0, 0, m) => format!("{m}m"),
        (0, h, m) => format!("{h}h{m}m"),
        (d, h, _) => format!("{d}d{h}h"),
    }
}
