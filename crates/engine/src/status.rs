//! Read-only factory status derived from the central resource mirrors without recording a pass.

use egregore_domain::daemon::reconciler::forecast_dispatch;
use egregore_domain::daemon::world::{
    HARNESS_LABEL, ISSUE_LABEL, MODEL_LABEL, Observed, PULL_REQUEST_LABEL, PassOverlay, ProjectWorld, REPO_LABEL,
    ResourceSet, STAGE_LABEL, WorldSnapshot, WorldView,
};
use egregore_domain::daemon::{DaemonConfig, DispatchForecast, IssueStage, QueuedIssue};
use egregore_domain::error::Result;
use egregore_domain::ports::{CommitMessage, HeadCi, OpenPullRequest, RepoId, StatusVerdict, TerminalInfo};

use crate::daemon::{DaemonDeps, ProjectHandle, ReadPolicy, observe_world};

/// Current state across every configured repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactoryStatus {
    pub projects: Vec<ProjectStatus>,
}

/// One repository's running agents, stalled claims, ready queue, and factory pull requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectStatus {
    pub repo: RepoId,
    pub default_branch_green: bool,
    pub agents: Vec<RunningAgent>,
    pub stalled: Vec<StalledIssue>,
    pub queue: DispatchForecast,
    pub pull_requests: Vec<OpenPullRequest>,
}

/// Live agent terminal started by the daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningAgent {
    pub issue: Option<String>,
    /// Pull request number a CI repair agent works on.
    pub pull_request: Option<String>,
    /// `spec`, `implement` or `repair`; `None` for agents launched before the daemon labelled stages.
    pub stage: Option<String>,
    pub terminal: String,
    pub harness: String,
    pub model: Option<String>,
    pub state: String,
    pub running_secs: Option<u64>,
    pub state_secs: Option<u64>,
    pub message: Option<String>,
}

/// Claimed issue with no live agent terminal running it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StalledIssue {
    pub issue: QueuedIssue,
    /// `None` when the claimed issue has no matching managed worktree.
    pub unpushed: Option<UnpushedWork>,
}

/// Local commits on a worktree branch that no remote holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnpushedWork {
    pub branch: String,
    pub commits: Vec<CommitMessage>,
}

/// Reads factory status across `projects` via [`ResourceSet::STATUS`] without mutating ledger cursors.
///
/// # Errors
///
/// Returns an error when any terminal, forge, tracker, git, or ledger query fails.
pub fn collect_status(
    config: &DaemonConfig,
    projects: &[ProjectHandle<'_>],
    deps: &DaemonDeps<'_>,
    current_hour: u8,
    now_epoch_secs: u64,
) -> Result<FactoryStatus> {
    let observed =
        observe_world(config, projects, deps, ResourceSet::STATUS, ReadPolicy::Strict, current_hour, now_epoch_secs)?;
    let overlay = PassOverlay::default();
    let view = WorldView {
        config,
        snapshot: &observed.snapshot,
        diff: &observed.diff,
        ledger: &observed.ledger,
        overlay: &overlay,
    };
    let forecast = forecast_dispatch(&view);
    let projects = observed
        .snapshot
        .projects
        .iter()
        .map(|project| project_status(project, &observed.snapshot, &forecast, deps))
        .collect::<Result<_>>()?;
    Ok(FactoryStatus { projects })
}

fn project_status(
    project: &ProjectWorld,
    snapshot: &WorldSnapshot,
    forecast: &DispatchForecast,
    deps: &DaemonDeps<'_>,
) -> Result<ProjectStatus> {
    let agents: Vec<&TerminalInfo> = snapshot.terminals.iter().filter(|t| is_agent_for(t, &project.repo)).collect();
    let in_repo = |issue: &QueuedIssue| issue.repo == project.repo;
    Ok(ProjectStatus {
        repo: project.repo.clone(),
        default_branch_green: matches!(project.default_branch_failure, Observed::Fresh(None)),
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
        pull_request: label(PULL_REQUEST_LABEL),
        stage: label(STAGE_LABEL),
        terminal: terminal.address.clone(),
        harness: label(HARNESS_LABEL).unwrap_or_else(|| "?".to_owned()),
        model: label(MODEL_LABEL),
        state: terminal.status_state.clone(),
        running_secs: since(terminal.activity.started_at_epoch_secs),
        state_secs: since(terminal.activity.status_since_epoch_secs),
        message: terminal.activity.status_message.clone(),
    }
}

fn stalled_issues(
    project: &ProjectWorld,
    agents: &[&TerminalInfo],
    deps: &DaemonDeps<'_>,
) -> Result<Vec<StalledIssue>> {
    let mut stalled = Vec::new();
    let Some(issues) = project.issues.as_ref() else {
        return Ok(stalled);
    };
    let worktrees = project.worktrees.as_ref().map_or(&[][..], Vec::as_slice);
    for issue in issues.iter().filter(|issue| issue.stage == IssueStage::InProgress) {
        let issue_key = issue.issue_id.to_string();
        if agents.iter().any(|t| t.labels.get(ISSUE_LABEL).is_some_and(|id| *id == issue_key)) {
            continue;
        }
        let default_branch = format!("egregore/{}", issue.issue_id.worktree_slug());
        let expected_branch = issue.branch_hint.as_deref().unwrap_or(&default_branch);
        let unpushed = match worktrees.iter().find(|state| state.worktree.branch == expected_branch) {
            Some(state) => {
                let commits = deps.check(
                    Some(&project.repo),
                    "list unpushed commits",
                    deps.worktrees.unpushed_commits(&state.worktree.path),
                )?;
                Some(UnpushedWork { branch: state.worktree.branch.clone(), commits })
            }
            None => None,
        };
        stalled.push(StalledIssue { issue: issue.clone(), unpushed });
    }
    Ok(stalled)
}

fn factory_pull_requests(project: &ProjectWorld) -> Vec<OpenPullRequest> {
    let Some(open_prs) = project.open_prs.as_ref() else {
        return Vec::new();
    };
    let worktrees = project.worktrees.as_ref().map_or(&[][..], Vec::as_slice);
    open_prs.iter().filter(|pr| worktrees.iter().any(|state| state.worktree.branch == pr.head_ref)).cloned().collect()
}

impl FactoryStatus {
    /// Renders all project statuses as indented human-readable lines.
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
        let work = match (&self.pull_request, &self.issue, self.stage.as_deref()) {
            (Some(pr), _, _) => format!("pull request #{pr}"),
            (None, Some(issue), Some("spec")) => format!("{issue} being specced"),
            (None, Some(issue), _) => issue.clone(),
            (None, None, _) => "unlabelled issue".to_owned(),
        };
        let model = self.model.as_deref().unwrap_or("default model");
        let running = self.running_secs.map(|secs| format!(", running {}", duration(secs))).unwrap_or_default();
        let state = match self.state_secs {
            Some(secs) => format!("{} for {}", self.state, duration(secs)),
            None => self.state.clone(),
        };
        let message = self.message.as_deref().map(|msg| format!(": {msg}")).unwrap_or_default();
        format!("{work} in {}: {}, {model}{running}, {state}{message}", self.terminal, self.harness)
    }
}

impl StalledIssue {
    fn lines(&self) -> Vec<String> {
        let head = format!("{} {}: claimed, but no agent runs it", self.issue.issue_id, self.issue.title);
        match &self.unpushed {
            None => vec![format!("{head}, no worktree")],
            Some(UnpushedWork { branch, commits }) if commits.is_empty() => {
                vec![format!("{head}, nothing unpushed on {branch}")]
            }
            Some(UnpushedWork { branch, commits }) => {
                std::iter::once(format!("{head}, {} unpushed on {branch}:", commits.len()))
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

fn duration(secs: u64) -> String {
    let (days, hours, minutes) = (secs / 86_400, secs % 86_400 / 3600, secs % 3600 / 60);
    match (days, hours, minutes) {
        (0, 0, 0) => format!("{secs}s"),
        (0, 0, m) => format!("{m}m"),
        (0, h, m) => format!("{h}h{m}m"),
        (d, h, _) => format!("{d}d{h}h"),
    }
}
