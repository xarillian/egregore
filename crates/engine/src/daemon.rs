//! Multi-project daemon pass: central resource mirrors read once into an immutable snapshot and diff, pure
//! reconcilers emit idempotent intents, and an executor applies primitive effects with per-project fault isolation.

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use egregore_domain::config::ProjectConfig;
use egregore_domain::daemon::reconciler::{DEFAULT_RECONCILERS, Reconciler, forecast_dispatch};
use egregore_domain::daemon::world::{HARNESS_LABEL, Observed, PassOverlay, ResourceSet, WorldView, is_busy_status};
use egregore_domain::daemon::{DaemonConfig, DispatchPlan, IssueStage, QueuedIssue, WaitingIssue};
use egregore_domain::daemon_log::{DaemonEvent, PassTally};
use egregore_domain::error::Result;
use egregore_domain::ports::{
    CodeForge, DaemonLog, HarnessLauncher, IssueId, IssueTracker, LedgerStore, RepoId, SleepInhibitor, TerminalInfo,
    WorktreeManager,
};

mod executor;
pub mod mirror;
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

/// Runtime port implementations injected into [`run_pass`].
pub struct DaemonDeps<'a> {
    pub worktrees: &'a dyn WorktreeManager,
    pub launcher: &'a dyn HarnessLauncher,
    pub ledger: &'a dyn LedgerStore,
    pub log: &'a dyn DaemonLog,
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
    pub paused_repos: Vec<RepoId>,
    pub launched: Vec<DispatchPlan>,
    /// Ready issues not dispatched in this pass, paired with why each waits.
    pub waiting: Vec<WaitingIssue>,
    pub repaired_prs: Vec<u64>,
    pub rate_limited_harnesses: Vec<String>,
    pub active_runs: usize,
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
    let repos: Vec<RepoId> = projects.iter().map(|project| project.repo.clone()).collect();
    deps.log.record(&DaemonEvent::PassStarted { projects: &repos })?;

    let observed =
        mirror::observe_world(config, projects, deps, ResourceSet::DAEMON_PASS, policy, current_hour, now_epoch_secs)?;
    let mut summary = PassSummary::default();
    for project in &observed.snapshot.projects {
        if matches!(project.default_branch_failure, Observed::Fresh(Some(_))) {
            summary.paused_repos.push(project.repo.clone());
        }
    }
    let mut initial_overlay = PassOverlay::default();
    for (project, world) in projects.iter().zip(&observed.snapshot.projects) {
        if let (Observed::Fresh(open_prs), Observed::Fresh(checkouts)) = (&world.open_prs, &world.checkouts) {
            for address in verdict_handover::hand_over_review_verdicts(
                deps,
                project,
                open_prs,
                checkouts,
                &observed.snapshot.terminals,
            )? {
                initial_overlay.message_terminal(address);
            }
        }
    }

    let (overlay, skipped_repos) = executor::Executor { config, projects, deps, now_epoch_secs }.run(
        reconcilers,
        &observed.snapshot,
        &observed.diff,
        &observed.ledger,
        initial_overlay,
        &mut summary,
    )?;
    mirror::commit_mirror_state(deps, &observed.snapshot, &observed.previous, &skipped_repos)?;

    let view = WorldView {
        config,
        snapshot: &observed.snapshot,
        diff: &observed.diff,
        ledger: &observed.ledger,
        overlay: &overlay,
    };
    for project in &observed.snapshot.projects {
        if let Observed::Fresh(issues) = &project.issues {
            for issue in issues.iter().filter(|issue| issue.stage == IssueStage::Ready) {
                if let Some(marked_ready_by) = issue.untrusted_ready_marker() {
                    deps.log.record(&DaemonEvent::IssueSkipped {
                        repo: &issue.repo,
                        issue_id: &issue.issue_id,
                        marked_ready_by,
                    })?;
                }
            }
        }
    }
    summary.waiting = forecast_dispatch(&view).waiting;
    for WaitingIssue { issue, reason } in &summary.waiting {
        deps.log.record(&DaemonEvent::IssueWaiting {
            repo: &issue.repo,
            issue_id: &issue.issue_id,
            title: &issue.title,
            reason,
        })?;
    }
    summary.active_runs =
        view.active_terminals().filter(|t| t.labels.contains_key(HARNESS_LABEL) && view.is_terminal_busy(t)).count();
    Ok(summary)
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
    log.record(&DaemonEvent::PassFinished { tally: summary.tally(), took_secs, next_pass_at })
}

/// Hands back `result`, first logging a failure of `call` for `repo`, so the log names what stopped the daemon.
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
        sync_sleep_inhibition(inhibitor, current_active)?;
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
pub fn sync_sleep_inhibition(inhibitor: &mut dyn SleepInhibitor, active_runs: usize) -> Result<()> {
    if active_runs > 0 { inhibitor.acquire("Active egregore agent runs in progress") } else { inhibitor.release() }
}

const DAEMON_KICKOFF_PROMPT_TEMPLATE: &str = include_str!("daemon_kickoff_prompt.md");

fn format_kickoff_prompt(issue: &QueuedIssue, worktree: &Path, branch: &str, default_branch: &str) -> String {
    DAEMON_KICKOFF_PROMPT_TEMPLATE
        .replace("{{issue_id}}", &issue.issue_id.to_string())
        .replace("{{repo}}", &issue.repo.to_string())
        .replace("{{worktree}}", &worktree.display().to_string())
        .replace("{{branch}}", branch)
        .replace("{{default_branch}}", default_branch)
        .replace("{{title}}", &issue.title)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use egregore_domain::daemon::{IssueStage, QueuedIssue};
    use egregore_domain::labels::Priority;
    use egregore_domain::ports::{IssueId, RepoId};

    use super::format_kickoff_prompt;

    #[test]
    fn kickoff_prompt_opens_the_pull_request_without_waiting_on_lints() {
        let issue = QueuedIssue {
            repo: RepoId::parse("acme/factory").expect("slug"),
            issue_id: IssueId::GitHub(12),
            stage: IssueStage::Ready,
            title: "Add a flag".to_owned(),
            priority: Priority::Unset,
            issue_type: None,
            labels: Vec::new(),
            created_at: "2026-12-07T00:00:00Z".to_owned(),
            branch_hint: None,
            open_blockers: Vec::new(),
            marked_ready_by: None,
        };

        let prompt = format_kickoff_prompt(&issue, Path::new("/work/acme-12"), "egregore/12-flag", "trunk");

        assert!(
            prompt.contains("once the project's verification passes. Lints do not block pull request creation."),
            "{prompt}"
        );
        assert!(prompt.contains("`egregore lint --base origin/trunk`"), "{prompt}");
        assert!(prompt.contains("review triage in CI judges the lints"), "{prompt}");
        assert!(!prompt.contains("until every lint passes"), "{prompt}");
        assert!(!prompt.contains("{{"), "{prompt}");
    }
}
