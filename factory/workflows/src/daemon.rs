//! Multi-project daemon pass: central resource mirrors read once into an immutable snapshot and diff, pure
//! reconcilers emit idempotent intents, and an executor applies primitive effects with per-project fault isolation.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::reconciler::{DEFAULT_RECONCILERS, Reconciler, forecast_dispatch};
use egregore_factory_rules::daemon::slots::Slots;
use egregore_factory_rules::daemon::world::{
    HARNESS_LABEL, Observed, PassOverlay, ProjectWorld, ResourceSet, WorldView, is_busy_status,
};
use egregore_factory_rules::daemon::{DaemonConfig, DispatchPlan, QueuedIssue, Stage, WaitingIssue};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog, PassTally};
use egregore_factory_rules::environment::{AgentEnvironment, AgentsConfig};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    ClassifierBackend, CodeForge, DaemonPollingState, HarnessLauncher, HeldMessage, IssueId, IssueTracker, LedgerStore,
    MirrorStore, NamedTab, RepoId, SleepInhibitor, SpecStore, SwarmRuntimeState, TerminalInfo, WorktreeManager,
};

use crate::aeon::{AeonSite, ensure_aeon_running, prompt_aeon_watch};
use crate::dependency_graph;
use crate::digest::{DigestDelivery, send_due_digest};
use crate::prompts::{AeonPresence, KickoffContext, assemble_kickoff_prompt, assemble_spec_prompt};
use crate::status::ProjectOutlook;

mod executor;
mod failed_runs;
pub mod mirror;
mod observations;
mod roster;
mod verdict_handover;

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
    pub(crate) fn check<T>(&self, repo: Option<&RepoId>, call: &str, result: Result<T>) -> Result<T> {
        log_failure(self.log, repo, call, result)
    }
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

    /// Counts the harness of each agent paused at a usage limit, in every pass it stays paused and its harness cools.
    fn note_paused_harnesses(&mut self, view: &WorldView<'_>) {
        let paused = view.active_terminals().filter(|terminal| terminal.activity.usage_limit.is_some());
        let harnesses = paused.filter_map(|terminal| terminal.labels.get(HARNESS_LABEL));
        for harness in harnesses.filter(|harness| view.is_harness_cooling(harness)) {
            self.note_rate_limited(harness);
        }
    }
}

/// Optional runtime context passed into [`run_pass_with_context`].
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

/// Executes one complete daemon scheduling and cleanup pass across `projects` using [`DEFAULT_RECONCILERS`].
///
/// # Errors
///
/// Returns an error on fatal mirror refresh, ledger, or log failures, after logging which call failed.
pub fn run_pass(
    config: &DaemonConfig,
    projects: &[ProjectHandle<'_>],
    deps: &DaemonDeps<'_>,
    current_hour: u8,
    now_epoch_secs: u64,
) -> Result<PassSummary> {
    run_pass_with(config, projects, deps, &DEFAULT_RECONCILERS, ReadPolicy::Strict, current_hour, now_epoch_secs)
}

/// Executes one daemon pass across `projects` using custom `reconcilers` and `policy`.
///
/// # Errors
///
/// Returns an error when mirror observation fails under [`ReadPolicy::Strict`], ledger reads or writes fail, or writing
/// the daemon log fails.
pub fn run_pass_with(
    config: &DaemonConfig,
    projects: &[ProjectHandle<'_>],
    deps: &DaemonDeps<'_>,
    reconcilers: &[&dyn Reconciler],
    policy: ReadPolicy,
    current_hour: u8,
    now_epoch_secs: u64,
) -> Result<PassSummary> {
    run_pass_with_context(
        config,
        projects,
        deps,
        current_hour,
        now_epoch_secs,
        &PassContext { reconcilers, policy, ..PassContext::default() },
    )
}

/// Executes one daemon pass across `projects` with explicit reconciler, aeon working directory, and reply reader
/// context.
///
/// # Errors
///
/// Returns an error when mirror observation fails under [`ReadPolicy::Strict`], ledger reads or writes fail, or writing
/// the daemon log fails.
pub fn run_pass_with_context(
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
    let mut handover_skipped = BTreeSet::new();
    let start_overlay = initial_overlay.clone();
    let start_view = WorldView {
        config,
        snapshot: &observed.snapshot,
        diff: &observed.diff,
        ledger: &observed.ledger,
        overlay: &start_overlay,
    };
    let aeon = start_view.active_aeon();
    prompt_aeon_watch(config, deps, aeon, now_epoch_secs, &mut initial_overlay)?;
    let mut slots = Slots::from_world(&start_view);
    for (project, world) in projects.iter().zip(&observed.snapshot.projects) {
        if let (Observed::Fresh(open_prs), Observed::Fresh(_)) = (&world.open_prs, &world.checkouts) {
            match verdict_handover::hand_over_review_verdicts(
                deps,
                project,
                open_prs,
                &start_view,
                &mut slots,
                context.policy,
            )? {
                verdict_handover::Handover::Done { messaged, held } => {
                    for address in messaged {
                        initial_overlay.message_terminal(address);
                    }
                    summary.held_messages.extend(held.into_iter().map(|message| (project.repo.clone(), message)));
                }
                verdict_handover::Handover::Skipped => {
                    handover_skipped.insert(project.repo.clone());
                }
            }
        }
    }

    let (overlay, mut skipped_repos) = executor::Executor { config, projects, deps, now_epoch_secs }.run(
        context.reconcilers,
        &observed.snapshot,
        &observed.diff,
        &observed.ledger,
        initial_overlay,
        &mut summary,
    )?;
    skipped_repos.extend(handover_skipped);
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
    for project in &observed.snapshot.projects {
        if let Observed::Fresh(issues) = &project.issues {
            for issue in issues
                .iter()
                .filter(|issue| issue.stage == Stage::Ready && !view.is_issue_reverted(&issue.repo, &issue.issue_id))
            {
                if let Some(marked_ready_by) = issue.untrusted_ready_marker(&project.maintainer) {
                    deps.log.record(&DaemonEvent::IssueSkipped {
                        repo: &issue.repo,
                        issue_id: &issue.issue_id,
                        marked_ready_by,
                    })?;
                }
            }
        }
    }
    let forecast = forecast_dispatch(&view);
    summary.outlook = observed
        .snapshot
        .projects
        .iter()
        .flat_map(|project| ProjectOutlook::new(project, view.active_terminals(), &view, &forecast).summary())
        .collect();
    summary.waiting = forecast.waiting;
    for WaitingIssue { issue, reason } in &summary.waiting {
        deps.log.record(&DaemonEvent::IssueWaiting {
            repo: &issue.repo,
            issue_id: &issue.issue_id,
            title: &issue.title,
            reason,
        })?;
    }
    name_pending_tabs(deps, &observed.snapshot.terminals)?;
    if let Some(dir) = context.graph_dir {
        dependency_graph::refresh_graphs(projects, dir, context.graph_registry, deps.log)?;
    }
    summary.active_runs = view.active_terminals().filter(|t| view.holds_slot(t)).count();
    Ok(summary)
}

/// Replaces each polled project's held messages in the ledger, an empty list included, so `egregore status` stops
/// showing a message once it goes out.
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
        let replaced = deps.runtime_state.replace_held_messages(&project.repo.to_string(), &held, now_epoch_secs);
        deps.check(Some(&project.repo), "record held messages", replaced)?;
    }
    Ok(())
}

/// Names the Herdr tabs that earlier launches left unnamed, logging each tab it names.
fn name_pending_tabs(deps: &DaemonDeps<'_>, terminals: &[TerminalInfo]) -> Result<()> {
    // Log a failure and carry on, since a tab name is cosmetic and must never fail a pass or skip the digest.
    match deps.launcher.name_pending_tabs(terminals) {
        Ok(named) => {
            for NamedTab { address, name } in &named {
                deps.log.record(&DaemonEvent::TabNamed { address, name })?;
            }
            Ok(())
        }
        Err(error) => deps.log.record(&DaemonEvent::CallFailed { repo: None, call: "name Herdr tabs", error: &error }),
    }
}

/// Writes the line that closes a pass, reporting its counts, duration, and the latest time the next pass starts.
///
/// # Errors
///
/// Returns an error if the log cannot be written.
pub fn record_pass_end(
    log: &dyn DaemonLog,
    summary: &PassSummary,
    took_secs: u64,
    next_pass_at: Option<u64>,
) -> Result<()> {
    log.record(&DaemonEvent::PassFinished {
        tally: summary.tally(),
        took_secs,
        next_pass_at,
        outlook: &summary.outlook,
    })
}

/// Writes the line that closes a failed pass, naming the next pass time in loop mode or `Stopping.` in `--once`.
///
/// # Errors
///
/// Returns an error if the log cannot be written.
pub fn record_pass_failure(log: &dyn DaemonLog, took_secs: u64, next_pass_at: Option<u64>) -> Result<()> {
    log.record(&DaemonEvent::PassFailed { took_secs, next_pass_at })
}

/// Hands back `result`, first logging a failure of `call` for `repo`.
///
/// # Errors
///
/// Returns the error `result` holds, or the log's own error if the failure cannot be written.
pub fn log_failure<T>(log: &dyn DaemonLog, repo: Option<&RepoId>, call: &str, result: Result<T>) -> Result<T> {
    result.or_else(|error| {
        log.record(&DaemonEvent::CallFailed { repo, call, error: &error })?;
        Err(error)
    })
}

pub use crate::time::regina_hour;

/// Clock, sleep, digest, stop-condition, and stderr hooks for [`run_loop`].
pub struct LoopOptions<N, S, D, C, W> {
    pub interval: Duration,
    pub poll_step: Duration,
    pub standby_step: Duration,
    pub now_epoch_secs: N,
    pub sleep_fn: S,
    pub connect_digest: D,
    pub keep_running: C,
    pub stderr: W,
}

impl<N, S, D, C, W> fmt::Debug for LoopOptions<N, S, D, C, W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoopOptions")
            .field("interval", &self.interval)
            .field("poll_step", &self.poll_step)
            .field("standby_step", &self.standby_step)
            .finish_non_exhaustive()
    }
}

/// Executes a single strict daemon pass, updates the sleep inhibitor, and sends a due digest.
///
/// # Errors
///
/// Returns an error on any pass, sleep inhibitor, digest, or daemon log failure after logging `PassFailed`.
pub fn run_once<N, D>(
    config: &DaemonConfig,
    projects: &[ProjectHandle<'_>],
    deps: &DaemonDeps<'_>,
    inhibitor: &mut dyn SleepInhibitor,
    now_epoch_secs: N,
    connect_digest: D,
) -> Result<PassSummary>
where
    N: FnMut() -> u64,
    D: FnOnce() -> Option<DigestDelivery>,
{
    run_once_with_context(config, projects, deps, inhibitor, now_epoch_secs, connect_digest, &PassContext::default())
}

/// Executes a single strict daemon pass with explicit aeon/reply context, updates the sleep inhibitor, and sends
/// a due digest.
///
/// # Errors
///
/// Returns an error on any pass, sleep inhibitor, digest, or daemon log failure after logging `PassFailed`.
pub fn run_once_with_context<N, D>(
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
        let summary = run_pass_with_context(config, projects, deps, hour, started_at, context)?;
        log_failure(deps.log, None, "hold sleep inhibitor", update_sleep_inhibitor(inhibitor, summary.active_runs))?;
        let digest = send_due_digest(config, deps.ledger, hour, started_at, connect_digest);
        log_failure(deps.log, None, "send digest", digest)?;
        Ok(summary)
    })();
    let finished_at = now_epoch_secs();
    let took_secs = finished_at.saturating_sub(started_at);
    match outcome {
        Ok(summary) => {
            record_pass_end(deps.log, &summary, took_secs, None)?;
            Ok(summary)
        }
        Err(err) => {
            // Preserve the primary failure if writing the closing PassFailed line also fails.
            drop(record_pass_failure(deps.log, took_secs, None));
            Err(err)
        }
    }
}

/// Runs continuous best-effort daemon passes until `options.keep_running` returns `false`.
///
/// Survives pass, sleep inhibitor, digest, and daemon log errors by logging each failure (falling back to
/// `options.stderr` when the log fails) and sleeping until the next interval. A failed step of the inter-pass wait is
/// logged the same way, and the wait goes on with its next step.
pub fn run_loop<N, S, D, C, W>(
    config: &DaemonConfig,
    projects: &[ProjectHandle<'_>],
    deps: &DaemonDeps<'_>,
    inhibitor: &mut dyn SleepInhibitor,
    options: LoopOptions<N, S, D, C, W>,
) where
    N: FnMut() -> u64,
    S: FnMut(Duration),
    D: FnMut() -> Option<DigestDelivery>,
    C: FnMut() -> bool,
    W: Write,
{
    run_loop_with_context(config, &mut { projects }, deps, inhibitor, options, &PassContext::default());
}

/// Runs continuous best-effort daemon passes with explicit aeon/reply context until `options.keep_running` returns
/// `false`, bringing `projects` up to date before each pass.
pub fn run_loop_with_context<N, S, D, C, W>(
    config: &DaemonConfig,
    projects: &mut dyn ProjectRoster,
    deps: &DaemonDeps<'_>,
    inhibitor: &mut dyn SleepInhibitor,
    mut options: LoopOptions<N, S, D, C, W>,
    context: &PassContext<'_>,
) where
    N: FnMut() -> u64,
    S: FnMut(Duration),
    D: FnMut() -> Option<DigestDelivery>,
    C: FnMut() -> bool,
    W: Write,
{
    let mut paused_logged = false;
    loop {
        match deps.ledger.daemon_polling_state() {
            Ok(DaemonPollingState::Paused) => {
                if let Err(err) = update_sleep_inhibitor(inhibitor, 0) {
                    log_loop_failure(deps.log, &mut options.stderr, "release sleep inhibitor", &err);
                }
                if !paused_logged {
                    record_or_stderr(deps.log, &mut options.stderr, &DaemonEvent::DaemonPaused);
                    paused_logged = true;
                }
                if !(options.keep_running)() {
                    break;
                }
                (options.sleep_fn)(options.standby_step);
                continue;
            }
            Ok(DaemonPollingState::Polling) => {
                if paused_logged {
                    record_or_stderr(deps.log, &mut options.stderr, &DaemonEvent::DaemonResumed);
                    paused_logged = false;
                }
            }
            Err(err) => {
                log_loop_failure(deps.log, &mut options.stderr, "read daemon polling state", &err);
                if !(options.keep_running)() {
                    break;
                }
                (options.sleep_fn)(options.standby_step);
                continue;
            }
        }
        projects.reload(&mut |event| record_or_stderr(deps.log, &mut options.stderr, event));
        let handles = projects.handles();
        let started_at = (options.now_epoch_secs)();
        let hour = regina_hour(started_at);
        let pass_log = PassLog::new(deps.log);
        let pass_deps = DaemonDeps { log: &pass_log, ..*deps };
        let loop_context = PassContext { policy: ReadPolicy::BestEffort, ..*context };
        let pass_result = run_pass_with_context(config, &handles, &pass_deps, hour, started_at, &loop_context);
        let initial_active_runs = match pass_result {
            Ok(summary) => {
                if let Err(err) = update_sleep_inhibitor(inhibitor, summary.active_runs) {
                    log_loop_failure(deps.log, &mut options.stderr, "hold sleep inhibitor", &err);
                }
                if let Err(err) = send_due_digest(config, deps.ledger, hour, started_at, &mut options.connect_digest) {
                    log_loop_failure(deps.log, &mut options.stderr, "send digest", &err);
                }
                let finished_at = (options.now_epoch_secs)();
                let next_pass_at = finished_at.saturating_add(options.interval.as_secs());
                record_or_stderr(
                    deps.log,
                    &mut options.stderr,
                    &DaemonEvent::PassFinished {
                        tally: summary.tally(),
                        took_secs: finished_at.saturating_sub(started_at),
                        next_pass_at: Some(next_pass_at),
                        outlook: &summary.outlook,
                    },
                );
                summary.active_runs
            }
            Err(pass_err) => {
                if pass_log.write_failed.load(Ordering::Relaxed) {
                    // The daemon log itself failed, so stderr is the only remaining channel.
                    drop(writeln!(options.stderr, "Daemon log write failed: {pass_err}"));
                } else if !pass_log.call_failed_logged.load(Ordering::Relaxed) {
                    log_loop_failure(deps.log, &mut options.stderr, "run pass", &pass_err);
                }
                let active_runs = if pass_log.list_terminals_failed.load(Ordering::Relaxed) {
                    0
                } else {
                    reconcile_inhibitor_after_failure(deps, inhibitor, &mut options.stderr)
                };
                let finished_at = (options.now_epoch_secs)();
                let next_pass_at = finished_at.saturating_add(options.interval.as_secs());
                record_or_stderr(
                    deps.log,
                    &mut options.stderr,
                    &DaemonEvent::PassFailed {
                        took_secs: finished_at.saturating_sub(started_at),
                        next_pass_at: Some(next_pass_at),
                    },
                );
                active_runs
            }
        };

        if !(options.keep_running)() {
            break;
        }

        wait_for_next_pass(
            config,
            deps.launcher,
            deps.runtime_state,
            inhibitor,
            WaitOptions {
                initial_active_runs,
                interval: options.interval,
                poll_step: options.poll_step,
                now_epoch_secs: &mut options.now_epoch_secs,
                sleep_fn: &mut options.sleep_fn,
                on_step_failure: |call, err: &Error| log_loop_failure(deps.log, &mut options.stderr, call, err),
            },
        );
    }
}

struct PassLog<'a> {
    inner: &'a dyn DaemonLog,
    call_failed_logged: AtomicBool,
    list_terminals_failed: AtomicBool,
    write_failed: AtomicBool,
}

impl<'a> PassLog<'a> {
    fn new(inner: &'a dyn DaemonLog) -> Self {
        Self {
            inner,
            call_failed_logged: AtomicBool::new(false),
            list_terminals_failed: AtomicBool::new(false),
            write_failed: AtomicBool::new(false),
        }
    }
}

impl DaemonLog for PassLog<'_> {
    fn record(&self, event: &DaemonEvent<'_>) -> Result<()> {
        if let DaemonEvent::CallFailed { repo: None, call: "list terminals", .. } = event {
            self.list_terminals_failed.store(true, Ordering::Relaxed);
        }
        if matches!(event, DaemonEvent::CallFailed { .. }) {
            self.call_failed_logged.store(true, Ordering::Relaxed);
        }
        let result = self.inner.record(event);
        if result.is_err() {
            self.write_failed.store(true, Ordering::Relaxed);
        }
        result
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        self.inner.local_time(epoch_secs)
    }

    fn path(&self) -> Option<&Path> {
        self.inner.path()
    }
}

fn reconcile_inhibitor_after_failure(
    deps: &DaemonDeps<'_>,
    inhibitor: &mut dyn SleepInhibitor,
    stderr: &mut dyn Write,
) -> usize {
    match deps.launcher.list_terminals() {
        Ok(terminals) => {
            let active = count_active_runs(&terminals);
            if let Err(err) = update_sleep_inhibitor(inhibitor, active) {
                log_loop_failure(deps.log, stderr, "hold sleep inhibitor", &err);
            }
            active
        }
        Err(err) => {
            log_loop_failure(deps.log, stderr, "list terminals", &err);
            0
        }
    }
}

fn log_loop_failure(log: &dyn DaemonLog, stderr: &mut dyn Write, call: &str, error: &Error) {
    record_or_stderr(log, stderr, &DaemonEvent::CallFailed { repo: None, call, error });
}

fn record_or_stderr(log: &dyn DaemonLog, stderr: &mut dyn Write, event: &DaemonEvent<'_>) {
    if let Err(err) = log.record(event) {
        drop(writeln!(stderr, "Daemon log write failed: {err}"));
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
    S: FnMut(Duration),
    F: FnMut(&'static str, &Error),
{
    let initial_now = (options.now_epoch_secs)();
    let active_cooldowns = read_initial_cooldowns(config, runtime_state, initial_now, &mut options.on_step_failure);

    let mut tracked_active = options.initial_active_runs;
    let mut remaining = options.interval;
    while !remaining.is_zero() {
        if tracked_active == 0 && active_cooldowns.is_empty() {
            (options.sleep_fn)(remaining);
            return WakeReason::IntervalElapsed;
        }

        let step = if options.poll_step.is_zero() { remaining } else { remaining.min(options.poll_step) };
        (options.sleep_fn)(step);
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

/// Issue and checkout an issue agent's kickoff prompt names.
struct IssueKickoff<'a> {
    issue: &'a QueuedIssue,
    description: &'a str,
    worktree: &'a Path,
    branch: &'a str,
    default_branch: &'a str,
    aeon_live: bool,
    review_passes: Vec<String>,
    /// Relative directory inside the worktree (retained for prompt context compatibility).
    spec_dir: &'a Path,
    /// The issue's latest spec stored in `egregore.db`: `(reference, body)`.
    spec_ref: Option<(String, String)>,
}

impl IssueKickoff<'_> {
    fn implement_prompt(&self) -> String {
        assemble_kickoff_prompt(&self.context())
    }

    fn spec_prompt(&self) -> String {
        assemble_spec_prompt(&self.context())
    }

    fn context(&self) -> KickoffContext<'_> {
        KickoffContext {
            repo: &self.issue.repo,
            issue_id: &self.issue.issue_id,
            title: &self.issue.title,
            description: self.description,
            worktree: self.worktree,
            branch: self.branch,
            default_branch: self.default_branch,
            aeon: if self.aeon_live { AeonPresence::Live } else { AeonPresence::Absent },
            review_passes: &self.review_passes,
            spec_dir: self.spec_dir,
            spec_ref: self.spec_ref.as_ref().map(|(r, b)| (r.as_str(), b.as_str())),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use egregore_factory_rules::config::DEFAULT_SPEC_DIR;
    use egregore_factory_rules::daemon::{QueuedIssue, Stage};
    use egregore_factory_rules::labels::Priority;
    use egregore_factory_rules::ports::{IssueId, RepoId};

    use super::IssueKickoff;

    fn issue() -> QueuedIssue {
        QueuedIssue {
            repo: RepoId::parse("acme/factory").expect("slug"),
            issue_id: IssueId::GitHub(12),
            stage: Stage::Ready,
            title: "Add a flag".to_owned(),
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

    fn kickoff<'a>(issue: &'a QueuedIssue, description: &'a str) -> IssueKickoff<'a> {
        IssueKickoff {
            issue,
            description,
            worktree: Path::new("/work/acme-12"),
            branch: "egregore/12-flag",
            default_branch: "trunk",
            aeon_live: false,
            review_passes: Vec::new(),
            spec_dir: Path::new(DEFAULT_SPEC_DIR),
            spec_ref: None,
        }
    }

    #[test]
    fn kickoff_prompt_opens_the_pull_request_without_waiting_on_lints() {
        let issue = issue();

        let prompt = kickoff(&issue, "").implement_prompt();

        assert!(
            prompt.contains(
                "Open a single pull request (a merge request on GitLab) closing #12 with `egregore pr open`."
            ),
            "{prompt}"
        );
        assert!(prompt.contains("`egregore lint --base origin/trunk`"), "{prompt}");
        assert!(prompt.contains("review triage in CI judges them"), "{prompt}");
        assert!(!prompt.contains("until every lint passes"), "{prompt}");
        assert!(
            prompt.contains("End every comment you post on the git forge with `<!-- egregore:agent issue-12 -->`."),
            "{prompt}"
        );
        assert!(!prompt.contains("{{"), "{prompt}");
    }

    #[test]
    fn the_implementing_agent_checks_the_default_branch_first_and_resolves_an_already_solved_issue() {
        let issue = issue();

        let prompt = kickoff(&issue, "Add a flag.").implement_prompt();

        let check = prompt.find("## Check whether the issue is already solved").expect("check section");
        let implement = prompt.find("Load and follow `implementation-flow`").expect("implementation steps");
        assert!(check < implement, "the check comes before implementing: {prompt}");
        assert!(prompt.contains("Run `git fetch origin trunk` and inspect `origin/trunk`"), "{prompt}");
        assert!(prompt.contains("A criterion that holds only in part is not met."), "{prompt}");
        assert!(prompt.contains("evidence that satisfies it"), "{prompt}");
        assert!(prompt.contains("`egregore issue resolve 12 --file <path>`"), "{prompt}");
        assert!(!prompt.contains("{{"), "{prompt}");
    }

    #[test]
    fn the_spec_prompt_asks_for_a_described_file_tree_as_a_starting_point() {
        // Setup
        let issue = issue();

        // Execute
        let prompt = kickoff(&issue, "Add a flag.").spec_prompt();

        // Assert
        assert!(
            prompt.contains(
                "A file tree holding the files the change touches and any related files you judge important to it."
            ),
            "{prompt}"
        );
        assert!(
            prompt.contains(
                "Give each file a line that says why it is there and names the functions, types, or tests involved."
            ),
            "{prompt}"
        );
        assert!(
            prompt.contains(
                "The tree is a starting point, and the implementing agent reads beyond it when the work needs it."
            ),
            "{prompt}"
        );
        assert!(!prompt.contains("the modules to change"), "{prompt}");
        assert!(!prompt.contains("{{"), "{prompt}");
    }

    #[test]
    fn the_implementing_agent_treats_the_spec_file_tree_as_a_starting_point() {
        // Setup
        let issue = issue();

        // Execute
        let prompt = kickoff(&issue, "Add a flag.").implement_prompt();

        // Assert
        assert!(
            prompt.contains("Treat its file tree as a starting point, and read beyond it when the work needs it."),
            "{prompt}"
        );
        assert!(prompt.contains("The issue's acceptance criteria remain the source of truth for done."), "{prompt}");
        assert!(!prompt.contains("{{"), "{prompt}");
    }

    #[test]
    fn the_implementing_agent_loads_commit_and_pr_skills_when_needed() {
        // Setup
        let issue = issue();

        // Execute
        let prompt = kickoff(&issue, "Add a flag.").implement_prompt();

        // Assert
        let flow = prompt.find("Load and follow `implementation-flow` at the start.").expect("flow at start");
        let commit = prompt.find("Load `commit-standards` before your first commit").expect("commit skill");
        let pr = prompt.find("load `pr-authoring` before you open the pull request.").expect("pr skill");
        assert!(flow < commit && commit < pr, "skills load in workflow order: {prompt}");
        assert!(
            !prompt.contains("Load and follow `implementation-flow`, `commit-standards`, and `pr-authoring`."),
            "{prompt}"
        );
        assert!(!prompt.contains("{{"), "{prompt}");
    }

    #[test]
    fn kickoff_prompt_reserves_egregore_ask_for_functional_questions() {
        let issue = issue();

        let prompt = kickoff(&issue, "").implement_prompt();

        let decide = prompt
            .find("Make implementation, tooling, and verification choices yourself")
            .expect("agent decides by default");
        let ask = prompt.find("To ask a blocking question, run `egregore board post").expect("ask syntax");
        assert!(decide < ask, "deciding comes before asking: {prompt}");
        assert!(prompt.contains("Decisions are local to this issue and do not carry over across issues."), "{prompt}");
        assert!(prompt.contains("rather than recording them in the ledger"), "{prompt}");
        assert!(prompt.contains("note non-obvious ones in the pull request description"), "{prompt}");
        assert!(prompt.contains("genuine product or behavioral ambiguity"), "{prompt}");
        assert!(prompt.contains("would be surprised by what the software does"), "{prompt}");
        assert!(prompt.contains("so review triage holds it for the maintainer"), "{prompt}");
        assert!(prompt.contains("Keep working on unrelated parts while waiting."), "{prompt}");
        assert!(!prompt.contains("ask about every decision"), "{prompt}");
        assert!(!prompt.contains("the moment a new decision comes up"), "{prompt}");
        assert!(!prompt.contains("{{"), "{prompt}");
    }

    #[test]
    fn the_implementing_agent_keeps_the_fingerprint_marker_that_egregore_open_writes() {
        let prompt = kickoff(&issue(), "").implement_prompt();

        assert!(
            prompt.contains("`egregore pr open` appends an `egregore:fingerprint` marker to the pull request body"),
            "{prompt}"
        );
    }

    #[test]
    fn the_implementing_agent_leaves_its_pull_request_open_and_never_merges_it() {
        let issue = issue();

        let prompt = kickoff(&issue, "").implement_prompt();

        assert!(prompt.contains("Leave the pull request open once created"), "{prompt}");
        let prompt_lowercase = prompt.to_lowercase();
        assert!(!prompt_lowercase.contains("may merge"), "{prompt}");
        assert!(!prompt_lowercase.contains("merge it yourself"), "{prompt}");
    }

    #[test]
    fn the_implementing_agent_ends_its_turn_once_its_pull_request_is_open_so_it_gives_up_its_slot() {
        let issue = issue();

        let prompt = kickoff(&issue, "").implement_prompt();

        assert!(
            prompt.contains(
                "end your turn immediately instead of watching CI or review triage. Egregore messages you when CI \
                 fails, review triage changes its verdict, or someone comments."
            ),
            "{prompt}"
        );
    }

    #[test]
    fn kickoff_and_spec_prompts_carry_report_line_only_when_aeon_is_live_and_include_review_passes() {
        let issue = issue();
        let mut live = kickoff(&issue, "Add flag.");
        live.aeon_live = true;
        live.review_passes = vec!["/simplify".to_owned(), "/code-review xhigh".to_owned()];

        let impl_live = live.implement_prompt();
        assert!(impl_live.contains("hc send aeon"), "{impl_live}");
        assert!(impl_live.contains("## Review passes"), "{impl_live}");

        let spec_live = live.spec_prompt();
        assert!(spec_live.contains("hc send aeon"), "{spec_live}");

        let quiet = kickoff(&issue, "Add flag.");
        assert!(!quiet.implement_prompt().contains("hc send aeon"));
        assert!(!quiet.implement_prompt().contains("## Review passes"));
        assert!(!quiet.spec_prompt().contains("hc send aeon"));
    }

    #[test]
    fn the_implementing_agent_runs_review_passes_before_it_opens_the_pull_request() {
        let issue = issue();
        let mut kickoff = kickoff(&issue, "Add flag.");
        kickoff.review_passes = vec!["/simplify".to_owned(), "/code-review xhigh".to_owned()];

        let prompt = kickoff.implement_prompt();

        let lead_in =
            prompt.find("Before you open the pull request, run these review passes in order").expect("lead-in");
        let simplify = prompt.find("- `/simplify`").expect("simplify pass");
        let code_review = prompt.find("- `/code-review xhigh`").expect("code-review pass");
        let reopen = prompt.find("then open the pull request.").expect("open after passes");
        assert!(lead_in < simplify && simplify < code_review && code_review < reopen, "{prompt}");
        assert!(prompt.contains("the whole change your branch makes against `trunk`"), "{prompt}");
        assert!(prompt.contains("and fix what each one finds"), "{prompt}");
        assert!(!prompt.contains("Once the pull request is open and CI is green"), "{prompt}");
    }

    #[test]
    fn the_implementing_agent_reads_the_issue_description_spec_section_included() {
        let issue = issue();
        let description =
            "# Description\n\nAdd a flag.\n\n<details><summary>Spec</summary>\n\n1. Edit {{title}}.\n</details>";

        let prompt = kickoff(&issue, description).implement_prompt();

        assert!(prompt.ends_with(&format!("## Issue description\n\n{description}\n")), "{prompt}");
        assert!(prompt.contains("1. Edit {{title}}."), "a description keeps its own braces: {prompt}");
    }

    #[test]
    fn kickoff_and_spec_prompts_treat_review_size_limits_as_hold_reasons_never_targets() {
        let issue = issue();
        let kickoff = kickoff(&issue, "Add a flag.");

        let prompts = [kickoff.implement_prompt(), kickoff.spec_prompt()];

        for prompt in prompts {
            assert!(
                prompt.contains("route the pull request to the maintainer")
                    || prompt.contains("hold reasons for the maintainer"),
                "{prompt}"
            );
            assert!(prompt.contains("Never split, trim, compress"), "{prompt}");
        }
    }

    #[test]
    fn the_spec_agent_submits_its_spec_or_a_block_for_the_bare_issue_number() {
        let issue = issue();

        let prompt = kickoff(&issue, "Add a flag.").spec_prompt();

        assert!(prompt.starts_with("# Spec #12 (acme/factory)"), "{prompt}");
        assert!(prompt.contains("`egregore spec submit 12 --file <path>`"), "{prompt}");
        assert!(prompt.contains("`egregore spec submit 12 --blocked \"<reason>\"`"), "{prompt}");
        assert!(prompt.ends_with("## Issue description\n\nAdd a flag.\n"), "{prompt}");
    }

    #[test]
    fn paused_daemon_loop_skips_passes_until_polling_resumes() {
        use std::cell::{Cell, RefCell};
        use std::collections::BTreeMap;
        use std::path::{Path, PathBuf};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        use super::{DaemonDeps, LoopOptions, run_loop};
        use egregore_factory_rules::config::{ProjectConfig, TrackerKind};
        use egregore_factory_rules::daemon::DaemonConfig;
        use egregore_factory_rules::daemon::effect::{AppliedEffect, EffectKey, RecordedEffect};
        use egregore_factory_rules::daemon_log::DaemonEvent;
        use egregore_factory_rules::daemon_log::DaemonLog;
        use egregore_factory_rules::error::Result;
        use egregore_factory_rules::fingerprint::Fingerprint;
        use egregore_factory_rules::ports::{
            ActivityMark, BranchUpdate, ClassifierOverrideStat, DaemonPollingState, DigestSnapshot, HarnessLauncher,
            HeldMessage, IssueId, LaunchOutcome, LedgerStore, MirrorStore, NamedTab, OverrideRecord,
            ProjectMirrorState, RepoId, Resolution, RunRecord, SleepInhibitor, SnagInput, SnagRecord, StackedBase,
            StatusVerdict, SwarmRuntimeState, TerminalInfo, TriageVerdictRecord, WorktreeManager,
        };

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
            fn held_classifiers_for_sha(&self, _: &str, _: u64, _: &str) -> Result<Option<String>> {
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
            fn ci_repair_attempts(&self, _: &str, _: u64, _: &str) -> Result<u32> {
                Ok(0)
            }
            fn record_ci_repair_attempt(&self, _: &str, _: u64, _: &str, _: &str, _: &str) -> Result<u32> {
                Ok(1)
            }
            fn handed_over_verdict(&self, _: &str, _: u64, _: &str) -> Result<Option<StatusVerdict>> {
                Ok(None)
            }
            fn record_handed_over_verdict(&self, _: &str, _: u64, _: &str, _: &StatusVerdict) -> Result<()> {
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
            fn applied_effects(&self, _: &str, _: &str) -> Result<Vec<AppliedEffect>> {
                Ok(Vec::new())
            }
            fn count_effects(&self, _: &str, _: &str) -> Result<u64> {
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
            fn effects_of_kind(&self, _: &str) -> Result<Vec<RecordedEffect>> {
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
            fn replace_held_messages(&self, _: &str, _: &[HeldMessage], _: u64) -> Result<()> {
                Ok(())
            }
            fn held_messages(&self, _: &str) -> Result<Vec<(HeldMessage, u64)>> {
                Ok(Vec::new())
            }
            fn is_harness_in_cooldown(&self, _: &str, _: u64) -> Result<bool> {
                Ok(false)
            }
            fn set_harness_cooldown(&self, _: &str, _: u64, _: &str) -> Result<()> {
                Ok(())
            }
            fn is_model_in_cooldown(&self, _: &str, _: &str, _: u64) -> Result<bool> {
                Ok(false)
            }
            fn set_model_cooldown(&self, _: &str, _: &str, _: u64, _: &str) -> Result<()> {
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

        // Sleep 1 (while paused) -> wake to Polling -> run 1 pass -> pause again -> stop.
        let sleeps = Cell::new(0usize);
        let mut stderr = Vec::new();
        let _unused = BTreeMap::<String, String>::new();
        run_loop(
            &cfg,
            &[],
            &deps,
            &mut inhibitor,
            LoopOptions {
                interval: Duration::from_secs(60),
                poll_step: Duration::from_secs(5),
                standby_step: Duration::from_secs(1),
                now_epoch_secs: || 1_700_000_000,
                sleep_fn: |_| {
                    let n = sleeps.get() + 1;
                    sleeps.set(n);
                    if n == 2 {
                        ledger.set_daemon_polling_state(DaemonPollingState::Polling, 1_700_000_001).expect("unpause");
                    }
                },
                connect_digest: || None,
                keep_running: || launcher.list_calls.load(Ordering::Relaxed) == 0,
                stderr: &mut stderr,
            },
        );

        let lines = log.lines.borrow();
        let passes_started = lines.iter().filter(|l| l.starts_with("Pass started")).count();
        assert_eq!(passes_started, 1, "exactly one pass ran after unpausing: {lines:?}");
        assert_eq!(launcher.list_calls.load(Ordering::Relaxed), 1, "only the one active pass polled terminals");
        assert!(lines.iter().any(|l| l.contains("Daemon paused (not polling)")), "{lines:?}");
        assert!(lines.iter().any(|l| l == "Daemon polling resumed."), "{lines:?}");
    }
}
