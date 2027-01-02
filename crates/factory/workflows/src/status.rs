//! Read-only factory status derived from the central resource mirrors without recording a pass.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::reconciler::{failed_judgements, forecast_dispatch};
use egregore_factory_rules::daemon::slots::{HarnessSlots, RoleSlots, harness_slots, role_slots};
use egregore_factory_rules::daemon::stall::{assess, format_duration, pull_request_state};
use egregore_factory_rules::daemon::triage_runs::failed_review_runs;
use egregore_factory_rules::daemon::work_state::{Condition, Step, WaitsOn, WorkState, issue_of_agent, work_states};
use egregore_factory_rules::daemon::world::{
    HARNESS_LABEL, ISSUE_LABEL, MODEL_LABEL, Observed, PULL_REQUEST_LABEL, PassOverlay, ProjectWorld, ResourceSet,
    STAGE_LABEL, WorldView, fingerprint_of, is_agent_of, work_label,
};
use egregore_factory_rules::daemon::{DaemonConfig, DispatchForecast, QueuedIssue};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{
    AgentStage, ChosenIssue, CommitMessage, DaemonPollingState, FailedTriageRun, HeldMessage, IssueId, OpenPullRequest,
    RepoId, Stage, StopProgress, StopRequest, TerminalInfo,
};
use egregore_factory_rules::text::one_line;

/// Order of agents in the pass summary; agents without a stage come after these.
const STAGE_ORDER: [AgentStage; 4] = [AgentStage::Spec, AgentStage::Implement, AgentStage::Review, AgentStage::Repair];

use crate::daemon::{DaemonDeps, ProjectHandle, ReadPolicy, observe_world};

/// Current state across every configured repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactoryStatus {
    pub daemon_polling: DaemonPollingState,
    /// The executable the running daemon is older than, when it runs an older build than the one on disk.
    pub newer_daemon_binary: Option<PathBuf>,
    /// How long agents have been at their shared memory limit, or `None` while they are below it.
    pub memory_limit_secs: Option<u64>,
    pub harness_slots: Vec<HarnessSlots>,
    pub role_slots: Vec<RoleSlots>,
    pub projects: Vec<ProjectStatus>,
}

/// One repository's default branch state, issues past the queue, claimed issues without an agent, and messages held for a
/// slot, beside its outlook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectStatus {
    pub default_branch_green: bool,
    pub in_progress: Vec<IssueProgress>,
    pub stalled: Vec<StalledIssue>,
    /// The claimed issues that egregore did not dispatch, that pass `[queue]`, and that have no work state.
    pub not_in_progress: Vec<QueuedIssue>,
    pub held: Vec<WaitingMessage>,
    /// The repository's failed Egregore workflow runs, newest first.
    pub failed_runs: Vec<FailedTriageRun>,
    pub unjudged: Vec<UnjudgedPullRequest>,
    /// `None` when the issues could not be read, so nothing can be counted.
    pub queue: Option<QueueLine>,
    pub outlook: ProjectOutlook,
}

/// An issue past the queue, its step, and what it waits for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueProgress {
    pub issue: IssueId,
    /// `None` for an issue the tracker no longer lists.
    pub title: Option<String>,
    pub step: Step,
    pub waits: Vec<IssueWait>,
}

/// One thing an issue waits for, read as `the delay before a CI repair, in 12m`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueWait {
    pub condition: Condition,
    /// How long until the wait ends, where that is known.
    pub ends_in_secs: Option<u64>,
}

/// How many open issues pass a project's `[queue]` filter, or that the project has no such section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueLine {
    Passing(usize),
    Missing,
}

/// Pull request whose head the daemon failed to judge, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnjudgedPullRequest {
    pub number: u64,
    pub reason: String,
}

/// Message the daemon holds for an idle agent until its harness has a slot, and how long it has waited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingMessage {
    pub message: HeldMessage,
    pub held_secs: u64,
}

/// One repository's running agents, ready queue, and factory pull requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectOutlook {
    pub repo: RepoId,
    pub agents: Vec<RunningAgent>,
    pub queue: DispatchForecast,
    pub pull_requests: Vec<OpenPullRequest>,
    /// When the outlook was read (Unix epoch seconds), from which the queue's waits count down.
    pub now_epoch_secs: u64,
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
    /// What the stall watch saw of a stalled or nudged agent.
    pub stall: Option<String>,
    pub slot: AgentSlot,
    /// `None` for agents launched before the daemon fingerprinted its work.
    pub fingerprint: Option<String>,
}

/// Whether an agent holds a slot on its harness, and what its issue waits for when it holds none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentSlot {
    Holds,
    /// Never empty, and none of the waits is on an agent.
    Waiting(Vec<IssueWait>),
    Free,
}

/// Claimed issue that egregore dispatched and that no live agent terminal runs.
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
    let daemon_polling = deps.check(None, "read daemon polling state", deps.ledger.daemon_polling_state())?;
    let states = work_states(&view, &forecast);
    let projects = observed
        .snapshot
        .projects
        .iter()
        .map(|project| {
            let handle = projects.iter().find(|handle| handle.repo == project.repo);
            project_status(project, handle, &view, (&forecast, &states, daemon_polling), deps)
        })
        .collect::<Result<_>>()?;
    Ok(FactoryStatus {
        daemon_polling,
        newer_daemon_binary: None,
        memory_limit_secs: view.ledger.memory_limit_since.map(|since| now_epoch_secs.saturating_sub(since)),
        harness_slots: harness_slots(&view),
        role_slots: role_slots(&view),
        projects,
    })
}

fn project_status(
    project: &ProjectWorld,
    handle: Option<&ProjectHandle<'_>>,
    view: &WorldView<'_>,
    (forecast, states, polling): (&DispatchForecast, &BTreeMap<(RepoId, IssueId), WorkState>, DaemonPollingState),
    deps: &DaemonDeps<'_>,
) -> Result<ProjectStatus> {
    let agents: Vec<&TerminalInfo> = view.snapshot.terminals.iter().filter(|t| is_agent_of(t, &project.repo)).collect();
    let undispatched = undispatched_issues(project, handle, view, deps)?;
    let mut in_progress = in_progress(project, states, polling, view.snapshot.now_epoch_secs);
    in_progress.retain(|progress| !undispatched.outside_filter.contains(&progress.issue));
    let has_state = |issue: &QueuedIssue| in_progress.iter().any(|progress| progress.issue == issue.issue_id);
    let not_in_progress = undispatched.passing.into_iter().filter(|issue| !has_state(issue)).collect();
    Ok(ProjectStatus {
        default_branch_green: matches!(project.default_branch_failure, Observed::Fresh(None)),
        in_progress,
        stalled: stalled_issues(project, &agents, states, view, deps)?,
        not_in_progress,
        held: held_messages(project, view.snapshot.now_epoch_secs, deps)?,
        failed_runs: project.failed_runs.as_ref().map_or_else(Vec::new, Vec::clone),
        unjudged: unjudged(project, view),
        queue: handle.and_then(|handle| queue_line(project, &handle.config)),
        outlook: ProjectOutlook::new(project, agents.into_iter(), view, (forecast, states, polling)),
    })
}

fn in_progress(
    project: &ProjectWorld,
    states: &BTreeMap<(RepoId, IssueId), WorkState>,
    polling: DaemonPollingState,
    now_epoch_secs: u64,
) -> Vec<IssueProgress> {
    let title = |issue: &IssueId| {
        let listed = project.issues.as_ref()?.iter().find(|listed| &listed.issue_id == issue)?;
        Some(listed.title.clone())
    };
    let past_queue = states.iter().filter(|((repo, _), state)| *repo == project.repo && state.step != Step::Queued);
    past_queue
        .map(|((_, issue), state)| IssueProgress {
            issue: issue.clone(),
            title: title(issue),
            step: state.step,
            waits: state.conditions_while(polling).iter().map(|c| IssueWait::new(c, now_epoch_secs)).collect(),
        })
        .collect()
}

fn unjudged(project: &ProjectWorld, view: &WorldView<'_>) -> Vec<UnjudgedPullRequest> {
    failed_judgements(view, project)
        .into_iter()
        .map(|(pr, reason)| UnjudgedPullRequest { number: pr.number, reason: one_line(reason) })
        .collect()
}

/// Counts the listed issues that are not claimed: the tracker lists those only because they passed the filter, while it
/// lists claimed issues whatever the filter says.
fn queue_line(project: &ProjectWorld, config: &ProjectConfig) -> Option<QueueLine> {
    if config.queue.is_none() {
        return Some(QueueLine::Missing);
    }
    let issues = project.issues.as_ref()?;
    let filtered = |stage: Stage| Stage::OPEN.contains(&stage) && !stage.is_claimed();
    Some(QueueLine::Passing(issues.iter().filter(|issue| filtered(issue.stage)).count()))
}

fn held_messages(project: &ProjectWorld, now_epoch_secs: u64, deps: &DaemonDeps<'_>) -> Result<Vec<WaitingMessage>> {
    let held =
        deps.check(Some(&project.repo), "read held messages", deps.runtime_state.held_messages(&project.repo))?;
    Ok(held
        .into_iter()
        .map(|(message, held_at)| WaitingMessage { message, held_secs: now_epoch_secs.saturating_sub(held_at) })
        .collect())
}

impl ProjectOutlook {
    /// Builds `project`'s outlook from the live `terminals`, the dispatch `forecast` across all projects, and the
    /// `states` of their issues, judging each agent against `view` for the stall watch.
    #[must_use]
    pub(crate) fn new<'a>(
        project: &ProjectWorld,
        terminals: impl Iterator<Item = &'a TerminalInfo>,
        view: &WorldView<'_>,
        (forecast, states, polling): (&DispatchForecast, &BTreeMap<(RepoId, IssueId), WorkState>, DaemonPollingState),
    ) -> Self {
        let in_repo = |issue: &QueuedIssue| issue.repo == project.repo;
        Self {
            repo: project.repo.clone(),
            agents: terminals
                .filter(|t| is_agent_of(t, &project.repo))
                .map(|t| running_agent(t, view, (states, polling)))
                .collect(),
            queue: DispatchForecast {
                dispatched: forecast.dispatched.iter().filter(|plan| in_repo(&plan.issue)).cloned().collect(),
                waiting: forecast.waiting.iter().filter(|waiting| in_repo(&waiting.issue)).cloned().collect(),
            },
            pull_requests: project.factory_pull_requests().into_iter().cloned().collect(),
            now_epoch_secs: view.snapshot.now_epoch_secs,
        }
    }

    /// Returns up to three sentences for the pass summary: the queue in dispatch order, the agents by stage, and the
    /// factory pull requests. Each is left out when empty, and one sentence says so when all three are.
    #[must_use]
    pub fn summary(&self) -> Vec<String> {
        let repo = &self.repo;
        let mut agents: Vec<&RunningAgent> = self.agents.iter().collect();
        agents.sort_by_key(|agent| agent.stage_order());
        let sentences: Vec<String> = [
            list_sentence(&format!("Queue for {repo}"), &self.queue_lines()),
            list_sentence(
                &format!("Agents for {repo}"),
                &agents.iter().map(|agent| agent.summary_entry()).collect::<Vec<_>>(),
            ),
            list_sentence(
                &format!("Pull requests for {repo}"),
                &self.pull_requests.iter().map(pull_request_line).collect::<Vec<_>>(),
            ),
        ]
        .into_iter()
        .flatten()
        .collect();
        if sentences.is_empty() { vec![format!("Nothing queued or in flight for {repo}.")] } else { sentences }
    }

    fn queue_lines(&self) -> Vec<String> {
        let dispatched = self
            .queue
            .dispatched
            .iter()
            .map(|plan| issue_line(&plan.issue, &format!("dispatches next pass on {}", plan.entry.label())));
        let waiting = self.queue.waiting.iter().map(|waiting| {
            let waits = waiting.conditions.iter();
            let waits: Vec<String> =
                waits.map(|condition| IssueWait::new(condition, self.now_epoch_secs).to_string()).collect();
            issue_line(&waiting.issue, &waits.join("; "))
        });
        dispatched.chain(waiting).collect()
    }
}

/// Returns `"<heading>: <entry>; <entry>."`, or `None` when there are no entries.
fn list_sentence(heading: &str, entries: &[String]) -> Option<String> {
    if entries.is_empty() {
        return None;
    }
    let list = entries.join("; ");
    let end = if list.ends_with('.') { "" } else { "." };
    Some(format!("{heading}: {list}{end}"))
}

fn running_agent(
    terminal: &TerminalInfo,
    view: &WorldView<'_>,
    (states, polling): (&BTreeMap<(RepoId, IssueId), WorkState>, DaemonPollingState),
) -> RunningAgent {
    let label = |key: &str| terminal.labels.get(key).cloned();
    let since = |at: Option<u64>| at.map(|at| view.snapshot.now_epoch_secs.saturating_sub(at));
    let slot =
        if view.holds_slot(terminal) { AgentSlot::Holds } else { resting_slot(terminal, view, (states, polling)) };
    RunningAgent {
        issue: label(ISSUE_LABEL),
        pull_request: label(PULL_REQUEST_LABEL),
        stage: label(STAGE_LABEL),
        terminal: terminal.address.clone(),
        harness: label(HARNESS_LABEL).unwrap_or_else(|| "?".to_owned()),
        model: label(MODEL_LABEL),
        state: shown_state(&view.ledger.stop_requests, terminal),
        running_secs: since(terminal.activity.started_at_epoch_secs),
        state_secs: since(terminal.activity.status_since_epoch_secs),
        message: terminal.activity.status_message.clone(),
        slot,
        stall: assess(view, terminal).and_then(|assessment| assessment.stall_note(view)),
        fingerprint: fingerprint_of(terminal).map(|fingerprint| fingerprint.to_string()),
    }
}

/// Returns what the issue of the resting agent in `terminal` waits for that no agent ends.
fn resting_slot(
    terminal: &TerminalInfo,
    view: &WorldView<'_>,
    (states, polling): (&BTreeMap<(RepoId, IssueId), WorkState>, DaemonPollingState),
) -> AgentSlot {
    let Some(state) = issue_of_agent(view, terminal).and_then(|issue| states.get(&issue)) else {
        return AgentSlot::Free;
    };
    let waits: Vec<IssueWait> = state
        .conditions_while(polling)
        .iter()
        .filter(|condition| condition.waits_on() != WaitsOn::Agent)
        .map(|condition| IssueWait::new(condition, view.snapshot.now_epoch_secs))
        .collect();
    if waits.is_empty() { AgentSlot::Free } else { AgentSlot::Waiting(waits) }
}

/// Returns `stopping` or `stopped` for an agent that was asked to stop, `paused at usage limit` while its screen shows
/// its harness's limit, and its `hc` state otherwise.
fn shown_state(stop_requests: &[StopRequest], terminal: &TerminalInfo) -> String {
    if let Some(stop) = StopProgress::of(stop_requests, terminal) {
        return stop.as_str().to_owned();
    }
    if terminal.activity.usage_limit.is_some() {
        return "paused at usage limit".to_owned();
    }
    terminal.status_state.clone()
}

/// The claimed issues of one project that egregore did not dispatch, by whether they pass `[queue]`.
#[derive(Default)]
struct UndispatchedIssues {
    passing: Vec<QueuedIssue>,
    outside_filter: BTreeSet<IssueId>,
}

/// Asks the tracker which claimed issues that egregore did not dispatch pass `[queue]`, since it lists claimed issues
/// whatever the filter says. An issue that the operator added passes.
fn undispatched_issues(
    project: &ProjectWorld,
    handle: Option<&ProjectHandle<'_>>,
    view: &WorldView<'_>,
    deps: &DaemonDeps<'_>,
) -> Result<UndispatchedIssues> {
    let listed = project.issues.as_ref().into_iter().flatten();
    let undispatched: Vec<&QueuedIssue> =
        listed.filter(|issue| issue.stage.is_claimed() && !view.is_dispatched(project, issue)).collect();
    let (Some(handle), false) = (handle, undispatched.is_empty()) else {
        return Ok(UndispatchedIssues::default());
    };
    let is_added = |issue: &IssueId| view.chosen(&project.repo, issue).is_some_and(ChosenIssue::is_in_queue);
    let (added, asked): (BTreeSet<IssueId>, BTreeSet<IssueId>) =
        undispatched.iter().map(|issue| issue.issue_id.clone()).partition(is_added);
    let passing = if asked.is_empty() {
        BTreeSet::new()
    } else {
        deps.check(
            Some(&project.repo),
            "check claimed issues against queue",
            handle.tracker.issues_passing_filter(&asked),
        )?
    };
    let outside_filter = asked.difference(&passing).cloned().collect();
    let passes = |issue: &&QueuedIssue| added.contains(&issue.issue_id) || passing.contains(&issue.issue_id);
    Ok(UndispatchedIssues { passing: undispatched.into_iter().filter(passes).cloned().collect(), outside_filter })
}

fn stalled_issues(
    project: &ProjectWorld,
    agents: &[&TerminalInfo],
    states: &BTreeMap<(RepoId, IssueId), WorkState>,
    view: &WorldView<'_>,
    deps: &DaemonDeps<'_>,
) -> Result<Vec<StalledIssue>> {
    let mut stalled = Vec::new();
    let Some(issues) = project.issues.as_ref() else {
        return Ok(stalled);
    };
    let worktrees = project.worktrees.as_slice();
    for issue in issues.iter().filter(|issue| issue.stage.is_claimed() && view.is_dispatched(project, issue)) {
        let issue_key = issue.issue_id.to_string();
        if agents.iter().any(|t| t.labels.get(ISSUE_LABEL).is_some_and(|id| *id == issue_key)) {
            continue;
        }
        // Issues waiting on spec review, CI, review triage, or an operator pause do not expect a live agent.
        let lacks_agent = states.get(&(project.repo.clone(), issue.issue_id.clone())).is_some_and(|state| {
            state
                .conditions
                .iter()
                .any(|condition| matches!(condition, Condition::NoAgent { .. } | Condition::StalledWithOperator { .. }))
        });
        if !lacks_agent {
            continue;
        }
        let expected_branch = issue.branch();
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

impl FactoryStatus {
    /// Renders all project statuses as indented human-readable lines.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let daemon_line = match self.daemon_polling {
            DaemonPollingState::Polling => "Daemon: polling".to_owned(),
            DaemonPollingState::Paused => "Daemon: paused (run `egregore daemon run` to start polling)".to_owned(),
            DaemonPollingState::Stopped => "Daemon: stopped (run `egregore daemon run` to continue)".to_owned(),
        };
        let mut lines = vec![daemon_line];
        if let Some(binary) = &self.newer_daemon_binary {
            lines.push(format!("Daemon build: older than {}. Restart the daemon to run it.", binary.display()));
        }
        lines.extend(self.memory_limit_secs.map(|secs| {
            format!("Agent memory: at the shared limit for {}, so no agent starts", format_duration(secs))
        }));
        let slots = self.harness_slots.iter().map(harness_slots_line);
        if self.harness_slots.is_empty() {
            lines.push("Harness slots: none".to_owned());
        } else {
            lines.push("Harness slots".to_owned());
            lines.extend(slots.map(|line| format!("  {line}")));
        }
        if self.role_slots.is_empty() {
            lines.push("Role slots: none".to_owned());
        } else {
            lines.push("Role slots".to_owned());
            lines.extend(self.role_slots.iter().map(|slots| format!("  {}", role_slots_line(slots))));
        }
        lines.extend(self.projects.iter().flat_map(ProjectStatus::lines));
        lines
    }
}

fn harness_slots_line(slots: &HarnessSlots) -> String {
    let HarnessSlots { harness, limit, holders, cooling } = slots;
    let cooling = if *cooling { ", cooling down" } else { "" };
    format!("{harness}: {}{cooling}", held(*limit, holders))
}

/// Returns `n of limit held`, followed by the holders' addresses when there are any.
fn held(limit: usize, holders: &[String]) -> String {
    let addresses = if holders.is_empty() { String::new() } else { format!(" ({})", holders.join(", ")) };
    format!("{} of {limit} held{addresses}", holders.len())
}

fn role_slots_line(slots: &RoleSlots) -> String {
    match slots {
        RoleSlots::Entry { role, entry, limit, holders, cooling, implicit } => {
            let implicit = if *implicit { ", from harness pools" } else { "" };
            let cooling = if *cooling { ", cooling down" } else { "" };
            format!("{role}: {entry} {}{implicit}{cooling}", held(*limit, holders))
        }
        RoleSlots::Aeon { terminal, model } => {
            let model = model.as_deref().unwrap_or("default model");
            format!("aeon: {model} in {terminal}, holds no harness slot")
        }
    }
}

impl ProjectStatus {
    fn lines(&self) -> Vec<String> {
        let ProjectOutlook { repo, agents, pull_requests, .. } = &self.outlook;
        let branch = if self.default_branch_green { "green" } else { "red" };
        let mut lines = vec![format!("{repo} (default branch {branch})")];
        lines.extend(self.queue.map(|queue| format!("  {}", queue.line(repo))));
        let unjudged = self.unjudged.iter();
        lines.extend(unjudged.map(|pr| format!("  Review triage failed on #{}: {}", pr.number, pr.reason)));
        section(&mut lines, "Agents", agents.iter().map(|agent| vec![agent.line()]));
        section(&mut lines, "In progress", self.in_progress.iter().map(|progress| vec![progress.line()]));
        section(&mut lines, "Held messages", self.held.iter().map(|held| vec![held.line()]));
        section(&mut lines, "Stalled", self.stalled.iter().map(StalledIssue::lines));
        let not_in_progress = self.not_in_progress.iter();
        section(
            &mut lines,
            "Not in progress",
            not_in_progress.map(|issue| vec![issue_line(issue, "no agent is working on it")]),
        );
        section(&mut lines, "Queue", self.outlook.queue_lines().into_iter().map(|line| vec![line]));
        section(&mut lines, "Pull requests", pull_requests.iter().map(|pr| self.pull_request_lines(pr)));
        lines
    }

    /// Returns `pr`'s line, followed by one nested line per failed review triage run on its head.
    fn pull_request_lines(&self, pr: &OpenPullRequest) -> Vec<String> {
        let failed =
            failed_review_runs(pr, &self.failed_runs).map(|run| format!("  review triage failed in {}", run.url));
        std::iter::once(pull_request_line(pr)).chain(failed).collect()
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

fn issue_line(issue: &QueuedIssue, outlook: &str) -> String {
    format!("{} {}: {outlook}", issue.issue_id, issue.title)
}

impl RunningAgent {
    fn stage_order(&self) -> usize {
        STAGE_ORDER.iter().position(|stage| self.stage.as_deref() == Some(stage.as_str())).unwrap_or(STAGE_ORDER.len())
    }

    fn summary_entry(&self) -> String {
        let stage = self.stage.as_deref().unwrap_or("agent");
        let work =
            work_label(self.pull_request.as_ref(), self.issue.as_ref()).unwrap_or_else(|| "unlabelled work".to_owned());
        format!("{stage} {work} in {} {} ({})", self.terminal, self.shown_fingerprint(), self.state)
    }

    fn shown_fingerprint(&self) -> String {
        format!("[{}]", self.fingerprint.as_deref().unwrap_or("no fingerprint"))
    }

    fn line(&self) -> String {
        let work = match (&self.pull_request, &self.issue, self.stage.as_deref()) {
            (Some(pr), _, _) => format!("pull request #{pr}"),
            (None, Some(issue), Some("spec")) => format!("{issue} being specced"),
            (None, Some(issue), _) => issue.clone(),
            (None, None, _) => "unlabelled issue".to_owned(),
        };
        let model = self.model.as_deref().unwrap_or("default model");
        let running = self.running_secs.map(|secs| format!(", running {}", format_duration(secs))).unwrap_or_default();
        let state = match self.state_secs {
            Some(secs) => format!("{} for {}", self.state, format_duration(secs)),
            None => self.state.clone(),
        };
        let message = self.message.as_deref().map(|msg| format!(": {msg}")).unwrap_or_default();
        let slot = match &self.slot {
            AgentSlot::Holds => format!("holds a {} slot", self.harness),
            AgentSlot::Waiting(waits) => format!("{}; holds no slot", waits_phrase(waits)),
            AgentSlot::Free => "holds no slot".to_owned(),
        };
        let stall = self.stall.as_deref().map(|note| format!("; {note}")).unwrap_or_default();
        let (terminal, fingerprint) = (&self.terminal, self.shown_fingerprint());
        format!(
            "{work} in {terminal} {fingerprint}: {}, {model}{running}, {state}{message}{stall}; {slot}",
            self.harness
        )
    }
}

impl IssueProgress {
    fn line(&self) -> String {
        let title = self.title.as_ref().map_or_else(String::new, |title| format!(" {title}"));
        let waits = if self.waits.is_empty() { String::new() } else { format!("; {}", waits_phrase(&self.waits)) };
        format!("{}{title}: {}{waits}", self.issue, self.step)
    }
}

impl IssueWait {
    fn new(condition: &Condition, now_epoch_secs: u64) -> Self {
        let ends_in_secs = condition.until().map(|until| until.saturating_sub(now_epoch_secs));
        Self { condition: condition.clone(), ends_in_secs }
    }
}

impl fmt::Display for IssueWait {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.condition.fmt(f)?;
        self.ends_in_secs.map_or(Ok(()), |secs| write!(f, ", in {}", format_duration(secs)))
    }
}

/// Returns `waits` with who each one is on, as `waits on egregore: review triage`.
fn waits_phrase(waits: &[IssueWait]) -> String {
    let phrases: Vec<String> =
        waits.iter().map(|wait| format!("waits on {}: {wait}", wait.condition.waits_on())).collect();
    phrases.join("; ")
}

impl QueueLine {
    fn line(self, repo: &RepoId) -> String {
        match self {
            Self::Passing(1) => format!("Queue for {repo}: 1 open issue passes the filter."),
            Self::Passing(count) => format!("Queue for {repo}: {count} open issues pass the filter."),
            Self::Missing => format!("Queue for {repo}: no [queue] section, so egregore daemon run will not start."),
        }
    }
}

impl WaitingMessage {
    fn line(&self) -> String {
        let HeldMessage { terminal, about, reason } = &self.message;
        format!("{terminal}: {about}: {reason}, held for {}", format_duration(self.held_secs))
    }
}

impl StalledIssue {
    fn lines(&self) -> Vec<String> {
        let head = format!("{} {}: egregore started it, but no agent runs it", self.issue.issue_id, self.issue.title);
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
    format!("#{} ({}): {}", pr.number, pr.head_ref, pull_request_state(pr))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use egregore_contracts::ContextLimit;
    use egregore_factory_rules::daemon::roles::{PoolEntry, Role};
    use egregore_factory_rules::daemon::slots::{HarnessSlots, RoleSlots};
    use egregore_factory_rules::daemon::work_state::Condition;
    use egregore_factory_rules::daemon::{DispatchForecast, DispatchPlan, QueuedIssue, Stage, WaitingIssue};
    use egregore_factory_rules::fingerprint::Fingerprint;
    use egregore_factory_rules::labels::Priority;
    use egregore_factory_rules::ports::{
        HeadCi, IssueId, Mergeability, OpenPullRequest, RepoId, StatusSource, StatusVerdict, TerminalActivity,
        TerminalInfo, UsageLimit,
    };

    use super::{AgentSlot, FactoryStatus, ProjectOutlook, RunningAgent, shown_state};

    #[test]
    fn status_lists_each_role_entry_with_its_holders_and_the_aeon_beside_the_harness_slots() {
        let entry = |role, entry: &str, holders: &[&str], implicit| RoleSlots::Entry {
            role,
            entry: entry.to_owned(),
            limit: 1,
            holders: holders.iter().map(|holder| (*holder).to_owned()).collect(),
            cooling: false,
            implicit,
        };
        let status = FactoryStatus {
            daemon_polling: super::DaemonPollingState::Polling,
            newer_daemon_binary: None,
            memory_limit_secs: None,
            harness_slots: vec![HarnessSlots {
                harness: "claude".to_owned(),
                limit: 2,
                holders: vec!["t3".to_owned()],
                cooling: false,
            }],
            role_slots: vec![
                entry(Role::Spec, "claude/fable", &["t3"], false),
                entry(Role::Implementation, "pi/qwen", &[], true),
                RoleSlots::Aeon { terminal: "t1".to_owned(), model: Some("fable".to_owned()) },
            ],
            projects: Vec::new(),
        };

        assert_eq!(
            status.lines(),
            [
                "Daemon: polling",
                "Harness slots",
                "  claude: 1 of 2 held (t3)",
                "Role slots",
                "  spec: claude/fable 1 of 1 held (t3)",
                "  implementation: pi/qwen 0 of 1 held, from harness pools",
                "  aeon: fable in t1, holds no harness slot",
            ]
        );
    }

    #[test]
    fn status_says_when_the_daemon_runs_an_older_build_than_the_one_on_disk() {
        // Setup
        let status = FactoryStatus {
            daemon_polling: super::DaemonPollingState::Polling,
            newer_daemon_binary: Some(PathBuf::from("/home/me/.cargo/bin/egregore")),
            memory_limit_secs: None,
            harness_slots: Vec::new(),
            role_slots: Vec::new(),
            projects: Vec::new(),
        };

        // Execute
        let lines = status.lines();

        // Assert
        assert_eq!(
            lines[..2],
            ["Daemon: polling", "Daemon build: older than /home/me/.cargo/bin/egregore. Restart the daemon to run it.",]
        );
    }

    #[test]
    fn status_says_no_role_slots_without_harnesses_or_a_live_aeon() {
        let status = FactoryStatus {
            daemon_polling: super::DaemonPollingState::Polling,
            newer_daemon_binary: None,
            memory_limit_secs: None,
            harness_slots: Vec::new(),
            role_slots: Vec::new(),
            projects: Vec::new(),
        };

        assert_eq!(status.lines(), ["Daemon: polling", "Harness slots: none", "Role slots: none"]);
    }

    fn green() -> RepoId {
        RepoId::parse("acme/green").expect("repo")
    }

    fn agent(terminal: &str, stage: Option<&str>, issue: Option<&str>, pull_request: Option<&str>) -> RunningAgent {
        RunningAgent {
            issue: issue.map(str::to_owned),
            pull_request: pull_request.map(str::to_owned),
            stage: stage.map(str::to_owned),
            terminal: terminal.to_owned(),
            harness: "claude".to_owned(),
            model: None,
            state: "working".to_owned(),
            running_secs: None,
            state_secs: None,
            message: None,
            slot: AgentSlot::Holds,
            stall: None,
            fingerprint: Some(format!("fp{}-abc123", terminal.trim_start_matches('t'))),
        }
    }

    fn issue(number: u64, title: &str) -> QueuedIssue {
        QueuedIssue {
            repo: green(),
            issue_id: IssueId::GitHub(number),
            stage: Stage::Ready,
            title: title.to_owned(),
            priority: Priority::Unset,
            issue_type: None,
            labels: Vec::new(),
            created_at: "2026-12-07T00:00:00Z".to_owned(),
            branch_hint: None,
            open_blockers: Vec::new(),
            stage_actor: None,
            previous_stage: None,
            label_actors: Vec::new(),
        }
    }

    fn outlook() -> ProjectOutlook {
        ProjectOutlook {
            repo: green(),
            agents: Vec::new(),
            queue: DispatchForecast::default(),
            pull_requests: Vec::new(),
            now_epoch_secs: 1_000,
        }
    }

    #[test]
    fn a_queued_line_says_how_long_until_a_wait_of_known_length_ends() {
        // Setup
        let mut outlook = outlook();
        let waiting = WaitingIssue {
            issue: issue(5, "Use it"),
            conditions: vec![Condition::CiRepairDelay { starts_at: 1_720 }, Condition::DefaultBranchRed],
        };
        outlook.queue = DispatchForecast { dispatched: Vec::new(), waiting: vec![waiting] };

        // Execute
        let lines = outlook.queue_lines();

        // Assert
        assert_eq!(lines, ["#5 Use it: the delay before a CI repair, in 12m; default branch CI is red"]);
    }

    #[test]
    fn the_summary_lists_the_queue_in_dispatch_order_agents_by_stage_and_pull_requests() {
        let mut full = outlook();
        full.queue = DispatchForecast {
            dispatched: vec![DispatchPlan {
                issue: issue(4, "Add a flag"),
                entry: PoolEntry {
                    role: Role::Implementation,
                    harness: "claude".to_owned(),
                    model: "opus".to_owned(),
                    effort: "high".to_owned(),
                    mode: None,
                    context_limit: ContextLimit::Default,
                    daytime_slots: 1,
                    nighttime_slots: 1,
                    implicit: false,
                },
                fingerprint: Fingerprint::parse("dflg-abc123").expect("fingerprint"),
            }],
            waiting: vec![WaitingIssue {
                issue: issue(5, "Use it"),
                conditions: vec![Condition::OpenBlockers(vec!["#4".to_owned()])],
            }],
        };
        full.agents = vec![
            RunningAgent { fingerprint: None, ..agent("t1", None, Some("#1"), None) },
            agent("t2", Some("repair"), None, Some("9")),
            agent("t3", Some("implement"), Some("#3"), None),
            agent("t4", Some("spec"), Some("#2"), None),
        ];
        full.pull_requests = vec![OpenPullRequest {
            opened_at: None,
            lints: None,
            number: 9,
            approval: egregore_factory_rules::ports::Approval::None,
            title: "Fix".to_owned(),
            head_sha: "sha".to_owned(),
            head_ref: "egregore/issue-8".to_owned(),
            base_ref: "main".to_owned(),
            labels: Vec::new(),
            ci: HeadCi::Passed,
            review_triage: Some(StatusVerdict {
                state: "success".to_owned(),
                description: "Approved by the maintainer.".to_owned(),
                source: StatusSource::Forge(Some("github-actions[bot]".to_owned())),
            }),
            body: String::new(),
            label_actors: Vec::new(),
            mergeable: Mergeability::Clean,
            origin: egregore_factory_rules::ports::PullRequestOrigin::SameRepository,
            unresolved_threads: false,
        }];

        assert_eq!(
            full.summary(),
            [
                "Queue for acme/green: #4 Add a flag: dispatches next pass on claude/opus; #5 Use it: blocked by #4.",
                "Agents for acme/green: spec #2 in t4 [fp4-abc123] (working); implement #3 in t3 [fp3-abc123] \
                 (working); repair pull request #9 in t2 [fp2-abc123] (working); agent #1 in t1 [no fingerprint] \
                 (working).",
                "Pull requests for acme/green: #9 (egregore/issue-8): CI passed, review triage success: Approved by the \
                 maintainer.",
            ]
        );
    }

    #[test]
    fn the_summary_leaves_out_empty_sections_and_says_so_when_nothing_is_in_flight() {
        let mut agents_only = outlook();
        agents_only.agents = vec![agent("t1", Some("implement"), Some("#3"), None)];

        assert_eq!(agents_only.summary(), ["Agents for acme/green: implement #3 in t1 [fp1-abc123] (working)."]);
        assert_eq!(outlook().summary(), ["Nothing queued or in flight for acme/green."]);
    }

    #[test]
    fn an_agent_paused_at_its_usage_limit_shows_as_paused_rather_than_done() {
        let mut terminal = TerminalInfo {
            address: "t-agent".to_owned(),
            name: None,
            cwd: PathBuf::from("/wt"),
            status_state: "done".to_owned(),
            labels: Default::default(),
            activity: TerminalActivity::default(),
        };
        assert_eq!(shown_state(&[], &terminal), "done");

        terminal.activity.usage_limit =
            Some(UsageLimit { notice: "∷ Usage limit reached".to_owned(), resets_at: None });
        let mut paused = outlook();
        paused.agents = vec![RunningAgent {
            state: shown_state(&[], &terminal),
            ..agent("t-agent", Some("implement"), Some("#21"), None)
        }];

        assert_eq!(
            paused.summary(),
            ["Agents for acme/green: implement #21 in t-agent [fp-agent-abc123] (paused at usage limit)."]
        );
    }
}
