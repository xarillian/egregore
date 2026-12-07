//! Multi-project daemon pass executing worktree cleanup, CI repairs, and optimized dispatch. A red-branch pause stops
//! dispatch to a repository while its default branch CI is red.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use egregore_domain::config::ProjectConfig;
use egregore_domain::daemon::{
    ActiveHarnessState, CiRepairCandidate, DaemonConfig, DispatchPlan, QueuedIssue, select_ci_repairs,
    select_next_dispatch, select_repair_harness,
};
use egregore_domain::error::Result;
use egregore_domain::labels::EgregoreLabel;
use egregore_domain::ports::{
    AgentLaunchSpec, CodeForge, HarnessLauncher, IssueId, IssueTracker, LaunchOutcome, LedgerStore,
    PullRequestBranchState, RepoId, RunRecord, SleepInhibitor, TerminalInfo, WorktreeManager,
};

const CI_REPAIR_PROMPT_TEMPLATE: &str = include_str!("ci_repair_prompt.md");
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
}

impl fmt::Debug for DaemonDeps<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DaemonDeps").finish_non_exhaustive()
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

/// Executes one complete daemon scheduling and cleanup pass across `projects`.
///
/// # Errors
///
/// Returns an error on fatal git, forge, tracker, launcher, or ledger failures.
pub fn run_pass(
    config: &DaemonConfig,
    projects: &[ProjectHandle<'_>],
    deps: &DaemonDeps<'_>,
    current_hour: u8,
    now_epoch_secs: u64,
) -> Result<PassSummary> {
    let mut summary = PassSummary::default();
    let mut terminals = deps.launcher.list_terminals()?;

    for project in projects {
        cleanup_finished_worktrees(project, deps, &mut terminals, &mut summary)?;
    }

    let mut green_repos = BTreeSet::new();
    let mut queued_issues = Vec::new();
    for project in projects {
        if project.forge.default_branch_ci_green(&project.config.default_branch)? {
            green_repos.insert(project.repo.clone());
            let mut ready = project.tracker.list_ready_issues()?;
            // A tracker can serve several repositories, as a Linear team does, so the project that listed an issue owns it.
            for issue in &mut ready {
                issue.repo = project.repo.clone();
            }
            queued_issues.append(&mut ready);
        } else {
            summary.paused_repos.push(project.repo.clone());
        }
    }

    let mut active_repo_counts = count_active_by_repo(&terminals);
    let mut active_harnesses = build_harness_states(config, &terminals, deps.ledger, now_epoch_secs)?;
    dispatch_ci_repairs(
        config,
        projects,
        deps,
        &terminals,
        &mut active_harnesses,
        &mut active_repo_counts,
        current_hour,
        now_epoch_secs,
        &mut summary,
    )?;

    while let Some(plan) =
        select_next_dispatch(config, &active_harnesses, &active_repo_counts, &green_repos, &queued_issues, current_hour)
    {
        let Some(project) = projects.iter().find(|p| p.repo == plan.issue.repo) else {
            break;
        };

        let slug = plan.issue.issue_id.worktree_slug();
        let branch = plan.issue.branch_hint.clone().unwrap_or_else(|| format!("egregore/{slug}"));
        let worktree = deps.worktrees.open_or_reuse(&project.path, &project.config.default_branch, &slug, &branch)?;
        let cargo_target_dir = if project.config.worktree.shared_target_dir {
            Some(deps.worktrees.shared_target_dir(&project.path))
        } else {
            None
        };

        let prompt = format_kickoff_prompt(&plan.issue, &worktree, &branch, &project.config.default_branch);
        let spec = AgentLaunchSpec {
            name: slug,
            repo: plan.issue.repo.clone(),
            harness: plan.harness.clone(),
            model: plan.model.clone(),
            effort: plan.effort.clone(),
            issue_id: plan.issue.issue_id.clone(),
            worktree: worktree.clone(),
            branch: branch.clone(),
            prompt,
            cargo_target_dir,
        };

        match deps.launcher.launch(&spec)? {
            LaunchOutcome::Launched { .. } => {
                project.tracker.claim_issue(&plan.issue.issue_id)?;
                deps.ledger.record_run_start(&RunRecord {
                    repo: plan.issue.repo.to_string(),
                    issue_number: plan.issue.issue_id.telemetry_number(),
                    harness: plan.harness.clone(),
                    model: plan.model.clone(),
                    effort: plan.effort.clone(),
                    worktree: worktree.display().to_string(),
                    branch,
                    started_at: format!("{now_epoch_secs}"),
                })?;

                if let Some(h) = active_harnesses.iter_mut().find(|h| h.name == plan.harness) {
                    h.busy_slots += 1;
                }
                *active_repo_counts.entry(plan.issue.repo.clone()).or_insert(0) += 1;
                queued_issues.retain(|q| !(q.repo == plan.issue.repo && q.issue_id == plan.issue.issue_id));
                summary.launched.push(plan);
            }
            LaunchOutcome::RateLimited { reason } => {
                let until = now_epoch_secs.saturating_add(config.default_cooldown_minutes.saturating_mul(60));
                deps.ledger.set_harness_cooldown(&plan.harness, until, &reason)?;
                if let Some(h) = active_harnesses.iter_mut().find(|h| h.name == plan.harness) {
                    h.cooldown_active = true;
                }
                summary.rate_limited_harnesses.push(plan.harness);
            }
        }
    }

    summary.active_runs =
        count_active_runs(&terminals).saturating_add(summary.launched.len()).saturating_add(summary.repaired_prs.len());

    Ok(summary)
}

#[expect(clippy::too_many_arguments, reason = "keeps daemon repair pass cleanly separated from new-issue dispatch")]
fn dispatch_ci_repairs(
    config: &DaemonConfig,
    projects: &[ProjectHandle<'_>],
    deps: &DaemonDeps<'_>,
    terminals: &[TerminalInfo],
    active_harnesses: &mut [ActiveHarnessState],
    active_repo_counts: &mut BTreeMap<RepoId, usize>,
    current_hour: u8,
    now_epoch_secs: u64,
    summary: &mut PassSummary,
) -> Result<()> {
    let mut busy_branches = BTreeSet::new();
    let mut raw_failed = Vec::new();
    for project in projects {
        for wt in deps.worktrees.list_managed(&project.path)? {
            if terminals.iter().any(|t| is_busy_status(&t.status_state) && path_inside(&t.cwd, &wt.path)) {
                busy_branches.insert((project.repo.clone(), wt.branch));
            }
        }
        for pr_status in project.forge.list_failed_open_prs()? {
            let attempts =
                deps.ledger.ci_repair_attempts(&project.repo.to_string(), pr_status.pr_number, &pr_status.head_sha)?;
            raw_failed.push((project.repo.clone(), pr_status, attempts));
        }
    }

    let repairs = select_ci_repairs(
        &raw_failed,
        &busy_branches,
        config.ci_repair_delay_minutes,
        config.max_ci_repair_attempts,
        now_epoch_secs,
    );

    for candidate in repairs {
        let Some(project) = projects.iter().find(|p| p.repo == candidate.repo) else {
            continue;
        };
        let Some((harness, model, effort)) =
            select_repair_harness(config, active_harnesses, active_repo_counts, &candidate.repo, current_hour)
        else {
            break;
        };

        let slug = format!("pr-{}", candidate.pr_number);
        let worktree =
            deps.worktrees.open_or_reuse(&project.path, &project.config.default_branch, &slug, &candidate.head_ref)?;
        let cargo_target_dir = if project.config.worktree.shared_target_dir {
            Some(deps.worktrees.shared_target_dir(&project.path))
        } else {
            None
        };
        let prompt = format_ci_repair_prompt(&candidate, &worktree);
        let spec = AgentLaunchSpec {
            name: slug,
            repo: candidate.repo.clone(),
            harness: harness.clone(),
            model: model.clone(),
            effort: effort.clone(),
            issue_id: IssueId::GitHub(candidate.pr_number),
            worktree: worktree.clone(),
            branch: candidate.head_ref.clone(),
            prompt,
            cargo_target_dir,
        };

        match deps.launcher.launch(&spec)? {
            LaunchOutcome::Launched { .. } => {
                deps.ledger.record_ci_repair_attempt(
                    &candidate.repo.to_string(),
                    candidate.pr_number,
                    &candidate.head_sha,
                    &candidate.workflow_name,
                    &candidate.failed_at_epoch_secs.to_string(),
                )?;
                if let Some(h) = active_harnesses.iter_mut().find(|h| h.name == harness) {
                    h.busy_slots += 1;
                }
                *active_repo_counts.entry(candidate.repo.clone()).or_insert(0) += 1;
                summary.repaired_prs.push(candidate.pr_number);
            }
            LaunchOutcome::RateLimited { reason } => {
                let until = now_epoch_secs.saturating_add(config.default_cooldown_minutes.saturating_mul(60));
                deps.ledger.set_harness_cooldown(&harness, until, &reason)?;
                if let Some(h) = active_harnesses.iter_mut().find(|h| h.name == harness) {
                    h.cooldown_active = true;
                }
                summary.rate_limited_harnesses.push(harness);
            }
        }
    }
    Ok(())
}

fn format_ci_repair_prompt(candidate: &CiRepairCandidate, worktree: &Path) -> String {
    CI_REPAIR_PROMPT_TEMPLATE
        .replace("{{pr_number}}", &candidate.pr_number.to_string())
        .replace("{{repo}}", &candidate.repo.to_string())
        .replace("{{worktree}}", &worktree.display().to_string())
        .replace("{{branch}}", &candidate.head_ref)
        .replace("{{head_sha}}", &candidate.head_sha)
        .replace("{{workflow_name}}", &candidate.workflow_name)
        .replace("{{outbox}}", &outbox_instructions())
}

/// Returns the instructions every agent prompt carries for reporting and asking for decisions on the pull request.
fn outbox_instructions() -> String {
    OUTBOX_PROMPT_TEMPLATE.replace("{{awaiting_decision_label}}", EgregoreLabel::AwaitingDecision.name())
}

/// Counts live factory terminals currently executing an agent task.
#[must_use]
pub fn count_active_runs(terminals: &[TerminalInfo]) -> usize {
    terminals.iter().filter(|t| t.labels.contains_key("egregore.harness") && is_busy_status(&t.status_state)).count()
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

fn cleanup_finished_worktrees(
    project: &ProjectHandle<'_>,
    deps: &DaemonDeps<'_>,
    terminals: &mut Vec<TerminalInfo>,
    summary: &mut PassSummary,
) -> Result<()> {
    let worktrees = deps.worktrees.list_managed(&project.path)?;
    for wt in worktrees {
        let state = project.forge.pr_state_for_branch(&wt.branch)?;
        if !matches!(state, PullRequestBranchState::Merged | PullRequestBranchState::Closed) {
            continue;
        }
        if deps.worktrees.is_dirty(&wt.path)? {
            continue;
        }

        let occupying: Vec<TerminalInfo> =
            terminals.iter().filter(|t| path_inside(&t.cwd, &wt.path)).cloned().collect();
        let has_stranger = occupying.iter().any(|t| !t.labels.contains_key("egregore.harness"));
        if has_stranger {
            continue;
        }

        for term in &occupying {
            deps.launcher.kill_and_remove(&term.address)?;
        }
        terminals.retain(|t| !occupying.iter().any(|killed| killed.address == t.address));

        deps.worktrees.remove_worktree(&project.path, &wt.path, &wt.branch)?;
        summary.cleaned_worktrees.push(wt.path);
    }
    Ok(())
}

fn path_inside(cwd: &Path, root: &Path) -> bool {
    cwd == root || cwd.starts_with(root)
}

fn count_active_by_repo(terminals: &[TerminalInfo]) -> BTreeMap<RepoId, usize> {
    let mut counts = BTreeMap::new();
    for term in terminals {
        if is_busy_status(&term.status_state)
            && let Some(repo_str) = term.labels.get("egregore.repo")
            && let Ok(repo) = RepoId::parse(repo_str)
        {
            *counts.entry(repo).or_insert(0) += 1;
        }
    }
    counts
}

fn build_harness_states(
    config: &DaemonConfig,
    terminals: &[TerminalInfo],
    ledger: &dyn LedgerStore,
    now_epoch_secs: u64,
) -> Result<Vec<ActiveHarnessState>> {
    let mut states = Vec::with_capacity(config.harnesses.len());
    for pool in &config.harnesses {
        let busy_slots = terminals
            .iter()
            .filter(|t| {
                t.labels.get("egregore.harness").is_some_and(|h| h == &pool.name) && is_busy_status(&t.status_state)
            })
            .count();
        let cooldown_active = ledger.is_harness_in_cooldown(&pool.name, now_epoch_secs)?;
        states.push(ActiveHarnessState { name: pool.name.clone(), busy_slots, cooldown_active });
    }
    Ok(states)
}

fn is_busy_status(status_state: &str) -> bool {
    !matches!(status_state, "idle" | "done" | "error")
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

    use egregore_domain::daemon::{CiRepairCandidate, QueuedIssue};
    use egregore_domain::labels::Priority;
    use egregore_domain::ports::{IssueId, RepoId};

    use super::{format_ci_repair_prompt, format_kickoff_prompt};

    const ASKS_ON_THE_PULL_REQUEST: &str = "When you need a decision from the maintainer, post it as one comment on your \
        pull request, or on the issue when you have no pull request: give the options and your recommendation. Then \
        add the `egregore:awaiting-decision` label to the issue and stop.";
    const OWN_CHOICES_IN_THE_DESCRIPTION: &str =
        "Record the choices you made on your own in the pull request description.";

    fn queued_issue() -> QueuedIssue {
        QueuedIssue {
            repo: RepoId::parse("acme/factory").expect("slug"),
            issue_id: IssueId::GitHub(12),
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
    fn kickoff_prompt_requires_lints_against_the_remote_default_branch() {
        let prompt = format_kickoff_prompt(&queued_issue(), Path::new("/work/acme-12"), "egregore/12-flag", "trunk");

        assert!(prompt.contains("run `egregore lint --base origin/trunk` and change the code until every lint passes"));
        assert!(prompt.contains("review triage holds a pull request while a lint fails"), "{prompt}");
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

    #[test]
    fn ci_repair_prompt_asks_for_decisions_on_the_pull_request() {
        let candidate = CiRepairCandidate {
            repo: RepoId::parse("acme/factory").expect("slug"),
            pr_number: 31,
            head_sha: "abc123".to_owned(),
            head_ref: "egregore/12-flag".to_owned(),
            workflow_name: "CI".to_owned(),
            failed_at_epoch_secs: 0,
        };

        let prompt = format_ci_repair_prompt(&candidate, Path::new("/work/acme-12"));

        assert!(prompt.contains(ASKS_ON_THE_PULL_REQUEST), "{prompt}");
        assert!(prompt.contains(OWN_CHOICES_IN_THE_DESCRIPTION), "{prompt}");
        assert!(!prompt.contains("{{"), "{prompt}");
    }
}
