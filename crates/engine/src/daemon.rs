//! Multi-project daemon pass. Each pass reads every project once into a snapshot, lets each watcher decide from it,
//! and has one executor carry out what they decide. Each action goes to the daemon log as it happens.

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use egregore_domain::config::ProjectConfig;
use egregore_domain::daemon::snapshot::{HARNESS_LABEL, is_busy_status};
use egregore_domain::daemon::watchers::{DEFAULT_WATCHERS, Watcher};
use egregore_domain::daemon::{DaemonConfig, DispatchPlan, QueuedIssue};
use egregore_domain::daemon_log::{DaemonEvent, PassTally};
use egregore_domain::error::Result;
use egregore_domain::labels::EgregoreLabel;
use egregore_domain::ports::{
    CodeForge, DaemonLog, HarnessLauncher, IssueTracker, LedgerStore, RepoId, SleepInhibitor, TerminalInfo,
    WorktreeManager,
};

mod executor;
mod snapshot;

const OUTBOX_PROMPT_TEMPLATE: &str = include_str!("outbox_prompt.md");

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
    fn check<T>(&self, repo: Option<&RepoId>, call: &str, result: Result<T>) -> Result<T> {
        log_failure(self.log, repo, call, result)
    }
}

/// Summary of actions taken during one daemon pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PassSummary {
    pub cleaned_worktrees: Vec<PathBuf>,
    pub paused_repos: Vec<RepoId>,
    pub launched: Vec<DispatchPlan>,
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

/// Executes one complete daemon pass across `projects` with the default watchers.
///
/// # Errors
///
/// Returns an error when the pass cannot read its snapshot or write the log, after logging which call failed.
pub fn run_pass(
    config: &DaemonConfig,
    projects: &[ProjectHandle<'_>],
    deps: &DaemonDeps<'_>,
    current_hour: u8,
    now_epoch_secs: u64,
) -> Result<PassSummary> {
    run_pass_with(config, projects, deps, &DEFAULT_WATCHERS, current_hour, now_epoch_secs)
}

/// Executes one daemon pass across `projects`: reads one snapshot, then runs `watchers` in order against it.
///
/// A watcher whose call fails for a project is logged and skipped for that project; the other watchers and projects
/// still run.
///
/// # Errors
///
/// Returns an error when the pass cannot read its snapshot or write the log, after logging which call failed.
pub fn run_pass_with(
    config: &DaemonConfig,
    projects: &[ProjectHandle<'_>],
    deps: &DaemonDeps<'_>,
    watchers: &[&dyn Watcher],
    current_hour: u8,
    now_epoch_secs: u64,
) -> Result<PassSummary> {
    let repos: Vec<RepoId> = projects.iter().map(|project| project.repo.clone()).collect();
    deps.log.record(&DaemonEvent::PassStarted { projects: &repos })?;

    let mut snapshot = snapshot::read(config, projects, deps, current_hour, now_epoch_secs)?;
    let mut summary = PassSummary::default();
    executor::Executor { config, projects, deps, now_epoch_secs }.run(watchers, &mut snapshot, &mut summary)?;

    summary.paused_repos = snapshot
        .projects
        .iter()
        .filter(|project| project.default_branch_failure.is_some())
        .map(|project| project.repo.clone())
        .collect();
    summary.active_runs = count_active_runs(&snapshot.terminals);
    Ok(summary)
}

/// Writes the line that closes a pass: what it did, how long it took, and the latest time the next pass starts.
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

/// Returns the instructions every agent prompt carries for reporting and asking for decisions on the pull request.
fn outbox_instructions() -> String {
    OUTBOX_PROMPT_TEMPLATE.replace("{{awaiting_decision_label}}", EgregoreLabel::AwaitingDecision.name())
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
        .replace("{{outbox}}", &outbox_instructions())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use egregore_domain::daemon::{IssueStage, QueuedIssue};
    use egregore_domain::labels::Priority;
    use egregore_domain::ports::{IssueId, RepoId};

    use super::format_kickoff_prompt;

    pub(super) const ASKS_ON_THE_PULL_REQUEST: &str = "When you need a decision from the maintainer, post it as one \
        comment on your pull request, or on the issue when you have no pull request: give the options and your \
        recommendation. Then add the `egregore:awaiting-decision` label to the issue and stop.";
    pub(super) const OWN_CHOICES_IN_THE_DESCRIPTION: &str =
        "Record the choices you made on your own in the pull request description.";

    fn queued_issue() -> QueuedIssue {
        QueuedIssue {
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
        }
    }

    #[test]
    fn kickoff_prompt_opens_the_pull_request_without_waiting_on_lints() {
        let prompt = format_kickoff_prompt(&queued_issue(), Path::new("/work/acme-12"), "egregore/12-flag", "trunk");

        assert!(prompt.contains("once the project's verification passes; the lints do not gate it"), "{prompt}");
        assert!(prompt.contains("`egregore lint --base origin/trunk`"), "{prompt}");
        assert!(prompt.contains("review triage in CI judges the lints"), "{prompt}");
        assert!(!prompt.contains("until every lint passes"), "{prompt}");
        assert!(!prompt.contains("{{"), "{prompt}");
    }

    #[test]
    fn kickoff_prompt_asks_for_decisions_on_the_pull_request_and_keeps_to_the_issue() {
        let prompt = format_kickoff_prompt(&queued_issue(), Path::new("/work/acme-12"), "egregore/12-flag", "trunk");

        assert!(prompt.contains(ASKS_ON_THE_PULL_REQUEST), "{prompt}");
        assert!(prompt.contains(OWN_CHOICES_IN_THE_DESCRIPTION), "{prompt}");
        assert!(prompt.contains("Change only what the issue calls for."), "{prompt}");
        assert!(prompt.contains("Leave files listed in `.agents/protected` alone unless the issue asks"), "{prompt}");
    }
}
