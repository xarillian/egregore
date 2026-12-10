//! Multi-project daemon pass: central resource mirrors read once into an immutable snapshot and diff, pure
//! reconcilers emit idempotent intents, and an executor applies primitive effects with per-project fault isolation.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use egregore_domain::config::{ProjectConfig, SpecDestination};
use egregore_domain::daemon::comment_handover::AgentMarker;
use egregore_domain::daemon::reconciler::{DEFAULT_RECONCILERS, Reconciler, forecast_dispatch};
use egregore_domain::daemon::slots::Slots;
use egregore_domain::daemon::world::{
    HARNESS_LABEL, Observed, PassOverlay, ProjectWorld, ResourceSet, WorldView, is_busy_status,
};
use egregore_domain::daemon::{DaemonConfig, DispatchPlan, QueuedIssue, Stage, WaitingIssue};
use egregore_domain::daemon_log::{DaemonEvent, PassTally};
use egregore_domain::environment::AgentEnvironment;
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{
    ClassifierBackend, CodeForge, DaemonLog, DecisionReplyReader, HarnessLauncher, HeldMessage, IssueId, IssueTracker,
    LedgerStore, NamedTab, RepoId, SleepInhibitor, TerminalInfo, WorktreeManager,
};

use crate::demiurge::{
    DEMIURGE_REPORT_INSTRUCTION, ensure_demiurge_running, poll_decision_replies, prompt_demiurge_watch,
};
use crate::digest::{DigestDelivery, send_due_digest};
use crate::spec_folder::SpecFile;
use crate::status::ProjectOutlook;

mod executor;
mod failed_runs;
pub mod mirror;
mod observations;
mod verdict_handover;

pub use mirror::{ReadPolicy, observe_world};

/// Managed repository handle passed into [`run_pass`].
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
    pub reply_reader: Option<&'a dyn DecisionReplyReader>,
}

impl Default for PassContext<'_> {
    fn default() -> Self {
        Self { reconcilers: &DEFAULT_RECONCILERS, policy: ReadPolicy::Strict, daemon_cwd: None, reply_reader: None }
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

/// Executes one daemon pass across `projects` with explicit reconciler, demiurge working directory, and reply reader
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
    let demiurge_environment = demiurge_environment(daemon_cwd, projects);
    ensure_demiurge_running(
        config,
        deps,
        &observed.snapshot.terminals,
        (daemon_cwd, &demiurge_environment),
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
    let demiurge = start_view.active_demiurge();
    if let Some(reader) = context.reply_reader {
        let demiurge_addr = demiurge.map(|t| t.address.as_str());
        poll_decision_replies(projects, deps, reader, now_epoch_secs, demiurge_addr)?;
    }
    prompt_demiurge_watch(config, deps, demiurge, now_epoch_secs, &mut initial_overlay)?;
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
    summary.active_runs = view.active_terminals().filter(|t| view.holds_slot(t)).count();
    Ok(summary)
}

/// Replaces each polled project's held messages in the ledger, an empty list included, so `egregore status` stops
/// showing a message once it goes out.
/// Returns the environment the manifest of the project holding `daemon_cwd` gives the demiurge, comparing resolved
/// paths so a project listed through a symlink still holds it.
fn demiurge_environment(daemon_cwd: &Path, projects: &[ProjectHandle<'_>]) -> AgentEnvironment {
    let resolved = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let roots: Vec<PathBuf> = projects.iter().map(|project| resolved(&project.path)).collect();
    AgentEnvironment::for_demiurge(
        &resolved(daemon_cwd),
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
        let replaced = deps.ledger.replace_held_messages(&project.repo.to_string(), &held, now_epoch_secs);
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

/// Returns the local hour (`0..24`) in `America/Regina` (UTC-6) for `epoch_secs`.
#[must_use]
pub fn regina_hour(epoch_secs: u64) -> u8 {
    u8::try_from((epoch_secs.saturating_sub(6 * 3600) / 3600) % 24).unwrap_or(0)
}

/// Clock, sleep, digest, stop-condition, and stderr hooks for [`run_loop`].
pub struct LoopOptions<N, S, D, C, W> {
    pub interval: Duration,
    pub poll_step: Duration,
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

/// Executes a single strict daemon pass with explicit demiurge/reply context, updates the sleep inhibitor, and sends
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
/// Survives pass, sleep inhibitor, digest, daemon log, and inter-pass wait errors by logging each failure (falling back
/// to `options.stderr` when the log fails) and sleeping until the next interval.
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
    run_loop_with_context(config, projects, deps, inhibitor, options, &PassContext::default());
}

/// Runs continuous best-effort daemon passes with explicit demiurge/reply context until `options.keep_running` returns
/// `false`.
pub fn run_loop_with_context<N, S, D, C, W>(
    config: &DaemonConfig,
    projects: &[ProjectHandle<'_>],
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
    loop {
        let started_at = (options.now_epoch_secs)();
        let hour = regina_hour(started_at);
        let pass_log = PassLog::new(deps.log);
        let pass_deps = DaemonDeps { log: &pass_log, ..*deps };
        let loop_context = PassContext { policy: ReadPolicy::BestEffort, ..*context };
        let pass_result = run_pass_with_context(config, projects, &pass_deps, hour, started_at, &loop_context);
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

        let mut slept = Duration::ZERO;
        let wait = wait_for_next_pass(
            config,
            deps.launcher,
            deps.ledger,
            inhibitor,
            WaitOptions {
                initial_active_runs,
                interval: options.interval,
                poll_step: options.poll_step,
                now_epoch_secs: &mut options.now_epoch_secs,
                sleep_fn: |duration| {
                    slept = slept.saturating_add(duration);
                    (options.sleep_fn)(duration);
                },
            },
        );
        if let Err(err) = wait {
            log_loop_failure(deps.log, &mut options.stderr, "wait for next pass", &err);
            let remaining = options.interval.saturating_sub(slept);
            if !remaining.is_zero() {
                (options.sleep_fn)(remaining);
            }
        }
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

/// Timing and clock/sleep hooks for [`wait_for_next_pass`].
pub struct WaitOptions<N, S> {
    pub initial_active_runs: usize,
    pub interval: Duration,
    pub poll_step: Duration,
    pub now_epoch_secs: N,
    pub sleep_fn: S,
}

impl<N, S> fmt::Debug for WaitOptions<N, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WaitOptions")
            .field("initial_active_runs", &self.initial_active_runs)
            .field("interval", &self.interval)
            .field("poll_step", &self.poll_step)
            .finish_non_exhaustive()
    }
}

/// Waits up to `options.interval`, waking early when a running slot frees up or a harness cooldown expires.
///
/// # Errors
///
/// Returns an error if querying terminals, ledger cooldowns, or OS sleep inhibition fails.
pub fn wait_for_next_pass<N, S>(
    config: &DaemonConfig,
    launcher: &dyn HarnessLauncher,
    ledger: &dyn LedgerStore,
    inhibitor: &mut dyn SleepInhibitor,
    mut options: WaitOptions<N, S>,
) -> Result<WakeReason>
where
    N: FnMut() -> u64,
    S: FnMut(Duration),
{
    let initial_now = (options.now_epoch_secs)();
    let mut active_cooldowns = BTreeSet::new();
    for pool in &config.harnesses {
        if ledger.is_harness_in_cooldown(&pool.name, initial_now)? {
            active_cooldowns.insert(pool.name.clone());
        }
    }

    let mut tracked_active = options.initial_active_runs;
    let mut remaining = options.interval;
    while !remaining.is_zero() {
        if tracked_active == 0 && active_cooldowns.is_empty() {
            (options.sleep_fn)(remaining);
            return Ok(WakeReason::IntervalElapsed);
        }

        let step = if options.poll_step.is_zero() { remaining } else { remaining.min(options.poll_step) };
        (options.sleep_fn)(step);
        remaining = remaining.saturating_sub(step);

        let terminals = launcher.list_terminals()?;
        let current_active = count_active_runs(&terminals);
        update_sleep_inhibitor(inhibitor, current_active)?;
        if current_active < tracked_active {
            return Ok(WakeReason::SlotFreed);
        }
        tracked_active = current_active;

        if !active_cooldowns.is_empty() {
            let now = (options.now_epoch_secs)();
            for harness in &active_cooldowns {
                if !ledger.is_harness_in_cooldown(harness, now)? {
                    return Ok(WakeReason::CooldownExpired);
                }
            }
        }
    }

    Ok(WakeReason::IntervalElapsed)
}

/// Keeps OS sleep inhibited while `active_runs > 0` and releases it once zero runs remain active.
///
/// # Errors
///
/// Returns an error if acquiring or releasing the OS sleep inhibitor fails.
pub fn update_sleep_inhibitor(inhibitor: &mut dyn SleepInhibitor, active_runs: usize) -> Result<()> {
    if active_runs > 0 { inhibitor.acquire("Active egregore agent runs in progress") } else { inhibitor.release() }
}

/// Holds the `## Decisions` section shared by the kickoff and CI repair prompts, with `{{issue_arg}}` left for the caller.
pub(crate) const DECISIONS_PROMPT: &str = include_str!("decisions_prompt.md").trim_ascii_end();
const DAEMON_KICKOFF_PROMPT_TEMPLATE: &str = include_str!("daemon_kickoff_prompt.md");
const DAEMON_SPEC_PROMPT_TEMPLATE: &str = include_str!("daemon_spec_prompt.md");

/// Issue and checkout an issue agent's kickoff prompt names.
struct IssueKickoff<'a> {
    issue: &'a QueuedIssue,
    description: &'a str,
    worktree: &'a Path,
    branch: &'a str,
    default_branch: &'a str,
    demiurge_live: bool,
    review_passes: Vec<String>,
    /// Where the project keeps its specs, and the main checkout its files sit under.
    spec_destination: &'a SpecDestination,
    checkout: &'a Path,
    /// The issue's spec as its file holds it, when the description carries none.
    spec_file: Option<SpecFile>,
}

impl IssueKickoff<'_> {
    fn implement_prompt(&self) -> String {
        let mut rendered = self.fill(DAEMON_KICKOFF_PROMPT_TEMPLATE);
        let mut extras = Vec::new();
        if let Some(SpecFile { path, text }) = &self.spec_file {
            extras.push(format!(
                "## Spec\n\nA spec agent wrote this as your pathway and saved it in `{}`. The issue's acceptance \
                 criteria still decide what done means.\n\n{text}",
                path.display()
            ));
        }
        if !self.review_passes.is_empty() {
            let list = self.review_passes.iter().map(|p| format!("- `{p}`")).collect::<Vec<_>>().join("\n");
            let base = self.default_branch;
            extras.push(format!(
                "## Review passes\n\nBefore you open the pull request, run these review passes in order on the whole \
                 change your branch makes against `{base}`, and fix what each one finds:\n{list}\n\nRerun the \
                 project's verification after those fixes, then open the pull request."
            ));
        }
        if self.demiurge_live {
            extras.push(format!("## Reporting\n\n{DEMIURGE_REPORT_INSTRUCTION}"));
        }
        if !extras.is_empty() {
            let section = extras.join("\n\n");
            if let Some((before, after)) = rendered.split_once("## Issue description") {
                rendered = format!("{}{section}\n\n## Issue description{after}", before);
            } else {
                rendered.push_str("\n\n");
                rendered.push_str(&section);
            }
        }
        rendered
    }

    fn spec_prompt(&self) -> String {
        let mut rendered = self.fill(DAEMON_SPEC_PROMPT_TEMPLATE);
        if self.demiurge_live {
            let section = format!("## Reporting\n\n{DEMIURGE_REPORT_INSTRUCTION}");
            if let Some((before, after)) = rendered.split_once("## Issue description") {
                rendered = format!("{}{section}\n\n## Issue description{after}", before);
            } else {
                rendered.push_str("\n\n");
                rendered.push_str(&section);
            }
        }
        rendered
    }

    /// Tells the spec agent where `egregore spec submit` puts the spec.
    fn spec_landing(&self) -> String {
        let section = "a collapsed section at the bottom of the issue description";
        let folder =
            |dir: &Path| format!("a Markdown file in `{}`, which stays uncommitted", self.checkout.join(dir).display());
        match self.spec_destination {
            SpecDestination::Issue => format!("It puts the spec in {section}."),
            SpecDestination::File { dir } => {
                format!("It puts the spec in {} and leaves the issue description as it is.", folder(dir))
            }
            SpecDestination::Both { dir } => format!("It puts the spec in {section} and in {}.", folder(dir)),
        }
    }

    /// Fills the description in last, so placeholder-like text a maintainer wrote in it stays as written.
    fn fill(&self, template: &str) -> String {
        let issue_id = self.issue.issue_id.to_string();
        template
            .replace("{{spec_landing}}", &self.spec_landing())
            .replace("{{decisions}}", DECISIONS_PROMPT)
            .replace("{{agent_marker}}", &AgentMarker::for_issue(&self.issue.issue_id).to_string())
            .replace("{{issue_id}}", &issue_id)
            .replace("{{issue_arg}}", issue_id.trim_start_matches('#'))
            .replace("{{repo}}", &self.issue.repo.to_string())
            .replace("{{worktree}}", &self.worktree.display().to_string())
            .replace("{{branch}}", self.branch)
            .replace("{{default_branch}}", self.default_branch)
            .replace("{{title}}", &self.issue.title)
            .replace("{{description}}", self.description.trim())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use egregore_domain::config::SpecDestination;
    use egregore_domain::daemon::{QueuedIssue, Stage};
    use egregore_domain::labels::Priority;
    use egregore_domain::ports::{IssueId, RepoId};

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
            demiurge_live: false,
            review_passes: Vec::new(),
            spec_destination: &SpecDestination::Issue,
            checkout: Path::new("/work/acme"),
            spec_file: None,
        }
    }

    #[test]
    fn kickoff_prompt_opens_the_pull_request_without_waiting_on_lints() {
        let issue = issue();

        let prompt = kickoff(&issue, "").implement_prompt();

        assert!(
            prompt.contains("once the project's verification passes. Lints do not block pull request creation."),
            "{prompt}"
        );
        assert!(prompt.contains("`egregore lint --base origin/trunk`"), "{prompt}");
        assert!(prompt.contains("review triage in CI judges the lints"), "{prompt}");
        assert!(!prompt.contains("until every lint passes"), "{prompt}");
        assert!(
            prompt.contains("End every comment you post on the forge with `<!-- egregore:agent issue-12 -->`."),
            "{prompt}"
        );
        assert!(!prompt.contains("{{"), "{prompt}");
    }

    #[test]
    fn the_implementing_agent_checks_the_default_branch_first_and_resolves_an_already_solved_issue() {
        let issue = issue();

        let prompt = kickoff(&issue, "Add a flag.").implement_prompt();

        let check = prompt.find("## Before you change anything").expect("check section");
        let implement = prompt.find("Follow `implementation-flow`").expect("implementation steps");
        assert!(check < implement, "the check comes before implementing: {prompt}");
        assert!(prompt.contains("Run `git fetch origin trunk` and read `origin/trunk`."), "{prompt}");
        assert!(prompt.contains("A criterion that holds only in part is not met."), "{prompt}");
        assert!(
            prompt
                .contains("lists each acceptance criterion with the commit, pull request, file, or test that meets it"),
            "{prompt}"
        );
        assert!(prompt.contains("`egregore resolve 12 --file <path>`"), "{prompt}");
        assert!(!prompt.contains("{{"), "{prompt}");
    }

    #[test]
    fn kickoff_prompt_reserves_egregore_ask_for_functional_questions() {
        let issue = issue();

        let prompt = kickoff(&issue, "").implement_prompt();

        let decide = prompt
            .find("Decide implementation, tooling, and verification choices yourself")
            .expect("agent decides by default");
        let ask = prompt
            .find("`egregore ask 12 --question ... --why ... --option ... --option ... --recommendation ... --context ...` only when")
            .expect("ask syntax");
        assert!(decide < ask, "deciding comes before asking: {prompt}");
        assert!(prompt.contains("note non-obvious ones in the pull request description"), "{prompt}");
        assert!(prompt.contains("leave a genuine product or behavioral ambiguity"), "{prompt}");
        assert!(prompt.contains("would be surprised by what the software does"), "{prompt}");
        assert!(prompt.contains("Do not ask or message about it; review triage holds it"), "{prompt}");
        assert!(prompt.contains("Keep working on unrelated parts while waiting."), "{prompt}");
        assert!(!prompt.contains("ask about every decision"), "{prompt}");
        assert!(!prompt.contains("the moment a new decision comes up"), "{prompt}");
        assert!(!prompt.contains("{{"), "{prompt}");
    }

    #[test]
    fn the_implementing_agent_keeps_the_fingerprint_marker_that_egregore_open_writes() {
        let prompt = kickoff(&issue(), "").implement_prompt();

        assert!(
            prompt.contains(
                "`egregore open` ends the pull request body with an `egregore:fingerprint` marker. Keep it whenever \
                 you edit the body: without it, egregore stops sending you work on the pull request."
            ),
            "{prompt}"
        );
    }

    #[test]
    fn the_implementing_agent_leaves_its_pull_request_open_and_never_merges_it() {
        let issue = issue();

        let prompt = kickoff(&issue, "").implement_prompt();

        assert!(
            prompt.contains(
                "Leave the pull request open once you open it, whatever review triage decides. Never merge it."
            ),
            "{prompt}"
        );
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
                "Once the pull request is open, end your turn instead of watching CI or review triage. egregore \
                 messages you when CI fails, when review triage changes its verdict, and when someone comments."
            ),
            "{prompt}"
        );
    }

    #[test]
    fn kickoff_and_spec_prompts_carry_report_line_only_when_demiurge_is_live_and_include_review_passes() {
        let issue = issue();
        let mut live = kickoff(&issue, "Add flag.");
        live.demiurge_live = true;
        live.review_passes = vec!["/simplify".to_owned(), "/code-review xhigh".to_owned()];

        let impl_live = live.implement_prompt();
        assert!(impl_live.contains("hc send egregore-demiurge"), "{impl_live}");
        assert!(impl_live.contains("## Review passes"), "{impl_live}");

        let spec_live = live.spec_prompt();
        assert!(spec_live.contains("hc send egregore-demiurge"), "{spec_live}");

        let quiet = kickoff(&issue, "Add flag.");
        assert!(!quiet.implement_prompt().contains("hc send egregore-demiurge"));
        assert!(!quiet.implement_prompt().contains("## Review passes"));
        assert!(!quiet.spec_prompt().contains("hc send egregore-demiurge"));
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
            assert!(prompt.contains(SIZE_LIMITS_ARE_NOT_TARGETS), "{prompt}");
        }
    }

    const SIZE_LIMITS_ARE_NOT_TARGETS: &str = "Review triage size limits, `max_diff_lines` and the decision model's \
        context, are hold reasons for the maintainer, not targets. Never split, trim, compress, or restack a change to \
        fit them, and never propose doing so. A size hold means the maintainer reviews the change as it is, so leave \
        the pull request alone.";

    #[test]
    fn the_spec_agent_submits_its_spec_or_a_block_for_the_bare_issue_number() {
        let issue = issue();

        let prompt = kickoff(&issue, "Add a flag.").spec_prompt();

        assert!(prompt.starts_with("# Spec #12 (acme/factory)"), "{prompt}");
        assert!(prompt.contains("`egregore spec submit 12 --file <path>`"), "{prompt}");
        assert!(prompt.contains("`egregore spec submit 12 --blocked \"<reason>\"`"), "{prompt}");
        assert!(prompt.ends_with("## Issue description\n\nAdd a flag.\n"), "{prompt}");
    }
}
