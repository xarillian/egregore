//! Multi-project daemon pass: central resource mirrors read once into an immutable snapshot and diff, pure
//! reconcilers emit idempotent intents, and an executor applies primitive effects with per-project fault isolation.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use egregore_contracts::{Slept, is_aeon_terminal, is_known_status};

use egregore_factory_rules::aeon_pause::aeon_harness;
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::reconciler::{DEFAULT_RECONCILERS, Reconciler, forecast_dispatch};
use egregore_factory_rules::daemon::world::{
    HARNESS_LABEL, Observed, PassOverlay, ProjectWorld, ResourceSet, WorldView, is_busy_status,
};
use egregore_factory_rules::daemon::{DaemonConfig, DispatchPlan, Stage, WaitingIssue};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog, PassTally};
use egregore_factory_rules::environment::{AgentEnvironment, AgentsConfig};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    ClassifierBackend, CodeForge, HarnessLauncher, HeldMessage, IssueId, IssueTracker, LedgerStore, MirrorStore,
    NamedTab, RepoId, SleepInhibitor, SpecStore, SwarmRuntimeState, TerminalInfo, WorktreeManager,
};

use crate::aeon::{AeonSite, cool_down_limited_aeon, ensure_aeon_running, prompt_aeon_watch};
use crate::dependency_graph;
use crate::digest::{DigestDelivery, send_due_digest};
use crate::status::ProjectOutlook;

mod controller;
mod executor;
mod failed_runs;
mod launch_stop;
pub mod mirror;
mod observations;
mod roster;

pub use controller::{ControllerOptions, FactoryController};
pub use launch_stop::launch_stop;
use mirror::ObservedPass;
pub use mirror::{InMemoryMirrorStore, ReadPolicy, observe_world};
pub use roster::{ConnectProject, ManifestRoster, OwnedProject, ProjectRoster};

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

/// Runtime port implementations injected into [`run_pass`].
pub struct DaemonDeps<'a> {
    pub worktrees: &'a dyn WorktreeManager,
    pub launcher: &'a dyn HarnessLauncher,
    pub ledger: &'a dyn LedgerStore,
    pub runtime_state: &'a dyn SwarmRuntimeState,
    pub mirrors: &'a dyn MirrorStore,
    pub specs: &'a dyn SpecStore,
    pub log: &'a dyn DaemonLog,
    /// Judges the issues the daemon triages at pickup.
    pub decision_model: DecisionModel<'a>,
}

impl fmt::Debug for DaemonDeps<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DaemonDeps").finish_non_exhaustive()
    }
}

impl DaemonDeps<'_> {
    /// Hands back `result`, first logging a failure of `call` for `repo`.
    pub(crate) fn check<T>(&self, repo: Option<&RepoId>, call: &str, result: Result<T>) -> Result<T> {
        result.or_else(|error| {
            self.log.record(&DaemonEvent::CallFailed { repo, call, error: &error })?;
            Err(error)
        })
    }

    /// Hands back what `result` holds, or `None` after logging a failure of `call` for `repo`, for a read the pass
    /// can go on without.
    pub(crate) fn tolerate<T>(&self, repo: Option<&RepoId>, call: &str, result: Result<T>) -> Result<Option<T>> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(error) => {
                self.log.record(&DaemonEvent::CallFailed { repo, call, error: &error })?;
                Ok(None)
            }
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
    fn tally(&self) -> PassTally {
        PassTally {
            launched: self.launched.len(),
            repaired: self.repaired_prs.len(),
            cleaned: self.cleaned_worktrees.len(),
            paused: self.paused_repos.len(),
            rate_limited: self.rate_limited_harnesses.len(),
            active: self.active_runs,
        }
    }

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
    let repos: Vec<RepoId> = projects.iter().map(|project| project.repo.clone()).collect();
    deps.log.record(&DaemonEvent::PassStarted { projects: &repos })?;

    let observed = mirror::observe_world(
        config,
        projects,
        deps,
        ResourceSet::DAEMON_PASS,
        context.policy,
        current_hour,
        now_epoch_secs,
    )?;
    observations::log_observations(deps.log, &observed.diff)?;
    failed_runs::log_failed_triage_runs(deps, projects, &observed.snapshot)?;
    let mut summary = PassSummary::default();
    for project in &observed.snapshot.projects {
        if matches!(project.default_branch_failure, Observed::Fresh(Some(_))) {
            summary.paused_repos.push(project.repo.clone());
        }
    }
    let mut initial_overlay = PassOverlay::default();
    let fallback_cwd;
    let daemon_cwd = match context.daemon_cwd {
        Some(path) => path,
        None => {
            fallback_cwd = std::env::current_dir()?;
            &fallback_cwd
        }
    };
    let aeon_environment = aeon_environment(daemon_cwd, &config.agents, projects);
    ensure_aeon_running(
        config,
        deps,
        &observed.snapshot.terminals,
        AeonSite { cwd: daemon_cwd, environment: &aeon_environment, cli_help: context.cli_help.unwrap_or_default() },
        (current_hour, now_epoch_secs),
        &mut initial_overlay,
        context.policy,
    )?;
    let aeon = active_aeon(config, &observed, &initial_overlay);
    cool_down_limited_aeon(config, deps, aeon.as_ref(), now_epoch_secs, &mut initial_overlay)?;
    prompt_aeon_watch(config, deps, aeon.as_ref(), now_epoch_secs, &mut initial_overlay)?;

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
    mirror::commit_activity(deps, &observed.ledger, &overlay)?;
    log_untrusted_ready_markers(deps.log, &view)?;
    let forecast = forecast_dispatch(&view);
    summary.outlook = observed
        .snapshot
        .projects
        .iter()
        .flat_map(|project| ProjectOutlook::new(project, view.active_terminals(), &view, &forecast).summary())
        .collect();
    summary.waiting = forecast.waiting;
    log_waiting(deps.log, &summary.waiting)?;
    name_pending_tabs(deps, &observed.snapshot.terminals)?;
    if let Some(dir) = context.graph_dir {
        dependency_graph::refresh_graphs(projects, dir, context.graph_registry, deps.log)?;
    }
    summary.active_runs = view.active_terminals().filter(|t| view.holds_slot(t)).count();
    summary.unknown_states = UnknownAgentState::among(&observed.snapshot.terminals);
    Ok(summary)
}

/// Returns the live aeon terminal, counting one this pass launched.
fn active_aeon(config: &DaemonConfig, observed: &ObservedPass, overlay: &PassOverlay) -> Option<TerminalInfo> {
    let ObservedPass { snapshot, diff, ledger, .. } = observed;
    WorldView { config, snapshot, diff, ledger, overlay }.active_aeon().cloned()
}

/// Returns the environment the machine config and the manifest of the project holding `daemon_cwd` give the aeon,
/// comparing resolved paths so a project listed through a symlink still holds it.
fn aeon_environment(daemon_cwd: &Path, machine: &AgentsConfig, projects: &[ProjectHandle<'_>]) -> AgentEnvironment {
    let resolved = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let roots: Vec<PathBuf> = projects.iter().map(|project| resolved(&project.path)).collect();
    AgentEnvironment::for_aeon(
        &resolved(daemon_cwd),
        machine,
        projects.iter().zip(&roots).map(|(project, root)| (&project.repo, root.as_path(), &project.config.agents)),
    )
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

fn log_waiting(log: &dyn DaemonLog, waiting: &[WaitingIssue]) -> Result<()> {
    for WaitingIssue { issue, reason } in waiting {
        log.record(&DaemonEvent::IssueWaiting {
            repo: &issue.repo,
            issue_id: &issue.issue_id,
            title: &issue.title,
            reason,
        })?;
    }
    Ok(())
}

/// Names the Herdr tabs that earlier launches left unnamed, logging each tab it names.
fn name_pending_tabs(deps: &DaemonDeps<'_>, terminals: &[TerminalInfo]) -> Result<()> {
    // Log a failure and carry on, since a tab name is cosmetic and must never fail a pass or skip the digest.
    let named = deps.tolerate(None, "name Herdr tabs", deps.launcher.name_pending_tabs(terminals))?;
    for NamedTab { address, name } in named.iter().flatten() {
        deps.log.record(&DaemonEvent::TabNamed { address, name })?;
    }
    Ok(())
}

/// Returns the line that closes a pass with `outcome`, naming the next pass time in loop mode or `Stopping.` in
/// `--once`.
pub(crate) fn pass_closing(
    outcome: &Result<PassSummary>,
    took_secs: u64,
    next_pass_at: Option<u64>,
) -> DaemonEvent<'_> {
    match outcome {
        Ok(summary) => {
            DaemonEvent::PassFinished { tally: summary.tally(), took_secs, next_pass_at, outlook: &summary.outlook }
        }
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
    let outcome = (|| -> Result<PassSummary> {
        let summary = run_pass(config, projects, deps, hour, started_at, context)?;
        for unknown in &summary.unknown_states {
            deps.log.record(&unknown.event())?;
        }
        deps.check(None, "hold sleep inhibitor", update_sleep_inhibitor(inhibitor, summary.active_runs))?;
        deps.check(None, "send digest", send_due_digest(config, deps.ledger, hour, started_at, connect_digest))?;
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
    /// The operator paused or resumed polling during the wait.
    PollingChanged,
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
                Slept::Interrupted => WakeReason::PollingChanged,
            };
        }

        let step = next_step(remaining, options.poll_step);
        if (options.sleep_fn)(step) == Slept::Interrupted {
            return WakeReason::PollingChanged;
        }
        remaining = remaining.saturating_sub(step);

        match poll_active_runs(launcher, inhibitor, &mut options.on_step_failure) {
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

/// Counts active runs and updates the sleep inhibitor to match, returning `None` when the terminals cannot be listed.
fn poll_active_runs(
    launcher: &dyn HarnessLauncher,
    inhibitor: &mut dyn SleepInhibitor,
    on_step_failure: &mut dyn FnMut(&'static str, &Error),
) -> Option<usize> {
    let terminals = launcher.list_terminals().map_err(|err| on_step_failure(LIST_TERMINALS_STEP, &err)).ok()?;
    let active = count_active_runs(&terminals);
    if let Err(err) = update_sleep_inhibitor(inhibitor, active) {
        on_step_failure(HOLD_INHIBITOR_STEP, &err);
    }
    Some(active)
}

/// Keeps OS sleep inhibited while `active_runs > 0` and releases it once zero runs remain active.
///
/// # Errors
///
/// Returns an error if acquiring or releasing the OS sleep inhibitor fails.
pub fn update_sleep_inhibitor(inhibitor: &mut dyn SleepInhibitor, active_runs: usize) -> Result<()> {
    if active_runs > 0 { inhibitor.acquire("Active egregore agent runs in progress") } else { inhibitor.release() }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_paused_then_resumed_factory_logs_both_and_runs_one_pass() {
        use std::cell::{Cell, RefCell};
        use std::path::{Path, PathBuf};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        use egregore_contracts::Controller;

        use super::{ControllerOptions, DaemonDeps, FactoryController, PassContext};
        use egregore_factory_rules::config::{ProjectConfig, TrackerKind};
        use egregore_factory_rules::daemon::DaemonConfig;
        use egregore_factory_rules::daemon::effect::{AppliedEffect, EffectKey, EffectKind, RecordedEffect};
        use egregore_factory_rules::daemon_log::DaemonEvent;
        use egregore_factory_rules::daemon_log::DaemonLog;
        use egregore_factory_rules::error::Result;
        use egregore_factory_rules::fingerprint::Fingerprint;
        use egregore_factory_rules::ports::{
            ActivityMark, BranchUpdate, ClassifierOverrideStat, Cooldown, DaemonPollingState, DigestSnapshot,
            HarnessLauncher, HeldMessage, IssueId, LaunchOutcome, LedgerStore, MirrorStore, NamedTab, OverrideRecord,
            ProjectMirrorState, RepoId, Resolution, RunRecord, SleepInhibitor, SnagInput, SnagRecord, StackedBase,
            StatusVerdict, SwarmRuntimeState, TerminalInfo, TriageVerdictRecord, WorktreeManager,
        };

        // Setup
        #[derive(Default)]
        struct LoopLedger {
            state: Cell<Option<DaemonPollingState>>,
        }

        impl LoopLedger {
            fn new(initial: DaemonPollingState) -> Self {
                Self { state: Cell::new(Some(initial)) }
            }
        }

        impl LedgerStore for LoopLedger {
            fn daemon_polling_state(&self) -> Result<DaemonPollingState> {
                Ok(self.state.get().unwrap_or(DaemonPollingState::Polling))
            }
            fn set_daemon_polling_state(&self, state: DaemonPollingState, _: u64) -> Result<()> {
                self.state.set(Some(state));
                Ok(())
            }
            fn record_triage_verdict(&self, _: &TriageVerdictRecord) -> Result<()> {
                Ok(())
            }
            fn record_override(&self, _: &OverrideRecord) -> Result<()> {
                Ok(())
            }
            fn held_classifiers_for_sha(&self, _: &RepoId, _: u64, _: &str) -> Result<Option<Vec<String>>> {
                Ok(None)
            }
            fn classifier_override_stats(&self) -> Result<Vec<ClassifierOverrideStat>> {
                Ok(Vec::new())
            }
            fn record_run_start(&self, _: &RunRecord) -> Result<()> {
                Ok(())
            }
            fn record_fingerprint(&self, _: &RepoId, _: &IssueId, fp: &Fingerprint) -> Result<Fingerprint> {
                Ok(fp.clone())
            }
            fn fingerprints(&self, _: &RepoId, _: TrackerKind) -> Result<Vec<(IssueId, Fingerprint)>> {
                Ok(Vec::new())
            }
            fn ci_repair_attempts(&self, _: &RepoId, _: u64, _: &str) -> Result<u32> {
                Ok(0)
            }
            fn record_ci_repair_attempt(&self, _: &RepoId, _: u64, _: &str, _: &str, _: u64) -> Result<u32> {
                Ok(1)
            }
            fn handed_over_verdict(&self, _: &RepoId, _: u64, _: &str) -> Result<Option<StatusVerdict>> {
                Ok(None)
            }
            fn record_handed_over_verdict(&self, _: &RepoId, _: u64, _: &str, _: &StatusVerdict) -> Result<()> {
                Ok(())
            }
            fn record_resolution(&self, _: &Resolution) -> Result<()> {
                Ok(())
            }
            fn resolution_on_branch(&self, _: &RepoId, _: &str, _: TrackerKind) -> Result<Option<Resolution>> {
                Ok(None)
            }
            fn is_effect_applied(&self, _: &EffectKey) -> Result<bool> {
                Ok(false)
            }
            fn record_effect(&self, _: &EffectKey, _: u64) -> Result<()> {
                Ok(())
            }
            fn applied_effects(&self, _: EffectKind, _: &str) -> Result<Vec<AppliedEffect>> {
                Ok(Vec::new())
            }
            fn count_effects(&self, _: EffectKind, _: &str) -> Result<u64> {
                Ok(0)
            }
            fn record_branch_update(&self, _: &RepoId, _: &BranchUpdate) -> Result<()> {
                Ok(())
            }
            fn latest_branch_updates(&self, _: &RepoId) -> Result<Vec<BranchUpdate>> {
                Ok(Vec::new())
            }
            fn record_stacked_base(&self, _: &RepoId, _: u64, _: &str, _: u64) -> Result<()> {
                Ok(())
            }
            fn stacked_bases(&self, _: &RepoId) -> Result<Vec<StackedBase>> {
                Ok(Vec::new())
            }
            fn upsert_snag(&self, _: &str, _: &SnagInput) -> Result<SnagRecord> {
                Err(egregore_factory_rules::error::Error::Config("unused in test".to_owned()))
            }
            fn link_snag_issue(&self, _: &str, _: u64) -> Result<()> {
                Ok(())
            }
            fn list_recent_snags(&self, _: usize) -> Result<Vec<SnagRecord>> {
                Ok(Vec::new())
            }
            fn last_digest_cursor(&self) -> Result<Option<String>> {
                Ok(None)
            }
            fn record_digest_sent(&self, _: &str, _: &str) -> Result<()> {
                Ok(())
            }
            fn digest_snapshot(&self, _: Option<&str>) -> Result<DigestSnapshot> {
                Ok(DigestSnapshot::default())
            }
            fn effects_of_kind(&self, _: EffectKind) -> Result<Vec<RecordedEffect>> {
                Ok(Vec::new())
            }
        }

        struct NoopRuntime;
        impl SwarmRuntimeState for NoopRuntime {
            fn load_agent_activity(&self) -> Result<Vec<ActivityMark>> {
                Ok(Vec::new())
            }
            fn save_agent_activity(&self, _: &[ActivityMark]) -> Result<()> {
                Ok(())
            }
            fn replace_held_messages(&self, _: &RepoId, _: &[HeldMessage], _: u64) -> Result<()> {
                Ok(())
            }
            fn held_messages(&self, _: &RepoId) -> Result<Vec<(HeldMessage, u64)>> {
                Ok(Vec::new())
            }
            fn is_harness_in_cooldown(&self, _: &str, _: u64) -> Result<bool> {
                Ok(false)
            }
            fn set_harness_cooldown(&self, _: &str, _: u64) -> Result<()> {
                Ok(())
            }
            fn is_model_in_cooldown(&self, _: &str, _: &str, _: u64) -> Result<bool> {
                Ok(false)
            }
            fn set_model_cooldown(&self, _: &str, _: &str, _: u64) -> Result<()> {
                Ok(())
            }
            fn cooldowns(&self, _: u64) -> Result<Vec<Cooldown>> {
                Ok(Vec::new())
            }
            fn set_aeon_limit(&self, _: &str, _: u64) -> Result<()> {
                Ok(())
            }
            fn launch_stop(&self, _: u64) -> Result<Option<u64>> {
                Ok(None)
            }
            fn set_launch_stop(&self, _: Option<u64>) -> Result<()> {
                Ok(())
            }
        }

        impl MirrorStore for NoopRuntime {
            fn load_project_mirror(&self, _: &RepoId) -> Result<ProjectMirrorState> {
                Ok(ProjectMirrorState::default())
            }
            fn save_project_mirror(&self, _: &RepoId, _: &ProjectMirrorState) -> Result<()> {
                Ok(())
            }
            fn open_pull_request_on_branch(&self, _: &RepoId, _: &str) -> Result<Option<u64>> {
                Ok(None)
            }
        }

        struct NoopWorktrees;
        impl WorktreeManager for NoopWorktrees {
            fn list_managed(&self, _: &Path) -> Result<Vec<egregore_factory_rules::ports::Checkout>> {
                Ok(Vec::new())
            }
            fn list_checkouts(&self, _: &Path) -> Result<Vec<egregore_factory_rules::ports::Checkout>> {
                Ok(Vec::new())
            }
            fn open_or_reuse(&self, _: &Path, _: &str, _: &str, _: &str) -> Result<PathBuf> {
                Err(egregore_factory_rules::error::Error::Config("unused in test".to_owned()))
            }
            fn open_for_pull_request(&self, _: &Path, _: &str, _: &str) -> Result<PathBuf> {
                Err(egregore_factory_rules::error::Error::Config("unused in test".to_owned()))
            }
            fn write_fingerprint(&self, _: &Path, _: &Fingerprint) -> Result<()> {
                Ok(())
            }
            fn read_fingerprint(&self, _: &Path) -> Result<Option<Fingerprint>> {
                Ok(None)
            }
            fn is_dirty(&self, _: &Path) -> Result<bool> {
                Ok(false)
            }
            fn unpushed_commits(&self, _: &Path) -> Result<Vec<egregore_factory_rules::ports::CommitMessage>> {
                Ok(Vec::new())
            }
            fn has_commits_beyond(&self, _: &Path, _: &str) -> Result<bool> {
                Ok(false)
            }
            fn tear_down(&self, _: &Path, _: &[String]) -> Result<()> {
                Ok(())
            }
            fn remove_worktree(&self, _: &Path, _: &Path, _: &str) -> Result<()> {
                Ok(())
            }
            fn shared_target_dir(&self, repo_path: &Path) -> PathBuf {
                repo_path.to_path_buf()
            }
        }

        #[derive(Default)]
        struct CountingLauncher {
            list_calls: AtomicUsize,
        }
        impl HarnessLauncher for CountingLauncher {
            fn list_terminals(&self) -> Result<Vec<TerminalInfo>> {
                self.list_calls.fetch_add(1, Ordering::Relaxed);
                Ok(Vec::new())
            }
            fn launch(&self, _: &egregore_factory_rules::ports::AgentLaunchSpec) -> Result<LaunchOutcome> {
                Err(egregore_factory_rules::error::Error::Config("unused in test".to_owned()))
            }
            fn launch_aeon(&self, _: &egregore_factory_rules::ports::AeonLaunchSpec) -> Result<LaunchOutcome> {
                Err(egregore_factory_rules::error::Error::Config("unused in test".to_owned()))
            }
            fn send(&self, _: &str, _: &str) -> Result<()> {
                Ok(())
            }
            fn kill_and_remove(&self, _: &str) -> Result<()> {
                Ok(())
            }
            fn name_pending_tabs(&self, _: &[TerminalInfo]) -> Result<Vec<NamedTab>> {
                Ok(Vec::new())
            }
        }

        #[derive(Default)]
        struct CaptureLog {
            lines: RefCell<Vec<String>>,
        }
        impl DaemonLog for CaptureLog {
            fn record(&self, event: &DaemonEvent<'_>) -> Result<()> {
                self.lines.borrow_mut().push(event.describe(&|s| s.to_string()));
                Ok(())
            }
            fn local_time(&self, epoch_secs: u64) -> String {
                epoch_secs.to_string()
            }
            fn path(&self) -> Option<&Path> {
                None
            }
        }

        #[derive(Default)]
        struct NoopInhibitor;
        impl SleepInhibitor for NoopInhibitor {
            fn acquire(&mut self, _: &str) -> Result<()> {
                Ok(())
            }
            fn release(&mut self) -> Result<()> {
                Ok(())
            }
            fn is_active(&self) -> bool {
                false
            }
        }

        let cfg = DaemonConfig::parse("").expect("cfg");
        let ledger = LoopLedger::new(DaemonPollingState::Paused);
        let worktrees = NoopWorktrees;
        let launcher = CountingLauncher::default();
        let log = CaptureLog::default();
        let judge = |_: &ProjectConfig| Ok(None);
        struct TestSpecStore;
        impl egregore_factory_rules::ports::SpecStore for TestSpecStore {
            fn save_spec(
                &self,
                spec: &egregore_factory_rules::ports::NewStoredSpec,
            ) -> egregore_factory_rules::error::Result<egregore_factory_rules::ports::StoredSpec> {
                Ok(egregore_factory_rules::ports::StoredSpec {
                    id: "spec-1".to_owned(),
                    repo: spec.repo.clone(),
                    issue: spec.issue.clone(),
                    episode: spec.episode,
                    revision: 1,
                    commit_sha: spec.commit_sha.clone(),
                    author_id: spec.author_id.clone(),
                    body: spec.body.clone(),
                    created_at: spec.created_at,
                })
            }
            fn latest_spec(
                &self,
                _: &egregore_factory_rules::ports::RepoId,
                _: &egregore_factory_rules::ports::IssueId,
                _: Option<u64>,
            ) -> egregore_factory_rules::error::Result<Option<egregore_factory_rules::ports::StoredSpec>> {
                Ok(None)
            }
            fn spec_submitted(
                &self,
                _: &egregore_factory_rules::ports::RepoId,
                _: &egregore_factory_rules::ports::IssueId,
                _: u64,
            ) -> egregore_factory_rules::error::Result<bool> {
                Ok(false)
            }
            fn post_spec_draft(
                &self,
                _: &egregore_factory_rules::ports::StoredSpec,
                _: &str,
            ) -> egregore_factory_rules::error::Result<()> {
                Ok(())
            }
            fn record_spec_verdict(
                &self,
                _: &egregore_factory_rules::ports::RepoId,
                _: &egregore_factory_rules::ports::IssueId,
                _: u64,
                _: egregore_factory_rules::ports::SpecReviewOutcome,
                _: u64,
            ) -> egregore_factory_rules::error::Result<()> {
                Ok(())
            }
            fn spec_reviewed(
                &self,
                _: &egregore_factory_rules::ports::RepoId,
                _: &egregore_factory_rules::ports::IssueId,
                _: u64,
            ) -> egregore_factory_rules::error::Result<bool> {
                Ok(false)
            }
        }
        let specs = TestSpecStore;
        let runtime = NoopRuntime;
        let deps = DaemonDeps {
            worktrees: &worktrees,
            launcher: &launcher,
            ledger: &ledger,
            runtime_state: &runtime,
            mirrors: &runtime,
            specs: &specs,
            log: &log,
            decision_model: &judge,
        };
        let mut inhibitor = NoopInhibitor;

        let mut stderr = Vec::new();
        let mut projects: &[super::ProjectHandle<'_>] = &[];
        let context = PassContext::default();
        let options = ControllerOptions {
            interval: Duration::from_secs(60),
            poll_step: Duration::from_secs(5),
            now_epoch_secs: || 1_700_000_000,
            connect_digest: || None,
            stderr: &mut stderr,
        };
        let mut controller = FactoryController::new(&cfg, &mut projects, &deps, &context, options);

        // Execute
        controller.polling_changed(DaemonPollingState::Paused, &mut inhibitor);
        controller.polling_changed(DaemonPollingState::Polling, &mut inhibitor);
        controller.tick(&mut inhibitor);

        // Assert
        let lines = log.lines.borrow();
        let passes_started = lines.iter().filter(|l| l.starts_with("Pass started")).count();
        assert_eq!(passes_started, 1, "exactly one pass ran after unpausing: {lines:?}");
        assert_eq!(launcher.list_calls.load(Ordering::Relaxed), 1, "only the one active pass polled terminals");
        assert!(lines.iter().any(|l| l.contains("Daemon paused (not polling)")), "{lines:?}");
        assert!(lines.iter().any(|l| l == "Daemon polling resumed."), "{lines:?}");
    }
}
