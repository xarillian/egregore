//! Carries out what watchers decide. The executor is the only part of a pass that changes forges, trackers,
//! terminals, or worktrees, and it records each action in the ledger so no event is acted on twice.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use egregore_domain::daemon::action::Action;
use egregore_domain::daemon::snapshot::Snapshot;
use egregore_domain::daemon::watchers::Watcher;
use egregore_domain::daemon::{CiRepairCandidate, DaemonConfig, DispatchPlan};
use egregore_domain::daemon_log::{AgentTerminal, CleanupReason, DaemonEvent};
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{AgentLaunchSpec, IssueId, LaunchOutcome, ManagedWorktree, RepoId, RunRecord};

use super::{DaemonDeps, PassSummary, ProjectHandle, format_kickoff_prompt, outbox_instructions};

const CI_REPAIR_PROMPT_TEMPLATE: &str = include_str!("../ci_repair_prompt.md");

/// Applies actions for one pass and folds each change back into the pass's snapshot.
pub(super) struct Executor<'p> {
    pub(super) config: &'p DaemonConfig,
    pub(super) projects: &'p [ProjectHandle<'p>],
    pub(super) deps: &'p DaemonDeps<'p>,
    pub(super) now_epoch_secs: u64,
}

/// Whether the watchers' decisions in a round still hold once their actions are applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Round {
    Settled,
    /// A rate limit voided a plan, so the watchers decide again.
    Replan,
}

/// What became of one action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Applied {
    Done,
    /// The ledger shows this action already applied for the same event.
    Duplicate,
    /// The harness refused the launch; decisions made with that harness free no longer hold.
    RateLimited,
}

/// A call that failed while applying an action.
struct Failure {
    call: &'static str,
    error: Error,
}

type Outcome<T> = std::result::Result<T, Failure>;

fn attempt<T>(call: &'static str, result: Result<T>) -> Outcome<T> {
    result.map_err(|error| Failure { call, error })
}

/// A watcher's actions for one project, the unit a failure skips.
type Scope = (&'static str, RepoId);

impl Executor<'_> {
    /// Runs `watchers` in order, applying each one's actions before the next decides, and decides again from the
    /// first watcher whenever a rate limit voids a plan.
    pub(super) fn run(
        &self,
        watchers: &[&dyn Watcher],
        snapshot: &mut Snapshot,
        summary: &mut PassSummary,
    ) -> Result<()> {
        let mut skipped = BTreeSet::new();
        while self.round(watchers, snapshot, &mut skipped, summary)? == Round::Replan {}
        Ok(())
    }

    fn round(
        &self,
        watchers: &[&dyn Watcher],
        snapshot: &mut Snapshot,
        skipped: &mut BTreeSet<Scope>,
        summary: &mut PassSummary,
    ) -> Result<Round> {
        for watcher in watchers {
            let actions = match watcher.watch(self.config, snapshot, self.deps.ledger) {
                Ok(actions) => actions,
                Err(error) => {
                    self.skip(watcher.name(), None, &Failure { call: "decide", error })?;
                    continue;
                }
            };
            for action in &actions {
                let scope = (watcher.name(), action.repo().clone());
                if skipped.contains(&scope) {
                    continue;
                }
                match self.apply(action, snapshot, summary) {
                    Ok(Applied::RateLimited) => return Ok(Round::Replan),
                    Ok(Applied::Done | Applied::Duplicate) => {}
                    Err(failure) => {
                        self.skip(watcher.name(), Some(&scope.1), &failure)?;
                        skipped.insert(scope);
                    }
                }
            }
        }
        Ok(Round::Settled)
    }

    fn skip(&self, watcher: &str, repo: Option<&RepoId>, failure: &Failure) -> Result<()> {
        let Failure { call, error } = failure;
        self.deps.log.record(&DaemonEvent::WatcherSkipped { watcher, repo, call, error })
    }

    fn apply(&self, action: &Action, snapshot: &mut Snapshot, summary: &mut PassSummary) -> Outcome<Applied> {
        let key = action.key();
        if attempt("read applied actions", self.deps.ledger.is_action_applied(&key))? {
            return Ok(Applied::Duplicate);
        }
        let applied = match action {
            Action::RemoveWorktree { repo, worktree, reason, terminals } => {
                self.remove_worktree(repo, worktree, *reason, terminals, snapshot, summary)?
            }
            Action::PauseDispatch { repo, failed_run_url } => {
                self.log(&DaemonEvent::ProjectPaused { repo, failed_run_url })?;
                Applied::Done
            }
            Action::RepairCi { candidate, harness, model, effort } => {
                let choice = HarnessChoice { harness, model, effort };
                self.repair(candidate, choice, snapshot, summary)?
            }
            Action::Launch { plan, .. } => self.launch(plan, snapshot, summary)?,
            Action::Claim { repo, issue_id, .. } => self.claim(repo, issue_id, snapshot)?,
        };
        if applied == Applied::Done {
            attempt("record action", self.deps.ledger.record_action(&key, self.now_epoch_secs))?;
        }
        Ok(applied)
    }

    fn remove_worktree(
        &self,
        repo: &RepoId,
        worktree: &ManagedWorktree,
        reason: CleanupReason,
        terminals: &[String],
        snapshot: &mut Snapshot,
        summary: &mut PassSummary,
    ) -> Outcome<Applied> {
        let project = self.project(repo)?;
        for address in terminals {
            attempt("remove terminal", self.deps.launcher.kill_and_remove(address))?;
        }
        let removed = self.deps.worktrees.remove_worktree(&project.path, &worktree.path, &worktree.branch);
        attempt("remove worktree", removed)?;
        self.log(&DaemonEvent::WorktreeRemoved { worktree: &worktree.path, branch: &worktree.branch, reason })?;
        snapshot.remove_worktree(repo, &worktree.path, terminals);
        summary.cleaned_worktrees.push(worktree.path.clone());
        Ok(Applied::Done)
    }

    fn repair(
        &self,
        candidate: &CiRepairCandidate,
        choice: HarnessChoice<'_>,
        snapshot: &mut Snapshot,
        summary: &mut PassSummary,
    ) -> Outcome<Applied> {
        let project = self.project(&candidate.repo)?;
        let slug = format!("pr-{}", candidate.pr_number);
        let worktree = self.open_worktree(project, &slug, &candidate.head_ref)?;
        let spec = AgentLaunchSpec {
            name: slug,
            repo: candidate.repo.clone(),
            harness: choice.harness.to_owned(),
            model: choice.model.to_owned(),
            effort: choice.effort.to_owned(),
            issue_id: IssueId::GitHub(candidate.pr_number),
            prompt: format_ci_repair_prompt(candidate, &worktree),
            worktree,
            branch: candidate.head_ref.clone(),
            cargo_target_dir: self.cargo_target_dir(project),
        };
        let terminal_address = match attempt("launch agent", self.deps.launcher.launch(&spec))? {
            LaunchOutcome::Launched { terminal_address } => terminal_address,
            LaunchOutcome::RateLimited { reason } => return self.cool_down(&spec.harness, &reason, snapshot, summary),
        };
        self.record_repair_attempt(candidate)?;
        self.log(&DaemonEvent::RepairLaunched {
            repo: &candidate.repo,
            pr_number: candidate.pr_number,
            failed_run_url: &candidate.run_url,
            agent: &agent_terminal(&spec, &terminal_address),
        })?;
        snapshot.add_agent(&spec, terminal_address);
        summary.repaired_prs.push(candidate.pr_number);
        Ok(Applied::Done)
    }

    fn record_repair_attempt(&self, candidate: &CiRepairCandidate) -> Outcome<()> {
        let recorded = self.deps.ledger.record_ci_repair_attempt(
            &candidate.repo.to_string(),
            candidate.pr_number,
            &candidate.head_sha,
            &candidate.workflow_name,
            &candidate.failed_at_epoch_secs.to_string(),
        );
        attempt("record CI repair attempt", recorded).map(drop)
    }

    fn launch(&self, plan: &DispatchPlan, snapshot: &mut Snapshot, summary: &mut PassSummary) -> Outcome<Applied> {
        let issue = &plan.issue;
        let project = self.project(&issue.repo)?;
        let slug = issue.issue_id.worktree_slug();
        let branch = issue.branch_hint.clone().unwrap_or_else(|| format!("egregore/{slug}"));
        let worktree = self.open_worktree(project, &slug, &branch)?;
        let spec = AgentLaunchSpec {
            name: slug,
            repo: issue.repo.clone(),
            harness: plan.harness.clone(),
            model: plan.model.clone(),
            effort: plan.effort.clone(),
            issue_id: issue.issue_id.clone(),
            prompt: format_kickoff_prompt(issue, &worktree, &branch, &project.config.default_branch),
            worktree,
            branch,
            cargo_target_dir: self.cargo_target_dir(project),
        };
        let terminal_address = match attempt("launch agent", self.deps.launcher.launch(&spec))? {
            LaunchOutcome::Launched { terminal_address } => terminal_address,
            LaunchOutcome::RateLimited { reason } => return self.cool_down(&spec.harness, &reason, snapshot, summary),
        };
        self.log(&DaemonEvent::AgentLaunched {
            repo: &issue.repo,
            issue_id: &issue.issue_id,
            title: &issue.title,
            priority: issue.priority,
            agent: &agent_terminal(&spec, &terminal_address),
        })?;
        attempt("record run start", self.deps.ledger.record_run_start(&run_record(&spec, self.now_epoch_secs)))?;
        snapshot.add_agent(&spec, terminal_address);
        summary.launched.push(plan.clone());
        Ok(Applied::Done)
    }

    fn claim(&self, repo: &RepoId, issue_id: &IssueId, snapshot: &mut Snapshot) -> Outcome<Applied> {
        let project = self.project(repo)?;
        let transition = attempt("claim issue", project.tracker.claim_issue(issue_id))?;
        self.log(&DaemonEvent::IssueClaimed { repo, issue_id, transition: &transition })?;
        snapshot.claim_issue(repo, issue_id);
        Ok(Applied::Done)
    }

    fn cool_down(
        &self,
        harness: &str,
        reason: &str,
        snapshot: &mut Snapshot,
        summary: &mut PassSummary,
    ) -> Outcome<Applied> {
        let cooldown_ends_at =
            self.now_epoch_secs.saturating_add(self.config.default_cooldown_minutes.saturating_mul(60));
        let recorded = self.deps.ledger.set_harness_cooldown(harness, cooldown_ends_at, reason);
        attempt("record harness cooldown", recorded)?;
        snapshot.cool_down(harness);
        self.log(&DaemonEvent::HarnessRateLimited { harness, cooldown_ends_at, reason })?;
        summary.rate_limited_harnesses.push(harness.to_owned());
        Ok(Applied::RateLimited)
    }

    fn project(&self, repo: &RepoId) -> Outcome<&ProjectHandle<'_>> {
        let unknown = || Error::Config(format!("{repo} is not a project this pass polls"));
        attempt("find project", self.projects.iter().find(|project| &project.repo == repo).ok_or_else(unknown))
    }

    fn open_worktree(&self, project: &ProjectHandle<'_>, slug: &str, branch: &str) -> Outcome<PathBuf> {
        let opened = self.deps.worktrees.open_or_reuse(&project.path, &project.config.default_branch, slug, branch);
        attempt("open worktree", opened)
    }

    fn cargo_target_dir(&self, project: &ProjectHandle<'_>) -> Option<PathBuf> {
        project.config.worktree.shared_target_dir.then(|| self.deps.worktrees.shared_target_dir(&project.path))
    }

    fn log(&self, event: &DaemonEvent<'_>) -> Outcome<()> {
        attempt("write daemon log", self.deps.log.record(event))
    }
}

/// Harness, model, and effort a repair runs with.
#[derive(Debug, Clone, Copy)]
struct HarnessChoice<'a> {
    harness: &'a str,
    model: &'a str,
    effort: &'a str,
}

fn agent_terminal(spec: &AgentLaunchSpec, address: &str) -> AgentTerminal {
    AgentTerminal {
        address: address.to_owned(),
        name: spec.name.clone(),
        harness: spec.harness.clone(),
        model: spec.model.clone(),
        effort: spec.effort.clone(),
        branch: spec.branch.clone(),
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
        .replace("{{outbox}}", &outbox_instructions())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use egregore_domain::daemon::CiRepairCandidate;
    use egregore_domain::ports::RepoId;

    use super::format_ci_repair_prompt;
    use crate::daemon::tests::{ASKS_ON_THE_PULL_REQUEST, OWN_CHOICES_IN_THE_DESCRIPTION};

    #[test]
    fn ci_repair_prompt_asks_for_decisions_on_the_pull_request() {
        let candidate = CiRepairCandidate {
            repo: RepoId::parse("acme/factory").expect("slug"),
            pr_number: 31,
            attempt: 1,
            head_sha: "abc123".to_owned(),
            head_ref: "egregore/12-flag".to_owned(),
            workflow_name: "CI".to_owned(),
            run_url: "https://github.com/acme/factory/actions/runs/7".to_owned(),
            failed_at_epoch_secs: 0,
        };

        let prompt = format_ci_repair_prompt(&candidate, Path::new("/work/acme-12"));

        assert!(prompt.contains(ASKS_ON_THE_PULL_REQUEST), "{prompt}");
        assert!(prompt.contains(OWN_CHOICES_IN_THE_DESCRIPTION), "{prompt}");
        assert!(!prompt.contains("{{"), "{prompt}");
    }
}
