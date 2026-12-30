//! Multi-project daemon pass: central resource mirrors read once into an immutable snapshot and diff, pure
//! reconcilers emit idempotent intents, and an executor applies primitive effects with per-project fault isolation.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use egregore_contracts::{Slept, is_aeon_terminal, is_known_status};

use egregore_factory_rules::aeon_pause::aeon_harness;
use egregore_factory_rules::config::{ForgeKind, ProjectConfig};
use egregore_factory_rules::daemon::effect::EffectKey;
use egregore_factory_rules::daemon::reconciler::{DEFAULT_RECONCILERS, Reconciler, forecast_dispatch};
use egregore_factory_rules::daemon::work_state::{WorkState, blocking_requests, work_states};
use egregore_factory_rules::daemon::world::{
    HARNESS_LABEL, Observed, PassOverlay, ProjectWorld, ResourceSet, WorldView, is_busy_status,
};
use egregore_factory_rules::daemon::{DaemonConfig, DispatchPlan, Stage, WaitingIssue};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog, LedgerLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    ArchonMailbox, BoardStore, ClassifierBackend, CodeForge, DaemonPollingState, GitInspector, HarnessLauncher,
    HeldMessage, IssueId, IssueTracker, KeepAwake, LedgerStore, MirrorStore, RepoId, RuleRunner, SleepInhibitor,
    SpecStore, SwarmRuntimeState, TerminalInfo, WaitObservation, WorktreeManager,
};

use crate::aeon::{cool_down_limited_aeon, deliver_aeon_mail};
use crate::dependency_graph;
use crate::digest::{DigestDelivery, send_due_digest};
use crate::operator_work::VerdictSource;
use crate::status::ProjectOutlook;
use crate::work_registry::WorkRegistry;

mod controller;
mod executor;
mod failed_runs;
#[cfg(test)]
pub(crate) mod fakes;
mod launch_stop;
pub mod mirror;
mod observations;
pub(crate) use observations::is_read_in_full;
mod roster;
mod waiting_repairs;

pub use controller::{ControllerOptions, FactoryController};
pub use launch_stop::launch_stop;
pub use mirror::{InMemoryMirrorStore, ObservedPass, ReadPolicy, observe_world};
pub use roster::{
    Applied, ApplyMachine, ConnectProject, FixedRoster, MachineRoster, ManifestRoster, OwnedProject, ProjectRoster,
};

/// Managed repository handle passed into [`run_pass`].
#[derive(Clone)]
pub struct ProjectHandle<'a> {
    pub repo: RepoId,
    pub path: PathBuf,
    pub config: ProjectConfig,
    pub tracker: &'a dyn IssueTracker,
    pub forge: &'a dyn CodeForge,
}

impl fmt::Debug for ProjectHandle<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProjectHandle").field("repo", &self.repo).field("path", &self.path).finish_non_exhaustive()
    }
}

/// Builds the decision model a project's manifest names, or `None` for rule-only triage.
pub type DecisionModel<'a> = &'a dyn Fn(&ProjectConfig) -> Result<Option<Box<dyn ClassifierBackend>>>;

/// What the daemon judges pull requests with on this machine.
#[derive(Clone, Copy)]
pub struct ReviewTools<'a> {
    /// Folder of the private clones, one for each project, that hold the default branch's rules. No agent can write it.
    pub clones: &'a Path,
    pub git: &'a dyn Fn(ForgeKind) -> Box<dyn GitInspector>,
    pub rules: &'a dyn RuleRunner,
}

impl fmt::Debug for ReviewTools<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReviewTools").field("clones", &self.clones).finish_non_exhaustive()
    }
}

/// Runtime port implementations injected into [`run_pass`].
pub struct DaemonDeps<'a> {
    pub worktrees: &'a dyn WorktreeManager,
    pub launcher: &'a dyn HarnessLauncher,
    pub ledger: &'a dyn LedgerStore,
    pub runtime_state: &'a dyn SwarmRuntimeState,
    pub mirrors: &'a dyn MirrorStore,
    pub specs: &'a dyn SpecStore,
    /// What agents and the operator say to each other.
    pub board: &'a dyn BoardStore,
    pub log: &'a dyn DaemonLog,
    /// Judges the issues the daemon triages at pickup, and the pull requests it reviews.
    pub decision_model: DecisionModel<'a>,
    /// `None` for a caller that applies no effects, such as `egregore status`.
    pub review: Option<ReviewTools<'a>>,
    /// The archons that work on pull requests. `None` for a caller that runs none, which leaves that work for the daemon.
    pub archons: Option<&'a dyn ArchonMailbox>,
    /// The directory of this machine's templates. `None` for a caller that writes no prompt, such as `egregore status`.
    pub machine_templates: Option<&'a Path>,
}

impl fmt::Debug for DaemonDeps<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DaemonDeps").finish_non_exhaustive()
    }
}

impl DaemonDeps<'_> {
    /// Hands back `result`, first logging a failure of `call` for `repo`.
    pub(crate) fn check<T>(&self, repo: Option<&RepoId>, call: &str, result: Result<T>) -> Result<T> {
        logged(self.log, repo, call, result)
    }

    /// Logs `event` for `repo` and records `key`, unless an earlier pass recorded it.
    pub(crate) fn record_once(
        &self,
        repo: &RepoId,
        key: &EffectKey,
        event: &DaemonEvent<'_>,
        now_epoch_secs: u64,
    ) -> Result<()> {
        if self.check(Some(repo), "read applied effects", self.ledger.is_effect_applied(key))? {
            return Ok(());
        }
        self.log.record(event)?;
        self.check(Some(repo), "record logged event", self.ledger.record_effect(key, now_epoch_secs))
    }

    /// Hands back what `result` holds, or `None` after logging a failure of `call` for `repo`, for a read the pass
    /// can go on without.
    pub(crate) fn tolerate<T>(&self, repo: Option<&RepoId>, call: &str, result: Result<T>) -> Result<Option<T>> {
        tolerated(self.log, repo, call, result)
    }
}

/// Hands back `result`, first writing a failure of `call` for `repo` to `log`.
pub(crate) fn logged<T>(log: &dyn DaemonLog, repo: Option<&RepoId>, call: &str, result: Result<T>) -> Result<T> {
    result.or_else(|error| {
        log.record(&DaemonEvent::CallFailed { repo, call, error: &error })?;
        Err(error)
    })
}

/// Hands back what `result` holds, or `None` after writing a failure of `call` for `repo` to `log`.
pub(crate) fn tolerated<T>(
    log: &dyn DaemonLog,
    repo: Option<&RepoId>,
    call: &str,
    result: Result<T>,
) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) => {
            log.record(&DaemonEvent::CallFailed { repo, call, error: &error })?;
            Ok(None)
        }
    }
}

/// A failed port call inside a pass step that isolates failures, named for the line that reports it.
struct Failure {
    call: &'static str,
    error: Error,
}

type Outcome<T> = std::result::Result<T, Failure>;

fn attempt<T>(call: &'static str, result: Result<T>) -> Outcome<T> {
    result.map_err(|error| Failure { call, error })
}

/// Summary of actions taken during one daemon pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PassSummary {
    pub cleaned_worktrees: Vec<PathBuf>,
    /// Closed issues whose factory stage labels were removed in this pass.
    pub released_issues: Vec<(RepoId, IssueId)>,
    /// Open issues whose stage moved in this pass because of the pull request closing them.
    pub moved_issues: Vec<(RepoId, IssueId)>,
    pub paused_repos: Vec<RepoId>,
    pub launched: Vec<DispatchPlan>,
    /// Ready issues not dispatched in this pass, paired with why each waits.
    pub waiting: Vec<WaitingIssue>,
    /// Work other than a ready issue that waits, by project.
    pub other_waits: Vec<(RepoId, WaitObservation)>,
    pub repaired_prs: Vec<u64>,
    /// Messages for idle agents that wait for a slot on their harness.
    pub held_messages: Vec<(RepoId, HeldMessage)>,
    /// Terminals of stalled agents nudged in this pass.
    pub nudged: Vec<String>,
    /// Terminals of stalled agents stopped in this pass.
    pub stopped: Vec<String>,
    pub rate_limited_harnesses: Vec<String>,
    pub active_runs: usize,
    /// Sentences naming each project's queue, agents, and factory pull requests once the pass ends.
    pub outlook: Vec<String>,
    /// Terminals Herdr reported in a state egregore does not know, which count as not busy.
    pub unknown_states: Vec<UnknownAgentState>,
}

/// A terminal Herdr reported in a state egregore does not know.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct UnknownAgentState {
    pub address: String,
    pub state: String,
}

impl UnknownAgentState {
    /// Lists the terminals among `terminals` whose Herdr state egregore does not know.
    fn among(terminals: &[TerminalInfo]) -> Vec<Self> {
        terminals
            .iter()
            .filter(|terminal| !is_known_status(&terminal.status_state))
            .map(|terminal| Self { address: terminal.address.clone(), state: terminal.status_state.clone() })
            .collect()
    }

    /// Returns the daemon log line naming this terminal and its state.
    #[must_use]
    pub fn event(&self) -> DaemonEvent<'_> {
        DaemonEvent::UnknownAgentState { address: &self.address, state: &self.state }
    }
}

impl PassSummary {
    fn note_rate_limited(&mut self, harness: &str) {
        if !self.rate_limited_harnesses.iter().any(|listed| listed == harness) {
            self.rate_limited_harnesses.push(harness.to_owned());
        }
    }

    /// Counts the harness of each agent paused at a usage limit, the aeon included, in every pass it stays paused and
    /// its harness cools.
    fn note_paused_harnesses(&mut self, view: &WorldView<'_>) {
        let paused = view.active_terminals().filter(|terminal| terminal.activity.usage_limit.is_some());
        let harnesses = paused.filter_map(|terminal| {
            let label = terminal.labels.get(HARNESS_LABEL).cloned();
            label.or_else(|| is_aeon_terminal(terminal).then(|| aeon_harness(view.config, terminal)).flatten())
        });
        for harness in harnesses.filter(|harness| view.is_harness_cooling(harness)) {
            self.note_rate_limited(&harness);
        }
    }
}

/// Optional runtime context passed into [`run_pass`] and [`run_once`]. Its default runs [`DEFAULT_RECONCILERS`] under
/// [`ReadPolicy::Strict`].
pub struct PassContext<'a> {
    pub reconcilers: &'a [&'a dyn Reconciler],
    pub policy: ReadPolicy,
    pub daemon_cwd: Option<&'a Path>,
    pub cli_help: Option<&'a str>,
    /// Folder each project's dependency graph is kept current in, or `None` to leave the graphs alone.
    pub graph_dir: Option<&'a Path>,
    /// Optional in-memory graph registry served by `GraphViewer` RPC.
    pub graph_registry: Option<&'a egregore_factory_graph::GraphRegistry>,
    /// Optional in-memory work registry served by `WorkViewer` RPC.
    pub work_registry: Option<&'a WorkRegistry>,
}

impl Default for PassContext<'_> {
    fn default() -> Self {
        Self {
            reconcilers: &DEFAULT_RECONCILERS,
            policy: ReadPolicy::Strict,
            daemon_cwd: None,
            cli_help: None,
            graph_dir: None,
            graph_registry: None,
            work_registry: None,
        }
    }
}

impl fmt::Debug for PassContext<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PassContext").field("daemon_cwd", &self.daemon_cwd).finish_non_exhaustive()
    }
}

/// Executes one daemon scheduling and cleanup pass across `projects`, with the reconcilers, read policy, and aeon and
/// graph context `context` names.
///
/// # Errors
///
/// Returns an error when mirror observation fails under [`ReadPolicy::Strict`], ledger reads or writes fail, or writing
/// the daemon log fails.
pub fn run_pass(
    config: &DaemonConfig,
    projects: &[ProjectHandle<'_>],
    deps: &DaemonDeps<'_>,
    current_hour: u8,
    now_epoch_secs: u64,
    context: &PassContext<'_>,
) -> Result<PassSummary> {
    let log = LedgerLog::new(deps.ledger, deps.log, now_epoch_secs);
    let deps = DaemonDeps { log: &log, ..*deps };
    run_recorded_pass(config, projects, &deps, current_hour, now_epoch_secs, context)
}

/// Runs a pass whose `deps.log` already records in the ledger.
fn run_recorded_pass(
    config: &DaemonConfig,
    projects: &[ProjectHandle<'_>],
    deps: &DaemonDeps<'_>,
    current_hour: u8,
    now_epoch_secs: u64,
    context: &PassContext<'_>,
) -> Result<PassSummary> {
    let repos: Vec<RepoId> = projects.iter().map(|project| project.repo.clone()).collect();
    deps.log.record(&DaemonEvent::PassStarted { projects: &repos })?;

    let observed = observe_projects(config, projects, deps, context.policy, current_hour, now_epoch_secs)?;
    failed_runs::log_failed_triage_runs(deps, projects, &observed.snapshot)?;
    let mut summary = PassSummary::default();
    for project in &observed.snapshot.projects {
        if matches!(project.default_branch_failure, Observed::Fresh(Some(_))) {
            summary.paused_repos.push(project.repo.clone());
        }
    }
    let mut initial_overlay = PassOverlay::default();
    deliver_aeon_mail(config, deps, &observed, &mut initial_overlay)?;
    let aeon = active_aeon(config, &observed, &initial_overlay);
    cool_down_limited_aeon(config, deps, aeon.as_ref(), now_epoch_secs, &mut initial_overlay)?;

    let (overlay, skipped_repos) = executor::Executor { config, projects, deps, now_epoch_secs }.run(
        context.reconcilers,
        &observed.snapshot,
        &observed.diff,
        &observed.ledger,
        initial_overlay,
        &mut summary,
    )?;
    keep_held_messages(deps, &observed.snapshot.projects, &summary.held_messages, now_epoch_secs)?;
    let view = WorldView {
        config,
        snapshot: &observed.snapshot,
        diff: &observed.diff,
        ledger: &observed.ledger,
        overlay: &overlay,
    };
    summary.note_paused_harnesses(&view);
    mirror::commit_mirror_state(deps, &view, &observed.previous, &skipped_repos)?;
    mirror::commit_activity(deps, &view)?;
    log_untrusted_ready_markers(deps.log, &view)?;
    waiting_repairs::log_waiting_repairs(deps, &view)?;
    let forecast = forecast_dispatch(&view);
    let states = work_states(&view, &forecast);
    summary.outlook = observed
        .snapshot
        .projects
        .iter()
        .flat_map(|project| {
            ProjectOutlook::new(
                project,
                view.active_terminals(),
                &view,
                (&forecast, &states, DaemonPollingState::Polling),
            )
            .summary()
        })
        .collect();
    observations::record_waits(deps, &observed.snapshot, &states, &summary)?;
    observations::record_steps(deps, &observed.snapshot, &states)?;
    record_blocking_requests(deps, &view, &states)?;
    name_pending_tabs(deps, &observed.snapshot.terminals)?;
    publish_graphs_and_work(projects, (&view, &states), context, deps)?;
    summary.active_runs = view.active_terminals().filter(|t| view.holds_slot(t)).count();
    summary.unknown_states = UnknownAgentState::among(&observed.snapshot.terminals);
    Ok(summary)
}

/// Reads what a pass reads of `projects`, and records the agents and pull requests it saw.
fn observe_projects(
    config: &DaemonConfig,
    projects: &[ProjectHandle<'_>],
    deps: &DaemonDeps<'_>,
    policy: ReadPolicy,
    current_hour: u8,
    now_epoch_secs: u64,
) -> Result<ObservedPass> {
    let resources = ResourceSet::DAEMON_PASS;
    let observed = mirror::observe_world(config, projects, deps, resources, policy, current_hour, now_epoch_secs)?;
    let ObservedPass { snapshot, diff, ledger, .. } = &observed;
    let overlay = PassOverlay::default();
    observations::record_observations(deps, &WorldView { config, snapshot, diff, ledger, overlay: &overlay })?;
    Ok(observed)
}

/// Observes `projects` without acting on what it reads, and publishes the graphs and work `context` keeps. `deps.log`
/// already records in the ledger.
fn run_observation(
    config: &DaemonConfig,
    projects: &[ProjectHandle<'_>],
    deps: &DaemonDeps<'_>,
    current_hour: u8,
    now_epoch_secs: u64,
    context: &PassContext<'_>,
) -> Result<()> {
    let policy = ReadPolicy::BestEffort;
    let observed = observe_projects(config, projects, deps, policy, current_hour, now_epoch_secs)?;
    mirror::commit_observed_state(deps, &observed.snapshot, &observed.previous)?;
    let overlay = PassOverlay::default();
    let ObservedPass { snapshot, diff, ledger, .. } = &observed;
    let view = WorldView { config, snapshot, diff, ledger, overlay: &overlay };
    let states = work_states(&view, &forecast_dispatch(&view));
    record_blocking_requests(deps, &view, &states)?;
    publish_graphs_and_work(projects, (&view, &states), context, deps)
}

/// Tells the board which requests to the operator hold work, so that a reminder can end once its thread starts to. A pass
/// that could not read a project in full tells it nothing, because a request it missed would look like one that starts
/// to hold work at the next full read.
fn record_blocking_requests(
    deps: &DaemonDeps<'_>,
    view: &WorldView<'_>,
    states: &BTreeMap<(RepoId, IssueId), WorkState>,
) -> Result<()> {
    if !view.snapshot.projects.iter().all(is_read_in_full) {
        return Ok(());
    }
    let blocking = blocking_requests(states, &view.ledger.open_requests);
    let recorded = deps.board.record_blocking_requests(&blocking, view.snapshot.now_epoch_secs);
    deps.check(None, "record blocking requests", recorded)
}

/// Rebuilds the dependency graphs, and then publishes `states` and what waits for the operator, which read them.
fn publish_graphs_and_work(
    projects: &[ProjectHandle<'_>],
    (view, states): (&WorldView<'_>, &BTreeMap<(RepoId, IssueId), WorkState>),
    context: &PassContext<'_>,
    deps: &DaemonDeps<'_>,
) -> Result<()> {
    if let Some(dir) = context.graph_dir {
        dependency_graph::refresh_graphs(projects, dir, context.graph_registry, deps.log)?;
    }
    if let Some(work) = context.work_registry {
        let verdicts = VerdictSource { ledger: deps.ledger, log: deps.log };
        work.publish((view, states), projects, context.graph_registry, verdicts)?;
    }
    Ok(())
}

/// Returns the live aeon terminal, counting one this pass launched.
fn active_aeon(config: &DaemonConfig, observed: &ObservedPass, overlay: &PassOverlay) -> Option<TerminalInfo> {
    let ObservedPass { snapshot, diff, ledger, .. } = observed;
    WorldView { config, snapshot, diff, ledger, overlay }.active_aeon().cloned()
}

/// Replaces each polled project's held messages in the ledger, an empty list included, so `egregore status` stops
/// showing a message once it goes out.
fn keep_held_messages(
    deps: &DaemonDeps<'_>,
    projects: &[ProjectWorld],
    held_messages: &[(RepoId, HeldMessage)],
    now_epoch_secs: u64,
) -> Result<()> {
    for project in projects {
        let held: Vec<HeldMessage> = held_messages
            .iter()
            .filter(|(repo, _)| *repo == project.repo)
            .map(|(_, message)| message.clone())
            .collect();
        let replaced = deps.runtime_state.replace_held_messages(&project.repo, &held, now_epoch_secs);
        deps.check(Some(&project.repo), "record held messages", replaced)?;
    }
    Ok(())
}

/// Logs each ready issue the pass skips because someone other than the maintainer marked it ready.
fn log_untrusted_ready_markers(log: &dyn DaemonLog, view: &WorldView<'_>) -> Result<()> {
    for project in &view.snapshot.projects {
        let Observed::Fresh(issues) = &project.issues else {
            continue;
        };
        let ready = issues
            .iter()
            .filter(|issue| issue.stage == Stage::Ready && !view.is_issue_reverted(&issue.repo, &issue.issue_id));
        for issue in ready {
            if let Some(marked_ready_by) = issue.untrusted_ready_marker(&project.maintainer) {
                log.record(&DaemonEvent::IssueSkipped {
                    repo: &issue.repo,
                    issue_id: &issue.issue_id,
                    marked_ready_by,
                })?;
            }
        }
    }
    Ok(())
}

/// Names the Herdr tabs that earlier launches left unnamed.
fn name_pending_tabs(deps: &DaemonDeps<'_>, terminals: &[TerminalInfo]) -> Result<()> {
    // Log a failure and carry on, since a tab name is cosmetic and must never fail a pass or skip the digest.
    deps.tolerate(None, "name Herdr tabs", deps.launcher.name_pending_tabs(terminals)).map(drop)
}

/// Returns the line that closes a pass with `outcome`, naming the next pass time in loop mode or `Stopping.` in
/// `--once`.
pub(crate) fn pass_closing(
    outcome: &Result<PassSummary>,
    took_secs: u64,
    next_pass_at: Option<u64>,
) -> DaemonEvent<'_> {
    match outcome {
        Ok(summary) => DaemonEvent::PassFinished { took_secs, next_pass_at, outlook: &summary.outlook },
        Err(_) => DaemonEvent::PassFailed { took_secs, next_pass_at },
    }
}

pub use crate::time::regina_hour;

/// Executes a single daemon pass with `context`, updates the sleep inhibitor, sends a due digest, and writes the line
/// that closes the pass.
///
/// # Errors
///
/// Returns an error on any pass, sleep inhibitor, digest, or daemon log failure after logging `PassFailed`.
pub fn run_once<N, D>(
    config: &DaemonConfig,
    projects: &[ProjectHandle<'_>],
    deps: &DaemonDeps<'_>,
    inhibitor: &mut dyn SleepInhibitor,
    mut now_epoch_secs: N,
    connect_digest: D,
    context: &PassContext<'_>,
) -> Result<PassSummary>
where
    N: FnMut() -> u64,
    D: FnOnce() -> Option<DigestDelivery>,
{
    let started_at = now_epoch_secs();
    let hour = regina_hour(started_at);
    let log = LedgerLog::new(deps.ledger, deps.log, started_at);
    let deps = &DaemonDeps { log: &log, ..*deps };
    let outcome = (|| -> Result<PassSummary> {
        let summary = run_recorded_pass(config, projects, deps, hour, started_at, context)?;
        for unknown in &summary.unknown_states {
            deps.log.record(&unknown.event())?;
        }
        deps.check(
            None,
            "hold sleep inhibitor",
            update_sleep_inhibitor(inhibitor, config.keep_awake, summary.active_runs),
        )?;
        deps.check(None, "send digest", send_due_digest(config, deps.ledger, hour, started_at, connect_digest))?;
        observations::clear_faults(deps, started_at, started_at)?;
        Ok(summary)
    })();
    let took_secs = now_epoch_secs().saturating_sub(started_at);
    let closed = deps.log.record(&pass_closing(&outcome, took_secs, None));
    match outcome {
        Ok(summary) => closed.map(|()| summary),
        Err(err) => {
            // Preserve the primary failure if writing the closing PassFailed line also fails.
            drop(closed);
            Err(err)
        }
    }
}

/// Counts live factory terminals currently executing an agent task.
#[must_use]
pub fn count_active_runs(terminals: &[TerminalInfo]) -> usize {
    terminals.iter().filter(|t| t.labels.contains_key(HARNESS_LABEL) && is_busy_status(&t.status_state)).count()
}

/// Reason the daemon sleep wait ended and triggered another scheduling pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeReason {
    IntervalElapsed,
    SlotFreed,
    CooldownExpired,
    /// The operator paused or resumed polling, or something asked for a pass, during the wait.
    Interrupted,
}

/// Timing, clock, sleep, and failure hooks for [`wait_for_next_pass`].
pub struct WaitOptions<N, S, F> {
    pub initial_active_runs: usize,
    pub interval: Duration,
    pub poll_step: Duration,
    pub now_epoch_secs: N,
    pub sleep_fn: S,
    /// Receives the name of a failed wait step and its error.
    pub on_step_failure: F,
}

impl<N, S, F> fmt::Debug for WaitOptions<N, S, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WaitOptions")
            .field("initial_active_runs", &self.initial_active_runs)
            .field("interval", &self.interval)
            .field("poll_step", &self.poll_step)
            .finish_non_exhaustive()
    }
}

/// Name of the wait step that reads a harness cooldown from the ledger.
const READ_COOLDOWN_STEP: &str = "wait for next pass: read harness cooldown";
/// Name of the wait step that lists live terminals.
const LIST_TERMINALS_STEP: &str = "wait for next pass: list terminals";
/// Name of the wait step that holds or releases the sleep inhibitor.
const HOLD_INHIBITOR_STEP: &str = "wait for next pass: hold sleep inhibitor";

/// Waits up to `options.interval`, waking early when a running slot frees up or a harness cooldown expires.
///
/// A failed step is reported through `options.on_step_failure` with the step's name, and the wait goes on with its
/// next step. A harness whose cooldown cannot be read before the wait is not tracked. One that cannot be read during
/// the wait counts as still cooling down for that poll. A poll whose terminal listing fails leaves the tracked run
/// count and the sleep inhibitor as they were.
pub fn wait_for_next_pass<N, S, F>(
    config: &DaemonConfig,
    launcher: &dyn HarnessLauncher,
    runtime_state: &dyn SwarmRuntimeState,
    inhibitor: &mut dyn SleepInhibitor,
    mut options: WaitOptions<N, S, F>,
) -> WakeReason
where
    N: FnMut() -> u64,
    S: FnMut(Duration) -> Slept,
    F: FnMut(&'static str, &Error),
{
    let initial_now = (options.now_epoch_secs)();
    let active_cooldowns = read_initial_cooldowns(config, runtime_state, initial_now, &mut options.on_step_failure);

    let mut tracked_active = options.initial_active_runs;
    let mut remaining = options.interval;
    while !remaining.is_zero() {
        if tracked_active == 0 && active_cooldowns.is_empty() {
            return match (options.sleep_fn)(remaining) {
                Slept::Through => WakeReason::IntervalElapsed,
                Slept::Interrupted => WakeReason::Interrupted,
            };
        }

        let step = next_step(remaining, options.poll_step);
        if (options.sleep_fn)(step) == Slept::Interrupted {
            return WakeReason::Interrupted;
        }
        remaining = remaining.saturating_sub(step);

        let polled = poll_terminals(launcher, inhibitor, config.keep_awake, &mut options.on_step_failure);
        match polled.map(|terminals| count_active_runs(&terminals)) {
            Some(current_active) if current_active < tracked_active => return WakeReason::SlotFreed,
            Some(current_active) => tracked_active = current_active,
            None => {}
        }

        if !active_cooldowns.is_empty() {
            let now = (options.now_epoch_secs)();
            if any_cooldown_expired(runtime_state, &active_cooldowns, now, &mut options.on_step_failure) {
                return WakeReason::CooldownExpired;
            }
        }
    }

    WakeReason::IntervalElapsed
}

/// Returns how long to sleep before the next check of a wait with `remaining` left. A zero `poll_step` sleeps it all.
fn next_step(remaining: Duration, poll_step: Duration) -> Duration {
    if poll_step.is_zero() { remaining } else { remaining.min(poll_step) }
}

/// Returns the configured harnesses cooling down at `now`, leaving out any whose cooldown cannot be read.
fn read_initial_cooldowns(
    config: &DaemonConfig,
    runtime_state: &dyn SwarmRuntimeState,
    now: u64,
    on_step_failure: &mut dyn FnMut(&'static str, &Error),
) -> BTreeSet<String> {
    config
        .harnesses
        .iter()
        .filter(|pool| is_cooling_down(runtime_state, &pool.name, now, on_step_failure).unwrap_or(false))
        .map(|pool| pool.name.clone())
        .collect()
}

/// Checks whether any tracked cooldown has ended, counting a harness whose cooldown cannot be read as cooling down.
fn any_cooldown_expired(
    runtime_state: &dyn SwarmRuntimeState,
    cooldowns: &BTreeSet<String>,
    now: u64,
    on_step_failure: &mut dyn FnMut(&'static str, &Error),
) -> bool {
    cooldowns.iter().any(|harness| is_cooling_down(runtime_state, harness, now, on_step_failure) == Some(false))
}

/// Reads one harness cooldown, reporting a failed read and returning `None` for it.
fn is_cooling_down(
    runtime_state: &dyn SwarmRuntimeState,
    harness: &str,
    now: u64,
    on_step_failure: &mut dyn FnMut(&'static str, &Error),
) -> Option<bool> {
    runtime_state.is_harness_in_cooldown(harness, now).map_err(|err| on_step_failure(READ_COOLDOWN_STEP, &err)).ok()
}

/// Lists the live terminals and updates the sleep inhibitor to the runs active in them, returning `None` when they cannot
/// be listed.
fn poll_terminals(
    launcher: &dyn HarnessLauncher,
    inhibitor: &mut dyn SleepInhibitor,
    keep_awake: KeepAwake,
    on_step_failure: &mut dyn FnMut(&'static str, &Error),
) -> Option<Vec<TerminalInfo>> {
    let terminals = launcher.list_terminals().map_err(|err| on_step_failure(LIST_TERMINALS_STEP, &err)).ok()?;
    if let Err(err) = update_sleep_inhibitor(inhibitor, keep_awake, count_active_runs(&terminals)) {
        on_step_failure(HOLD_INHIBITOR_STEP, &err);
    }
    Some(terminals)
}

/// Holds the sleep inhibitor for `keep_awake` while `active_runs > 0`, and releases it once no run remains active or
/// `keep_awake` is [`KeepAwake::Off`].
///
/// # Errors
///
/// Returns an error if acquiring or releasing the OS sleep inhibitor fails.
pub fn update_sleep_inhibitor(
    inhibitor: &mut dyn SleepInhibitor,
    keep_awake: KeepAwake,
    active_runs: usize,
) -> Result<()> {
    if active_runs > 0 && keep_awake != KeepAwake::Off {
        inhibitor.acquire(keep_awake, "Active egregore agent runs in progress")
    } else {
        inhibitor.release()
    }
}
