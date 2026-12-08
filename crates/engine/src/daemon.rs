//! Multi-project daemon pass executing worktree cleanup, CI repairs, and optimized dispatch. A red-branch pause stops
//! dispatch to a repository while its default branch CI is red. Each action goes to the daemon log as it happens.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use egregore_domain::config::ProjectConfig;
use egregore_domain::daemon::{
    ActiveHarnessState, CiRepairCandidate, DaemonConfig, DispatchPlan, QueuedIssue, select_ci_repairs,
    select_next_dispatch, select_repair_harness,
};
use egregore_domain::daemon_log::{AgentTerminal, CleanupReason, DaemonEvent, PassTally};
use egregore_domain::error::Result;
use egregore_domain::ports::{
    AgentLaunchSpec, CodeForge, DaemonLog, HarnessLauncher, IssueId, IssueTracker, LaunchOutcome, LedgerStore,
    OpenPrCiStatus, PullRequestBranchState, RepoId, RunRecord, SleepInhibitor, TerminalInfo, WorktreeManager,
};
use egregore_domain::servitor::Servitor;

const CI_REPAIR_PROMPT_TEMPLATE: &str = include_str!("ci_repair_prompt.md");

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

/// Executes one complete daemon scheduling and cleanup pass across `projects`.
///
/// # Errors
///
/// Returns an error on fatal git, forge, tracker, launcher, ledger, or log failures, after logging which call failed.
pub fn run_pass(
    config: &DaemonConfig,
    projects: &[ProjectHandle<'_>],
    deps: &DaemonDeps<'_>,
    current_hour: u8,
    now_epoch_secs: u64,
) -> Result<PassSummary> {
    let repos: Vec<RepoId> = projects.iter().map(|project| project.repo.clone()).collect();
    deps.log.record(&DaemonEvent::PassStarted { projects: &repos })?;

    let pass = Pass { config, deps, current_hour, now_epoch_secs };
    let mut summary = PassSummary::default();
    let mut terminals = deps.check(None, "list terminals", deps.launcher.list_terminals())?;
    for project in projects {
        pass.clean_finished_worktrees(project, &mut terminals, &mut summary)?;
    }
    let (green_repos, queued_issues) = pass.collect_ready_issues(projects, &mut summary)?;
    let mut slots = pass.count_slots(&terminals)?;
    pass.dispatch_ci_repairs(projects, &terminals, &mut slots, &mut summary)?;
    pass.dispatch_ready_issues(projects, &green_repos, queued_issues, &mut slots, &mut summary)?;

    summary.active_runs =
        count_active_runs(&terminals).saturating_add(summary.launched.len()).saturating_add(summary.repaired_prs.len());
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

/// Settings and ports every step of one pass shares.
struct Pass<'p> {
    config: &'p DaemonConfig,
    deps: &'p DaemonDeps<'p>,
    current_hour: u8,
    now_epoch_secs: u64,
}

/// Busy harness slots, per-repository run counts and taken terminal names, updated as the pass launches agents.
struct Slots {
    harnesses: Vec<ActiveHarnessState>,
    repo_counts: BTreeMap<RepoId, usize>,
    names: BTreeSet<String>,
}

impl Slots {
    fn occupy(&mut self, harness: &str, repo: &RepoId) {
        if let Some(state) = self.harnesses.iter_mut().find(|state| state.name == harness) {
            state.busy_slots += 1;
        }
        *self.repo_counts.entry(repo.clone()).or_insert(0) += 1;
    }

    fn cool_down(&mut self, harness: &str) {
        if let Some(state) = self.harnesses.iter_mut().find(|state| state.name == harness) {
            state.cooldown_active = true;
        }
    }
}

impl Pass<'_> {
    fn clean_finished_worktrees(
        &self,
        project: &ProjectHandle<'_>,
        terminals: &mut Vec<TerminalInfo>,
        summary: &mut PassSummary,
    ) -> Result<()> {
        let (deps, repo) = (self.deps, Some(&project.repo));
        for wt in deps.check(repo, "list worktrees", deps.worktrees.list_managed(&project.path))? {
            let state = deps.check(repo, "read pull request state", project.forge.pr_state_for_branch(&wt.branch))?;
            let Some(reason) = cleanup_reason(state) else {
                continue;
            };
            if deps.check(repo, "check worktree for changes", deps.worktrees.is_dirty(&wt.path))? {
                continue;
            }

            let occupying: Vec<TerminalInfo> =
                terminals.iter().filter(|t| path_inside(&t.cwd, &wt.path)).cloned().collect();
            if occupying.iter().any(|t| !t.labels.contains_key("egregore.harness")) {
                continue;
            }
            for term in &occupying {
                deps.check(repo, "remove terminal", deps.launcher.kill_and_remove(&term.address))?;
            }
            terminals.retain(|t| !occupying.iter().any(|killed| killed.address == t.address));

            deps.check(repo, "remove worktree", deps.worktrees.remove_worktree(&project.path, &wt.path, &wt.branch))?;
            deps.log.record(&DaemonEvent::WorktreeRemoved { worktree: &wt.path, branch: &wt.branch, reason })?;
            summary.cleaned_worktrees.push(wt.path);
        }
        Ok(())
    }

    fn collect_ready_issues(
        &self,
        projects: &[ProjectHandle<'_>],
        summary: &mut PassSummary,
    ) -> Result<(BTreeSet<RepoId>, Vec<QueuedIssue>)> {
        let deps = self.deps;
        let mut green_repos = BTreeSet::new();
        let mut queued_issues = Vec::new();
        for project in projects {
            let repo = Some(&project.repo);
            let default_branch = &project.config.default_branch;
            let failure =
                deps.check(repo, "read default branch CI", project.forge.default_branch_failure(default_branch))?;
            if let Some(failed_run_url) = failure {
                deps.log
                    .record(&DaemonEvent::ProjectPaused { repo: &project.repo, failed_run_url: &failed_run_url })?;
                summary.paused_repos.push(project.repo.clone());
                continue;
            }
            green_repos.insert(project.repo.clone());
            let mut ready = deps.check(repo, "list ready issues", project.tracker.list_ready_issues())?;
            // A tracker can serve several repositories, as a Linear team does, so the project that listed an issue owns it.
            for issue in &mut ready {
                issue.repo = project.repo.clone();
            }
            queued_issues.append(&mut ready);
        }
        Ok((green_repos, queued_issues))
    }

    fn count_slots(&self, terminals: &[TerminalInfo]) -> Result<Slots> {
        let mut harnesses = Vec::with_capacity(self.config.harnesses.len());
        for pool in &self.config.harnesses {
            let busy_slots = terminals
                .iter()
                .filter(|t| {
                    t.labels.get("egregore.harness").is_some_and(|h| h == &pool.name) && is_busy_status(&t.status_state)
                })
                .count();
            let cooldown = self.deps.ledger.is_harness_in_cooldown(&pool.name, self.now_epoch_secs);
            let cooldown_active = self.deps.check(None, "read harness cooldown", cooldown)?;
            harnesses.push(ActiveHarnessState { name: pool.name.clone(), busy_slots, cooldown_active });
        }
        let names = terminals.iter().filter_map(|t| t.name.clone()).collect();
        Ok(Slots { harnesses, repo_counts: count_active_by_repo(terminals), names })
    }

    fn dispatch_ci_repairs(
        &self,
        projects: &[ProjectHandle<'_>],
        terminals: &[TerminalInfo],
        slots: &mut Slots,
        summary: &mut PassSummary,
    ) -> Result<()> {
        let failed = self.failed_prs(projects)?;
        if failed.is_empty() {
            return Ok(());
        }
        let repairs = select_ci_repairs(
            &failed,
            &self.busy_branches(projects, terminals)?,
            self.config.ci_repair_delay_minutes,
            self.config.max_ci_repair_attempts,
            self.now_epoch_secs,
        );

        for candidate in repairs {
            let Some(project) = projects.iter().find(|p| p.repo == candidate.repo) else {
                continue;
            };
            let Some((harness, model, effort)) = select_repair_harness(
                self.config,
                &slots.harnesses,
                &slots.repo_counts,
                &candidate.repo,
                self.current_hour,
            ) else {
                break;
            };

            let slug = format!("pr-{}", candidate.pr_number);
            let worktree = self.open_worktree(project, &slug, &candidate.head_ref)?;
            let servitor = Servitor::for_pull_request(candidate.pr_number, &candidate.title, &slots.names);
            let spec = AgentLaunchSpec {
                name: servitor.name,
                title: servitor.title,
                repo: candidate.repo.clone(),
                harness,
                model,
                effort,
                issue_id: IssueId::GitHub(candidate.pr_number),
                prompt: format_ci_repair_prompt(&candidate, &worktree),
                worktree,
                branch: candidate.head_ref.clone(),
                cargo_target_dir: self.cargo_target_dir(project),
            };

            match self.launch(project, &spec, slots)? {
                LaunchOutcome::Launched { terminal_address } => {
                    self.record_repair_attempt(&candidate)?;
                    slots.occupy(&spec.harness, &candidate.repo);
                    self.deps.log.record(&DaemonEvent::RepairLaunched {
                        repo: &candidate.repo,
                        pr_number: candidate.pr_number,
                        failed_run_url: &candidate.run_url,
                        agent: &agent_terminal(spec, terminal_address),
                    })?;
                    summary.repaired_prs.push(candidate.pr_number);
                }
                LaunchOutcome::RateLimited { reason } => self.cool_down(&spec.harness, &reason, slots, summary)?,
            }
        }
        Ok(())
    }

    fn busy_branches(
        &self,
        projects: &[ProjectHandle<'_>],
        terminals: &[TerminalInfo],
    ) -> Result<BTreeSet<(RepoId, String)>> {
        let deps = self.deps;
        let mut busy_branches = BTreeSet::new();
        for project in projects {
            for wt in deps.check(Some(&project.repo), "list worktrees", deps.worktrees.list_managed(&project.path))? {
                if terminals.iter().any(|t| is_busy_status(&t.status_state) && path_inside(&t.cwd, &wt.path)) {
                    busy_branches.insert((project.repo.clone(), wt.branch));
                }
            }
        }
        Ok(busy_branches)
    }

    fn failed_prs(&self, projects: &[ProjectHandle<'_>]) -> Result<Vec<(RepoId, OpenPrCiStatus, u32)>> {
        let deps = self.deps;
        let mut failed_prs = Vec::new();
        for project in projects {
            let repo = Some(&project.repo);
            for pr_status in deps.check(repo, "list failed pull requests", project.forge.list_failed_open_prs())? {
                let attempts =
                    deps.ledger.ci_repair_attempts(&project.repo.to_string(), pr_status.pr_number, &pr_status.head_sha);
                let attempts = deps.check(repo, "read CI repair attempts", attempts)?;
                failed_prs.push((project.repo.clone(), pr_status, attempts));
            }
        }
        Ok(failed_prs)
    }

    fn record_repair_attempt(&self, candidate: &CiRepairCandidate) -> Result<()> {
        let recorded = self.deps.ledger.record_ci_repair_attempt(
            &candidate.repo.to_string(),
            candidate.pr_number,
            &candidate.head_sha,
            &candidate.workflow_name,
            &candidate.failed_at_epoch_secs.to_string(),
        );
        self.deps.check(Some(&candidate.repo), "record CI repair attempt", recorded)?;
        Ok(())
    }

    fn dispatch_ready_issues(
        &self,
        projects: &[ProjectHandle<'_>],
        green_repos: &BTreeSet<RepoId>,
        mut queued_issues: Vec<QueuedIssue>,
        slots: &mut Slots,
        summary: &mut PassSummary,
    ) -> Result<()> {
        while let Some(plan) = select_next_dispatch(
            self.config,
            &slots.harnesses,
            &slots.repo_counts,
            green_repos,
            &queued_issues,
            self.current_hour,
        ) {
            let Some(project) = projects.iter().find(|p| p.repo == plan.issue.repo) else {
                break;
            };

            let slug = plan.issue.issue_id.worktree_slug();
            let branch = plan.issue.branch_hint.clone().unwrap_or_else(|| format!("egregore/{slug}"));
            let worktree = self.open_worktree(project, &slug, &branch)?;
            let servitor = Servitor::for_issue(&plan.issue.issue_id, &plan.issue.title, &slots.names);
            let spec = AgentLaunchSpec {
                name: servitor.name,
                title: servitor.title,
                repo: plan.issue.repo.clone(),
                harness: plan.harness.clone(),
                model: plan.model.clone(),
                effort: plan.effort.clone(),
                issue_id: plan.issue.issue_id.clone(),
                prompt: format_kickoff_prompt(&plan.issue, &worktree, &branch, &project.config.default_branch),
                worktree,
                branch,
                cargo_target_dir: self.cargo_target_dir(project),
            };

            match self.launch(project, &spec, slots)? {
                LaunchOutcome::Launched { terminal_address } => {
                    let run = run_record(&spec, self.now_epoch_secs);
                    self.deps.log.record(&DaemonEvent::AgentLaunched {
                        repo: &plan.issue.repo,
                        issue_id: &plan.issue.issue_id,
                        title: &plan.issue.title,
                        priority: plan.issue.priority,
                        agent: &agent_terminal(spec, terminal_address),
                    })?;
                    self.claim(project, &plan.issue)?;
                    self.deps.check(
                        Some(&project.repo),
                        "record run start",
                        self.deps.ledger.record_run_start(&run),
                    )?;
                    slots.occupy(&plan.harness, &plan.issue.repo);
                    queued_issues.retain(|q| !(q.repo == plan.issue.repo && q.issue_id == plan.issue.issue_id));
                    summary.launched.push(plan);
                }
                LaunchOutcome::RateLimited { reason } => self.cool_down(&plan.harness, &reason, slots, summary)?,
            }
        }
        Ok(())
    }

    fn claim(&self, project: &ProjectHandle<'_>, issue: &QueuedIssue) -> Result<()> {
        let claimed = project.tracker.claim_issue(&issue.issue_id);
        let transition = self.deps.check(Some(&project.repo), "claim issue", claimed)?;
        self.deps.log.record(&DaemonEvent::IssueClaimed {
            repo: &issue.repo,
            issue_id: &issue.issue_id,
            transition: &transition,
        })
    }

    fn open_worktree(&self, project: &ProjectHandle<'_>, slug: &str, branch: &str) -> Result<PathBuf> {
        let opened = self.deps.worktrees.open_or_reuse(&project.path, &project.config.default_branch, slug, branch);
        self.deps.check(Some(&project.repo), "open worktree", opened)
    }

    fn cargo_target_dir(&self, project: &ProjectHandle<'_>) -> Option<PathBuf> {
        project.config.worktree.shared_target_dir.then(|| self.deps.worktrees.shared_target_dir(&project.path))
    }

    fn launch(&self, project: &ProjectHandle<'_>, spec: &AgentLaunchSpec, slots: &mut Slots) -> Result<LaunchOutcome> {
        // Take the name even when the launch comes back rate-limited because the terminal may have started first.
        slots.names.insert(spec.name.clone());
        self.deps.check(Some(&project.repo), "launch agent", self.deps.launcher.launch(spec))
    }

    fn cool_down(&self, harness: &str, reason: &str, slots: &mut Slots, summary: &mut PassSummary) -> Result<()> {
        let cooldown_ends_at =
            self.now_epoch_secs.saturating_add(self.config.default_cooldown_minutes.saturating_mul(60));
        let recorded = self.deps.ledger.set_harness_cooldown(harness, cooldown_ends_at, reason);
        self.deps.check(None, "record harness cooldown", recorded)?;
        slots.cool_down(harness);
        self.deps.log.record(&DaemonEvent::HarnessRateLimited { harness, cooldown_ends_at, reason })?;
        summary.rate_limited_harnesses.push(harness.to_owned());
        Ok(())
    }
}

fn cleanup_reason(state: PullRequestBranchState) -> Option<CleanupReason> {
    match state {
        PullRequestBranchState::Merged => Some(CleanupReason::PullRequestMerged),
        PullRequestBranchState::Closed => Some(CleanupReason::PullRequestClosed),
        PullRequestBranchState::Open | PullRequestBranchState::None => None,
    }
}

fn agent_terminal(spec: AgentLaunchSpec, address: String) -> AgentTerminal {
    AgentTerminal {
        address,
        name: spec.name,
        harness: spec.harness,
        model: spec.model,
        effort: spec.effort,
        branch: spec.branch,
    }
}

fn run_record(spec: &AgentLaunchSpec, started_at: u64) -> RunRecord {
    RunRecord {
        repo: spec.repo.to_string(),
        issue_number: spec.issue_id.telemetry_number(),
        harness: spec.harness.clone(),
        model: spec.model.clone(),
        effort: spec.effort.clone(),
        worktree: spec.worktree.display().to_string(),
        branch: spec.branch.clone(),
        started_at: started_at.to_string(),
    }
}

fn format_ci_repair_prompt(candidate: &CiRepairCandidate, worktree: &Path) -> String {
    CI_REPAIR_PROMPT_TEMPLATE
        .replace("{{pr_number}}", &candidate.pr_number.to_string())
        .replace("{{repo}}", &candidate.repo.to_string())
        .replace("{{worktree}}", &worktree.display().to_string())
        .replace("{{branch}}", &candidate.head_ref)
        .replace("{{head_sha}}", &candidate.head_sha)
        .replace("{{workflow_name}}", &candidate.workflow_name)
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
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use egregore_domain::daemon::QueuedIssue;
    use egregore_domain::labels::Priority;
    use egregore_domain::ports::{IssueId, RepoId};

    use super::format_kickoff_prompt;

    #[test]
    fn kickoff_prompt_opens_the_pull_request_without_waiting_on_lints() {
        let issue = QueuedIssue {
            repo: RepoId::parse("acme/factory").expect("slug"),
            issue_id: IssueId::GitHub(12),
            title: "Add a flag".to_owned(),
            priority: Priority::Unset,
            issue_type: None,
            labels: Vec::new(),
            created_at: "2026-12-07T00:00:00Z".to_owned(),
            branch_hint: None,
            open_blockers: Vec::new(),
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
