//! Applies primitive effects emitted by pure reconcilers while isolating failures per `(reconciler, repo)`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use egregore_domain::config::MergeMethod;
use egregore_domain::daemon::comment_handover::{
    AgentMarker, BranchWork, CommentBatch, SkipReason, comment_key, format_comment_entries,
};
use egregore_domain::daemon::conflict_handover::ConflictRepair;
use egregore_domain::daemon::effect::{
    Effect, EffectKey, Intent, LaunchIntent, MessagePurpose, PriorApproval, PullRequestEvent, StackOutcome, StageMove,
};
use egregore_domain::daemon::reconciler::Reconciler;
use egregore_domain::daemon::roles::{PoolEntry, Role};
use egregore_domain::daemon::stall::{StallReport, UsageLimitPause};
use egregore_domain::daemon::world::{LedgerSnapshot, PassOverlay, WorldDiff, WorldSnapshot, WorldView};
use egregore_domain::daemon::{CiRepairCandidate, DaemonConfig, DispatchPlan};
use egregore_domain::daemon_log::{AgentTerminal, CleanupReason, ClosedTerminal, DaemonEvent, QueueStep};
use egregore_domain::demiurge::is_demiurge_terminal;
use egregore_domain::environment::AgentEnvironment;
use egregore_domain::error::{Error, Result};
use egregore_domain::fingerprint::Fingerprint;
use egregore_domain::ports::{
    AgentLaunchSpec, AgentStage, AgentWork, BranchUpdate, ForgeComment, HeadGuarded, HeldMessage, IssueId,
    LaunchOutcome, ManagedWorktree, RepoId, RunRecord, Stage, TabNaming,
};
use egregore_domain::servitor::Servitor;
use egregore_domain::spec::extract_spec;

use super::{DECISIONS_PROMPT, DaemonDeps, IssueKickoff, PassSummary, ProjectHandle};
use crate::demiurge::DEMIURGE_REPORT_INSTRUCTION;
use crate::spec_folder::{SpecFile, SpecFolder};
use crate::triage::issue::{IssueTriageOutcome, run_issue_triage};

const CI_REPAIR_PROMPT_TEMPLATE: &str = include_str!("../ci_repair_prompt.md");
const COMMENT_HANDOVER_PROMPT_TEMPLATE: &str = include_str!("../comment_handover_prompt.md");
const CONFLICT_REPAIR_PROMPT_TEMPLATE: &str = include_str!("../conflict_repair_prompt.md");

/// Carries out primitive reconciler effects for one daemon pass and records each idempotency key in SQLite.
pub(super) struct Executor<'p> {
    pub(super) config: &'p DaemonConfig,
    pub(super) projects: &'p [ProjectHandle<'p>],
    pub(super) deps: &'p DaemonDeps<'p>,
    pub(super) now_epoch_secs: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Round {
    Settled,
    Replan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Applied {
    Done,
    Duplicate,
    RateLimited,
    /// The forge refused a write because the branch moved, so the effect's key stays unrecorded for a later pass.
    Deferred,
}

struct Failure {
    call: &'static str,
    error: Error,
}

type Outcome<T> = std::result::Result<T, Failure>;

fn attempt<T>(call: &'static str, result: Result<T>) -> Outcome<T> {
    result.map_err(|error| Failure { call, error })
}

type Scope = (&'static str, RepoId);

/// Reads the issue's spec from its file when the description carries none, as under a `file` spec destination.
fn spec_missing_from_issue(
    project: &ProjectHandle<'_>,
    issue: &IssueId,
    description: &str,
) -> Result<Option<SpecFile>> {
    let Some(dir) = project.config.spec.destination.dir().filter(|_| extract_spec(description).is_none()) else {
        return Ok(None);
    };
    SpecFolder::new(&project.path, dir).read(issue)
}

impl Executor<'_> {
    /// Runs `reconcilers` in order and returns both the in-pass overlay and every repository that saw an error.
    pub(super) fn run(
        &self,
        reconcilers: &[&dyn Reconciler],
        snapshot: &WorldSnapshot,
        diff: &WorldDiff,
        ledger: &LedgerSnapshot,
        mut overlay: PassOverlay,
        summary: &mut PassSummary,
    ) -> Result<(PassOverlay, BTreeSet<RepoId>)> {
        let mut skipped_scopes = BTreeSet::new();
        let mut skipped_repos = BTreeSet::new();

        for reconciler in reconcilers {
            let max_attempts = self.config.harnesses.len();
            for _ in 0..=max_attempts {
                let view = WorldView { config: self.config, snapshot, diff, ledger, overlay: &overlay };
                let intents = reconciler.reconcile(&view);
                match self.apply_reconciler(
                    reconciler.name(),
                    &intents,
                    snapshot,
                    &mut overlay,
                    &mut skipped_scopes,
                    summary,
                )? {
                    Round::Settled => break,
                    Round::Replan => {}
                }
            }
        }

        for (_, repo) in skipped_scopes {
            skipped_repos.insert(repo);
        }
        Ok((overlay, skipped_repos))
    }

    fn apply_reconciler(
        &self,
        reconciler: &'static str,
        intents: &[Intent],
        snapshot: &WorldSnapshot,
        overlay: &mut PassOverlay,
        skipped_scopes: &mut BTreeSet<Scope>,
        summary: &mut PassSummary,
    ) -> Result<Round> {
        for intent in intents {
            let scope = (reconciler, intent.repo.clone());
            if skipped_scopes.contains(&scope) {
                continue;
            }
            match self.apply_intent(intent, snapshot, overlay, summary) {
                Ok(Applied::RateLimited) => return Ok(Round::Replan),
                Ok(Applied::Done | Applied::Duplicate | Applied::Deferred) => {}
                Err(failure) => {
                    self.skip(reconciler, &scope.1, &failure)?;
                    skipped_scopes.insert(scope);
                }
            }
        }
        Ok(Round::Settled)
    }

    fn skip(&self, reconciler: &str, repo: &RepoId, failure: &Failure) -> Result<()> {
        let Failure { call, error } = failure;
        self.deps.log.record(&DaemonEvent::ReconcilerSkipped { reconciler, repo: Some(repo), call, error })
    }

    fn apply_intent(
        &self,
        intent: &Intent,
        snapshot: &WorldSnapshot,
        overlay: &mut PassOverlay,
        summary: &mut PassSummary,
    ) -> Outcome<Applied> {
        if let Some(key) = &intent.key
            && attempt("read applied effects", self.deps.ledger.is_effect_applied(key))?
        {
            return Ok(Applied::Duplicate);
        }
        let applied = match &intent.effect {
            Effect::RemoveWorktree { worktree, reason, terminals } => {
                self.remove_worktree(&intent.repo, worktree, *reason, terminals, overlay, summary)?
            }
            Effect::RecordPause { failed_run_url } => {
                self.log(&DaemonEvent::ProjectPaused { repo: &intent.repo, failed_run_url })?;
                Applied::Done
            }
            Effect::LaunchAgent(launch) => self.launch_agent(launch, snapshot, overlay, summary)?,
            Effect::MessageAgent { terminal, message, purpose } => {
                self.message_agent(terminal, message, purpose, snapshot, overlay, summary)?
            }
            Effect::ClaimIssue { issue_id } => self.claim_issue(&intent.repo, issue_id, overlay)?,
            Effect::RemoveIssueLabels { issue_id, labels } => {
                self.release_issue(&intent.repo, issue_id, labels, summary)?
            }
            Effect::StopAgent(report) => self.stop_agent(&intent.repo, report, overlay, summary)?,
            Effect::MoveIssueStage(moved) => self.move_issue_stage(&intent.repo, moved, overlay, summary)?,
            Effect::TriageIssue { issue_id } => self.triage_issue(&intent.repo, issue_id, overlay)?,
            Effect::RecordUsageLimit(pause) => self.pause_at_usage_limit(pause, overlay)?,
            Effect::RecordStackedBase { pr_number, base_ref } => {
                let recorded =
                    self.deps.ledger.record_stacked_base(&intent.repo, *pr_number, base_ref, self.now_epoch_secs);
                attempt("record stacked pull request", recorded)?;
                Applied::Done
            }
            Effect::ChangePullRequestBase { pr_number, underneath, from, to } => {
                self.change_base(&intent.repo, *pr_number, *underneath, from, to)?
            }
            Effect::ConcludeHandover => Applied::Done,
            Effect::SkipComment { comment, reason } => self.skip_comment(&intent.repo, comment, *reason, overlay)?,
            Effect::HoldMessage(held) => self.hold_message(&intent.repo, held, summary)?,
            Effect::LaunchWaiting { work, reason } => {
                self.log(&DaemonEvent::LaunchWaiting { repo: &intent.repo, work, reason })?;
                Applied::Done
            }
            Effect::MergePullRequest { pr_number, head_sha, method } => {
                self.merge_pull_request(&intent.repo, *pr_number, head_sha, *method)?
            }
            Effect::UpdatePullRequestBranch { pr_number, head_sha, default_tip, was_approved } => {
                let prior = if *was_approved { PriorApproval::Maintainer } else { PriorApproval::None };
                self.update_branch(&intent.repo, *pr_number, head_sha, default_tip, prior)?
            }
            Effect::NotifyReapprovalNeeded { pr_number, old_head_sha, new_head_sha } => {
                self.notify_reapproval_needed(&intent.repo, *pr_number, old_head_sha, new_head_sha)?
            }
            Effect::RevertReadyStage { issue_id, actor, target, note } => {
                self.revert_ready_stage(&intent.repo, issue_id, actor, *target, note, overlay)?
            }
        };
        if applied == Applied::Done
            && let Some(key) = &intent.key
        {
            attempt("record effect", self.deps.ledger.record_effect(key, self.now_epoch_secs))?;
        }
        Ok(applied)
    }

    fn remove_worktree(
        &self,
        repo: &RepoId,
        worktree: &ManagedWorktree,
        reason: CleanupReason,
        terminals: &[ClosedTerminal],
        overlay: &mut PassOverlay,
        summary: &mut PassSummary,
    ) -> Outcome<Applied> {
        let project = self.project(repo)?;
        self.close_terminals(&worktree.path, terminals)?;
        let removed = self.deps.worktrees.remove_worktree(&project.path, &worktree.path, &worktree.branch);
        attempt("remove worktree", removed)?;
        self.log(&DaemonEvent::WorktreeRemoved {
            worktree: &worktree.path,
            branch: &worktree.branch,
            reason,
            closed: terminals,
        })?;
        overlay.remove_worktree(repo, &worktree.path, terminals);
        summary.cleaned_worktrees.push(worktree.path.clone());
        Ok(Applied::Done)
    }

    /// Closes each terminal in order. A failure names the terminal and those already closed, then aborts the cleanup.
    fn close_terminals(&self, worktree: &Path, terminals: &[ClosedTerminal]) -> Outcome<()> {
        for (index, terminal) in terminals.iter().enumerate() {
            let closed = self.deps.launcher.kill_and_remove(&terminal.address);
            if let Err(error) = &closed {
                let closed = &terminals[..index];
                self.log(&DaemonEvent::TerminalCloseFailed { terminal, worktree, closed, error })?;
            }
            attempt("remove terminal", closed)?;
        }
        Ok(())
    }

    fn launch_agent(
        &self,
        launch: &LaunchIntent,
        snapshot: &WorldSnapshot,
        overlay: &mut PassOverlay,
        summary: &mut PassSummary,
    ) -> Outcome<Applied> {
        let spec = match launch {
            LaunchIntent::Spec(plan) => self.issue_agent(plan, AgentStage::Spec, snapshot, overlay)?,
            LaunchIntent::Implement(plan) => self.issue_agent(plan, AgentStage::Implement, snapshot, overlay)?,
            LaunchIntent::HandOver { plan, spec_agents, bypass } => {
                for address in spec_agents {
                    attempt("close spec agent", self.deps.launcher.kill_and_remove(address))?;
                }
                overlay.close_terminals(spec_agents);
                if let Some(bypass) = bypass {
                    self.log(&DaemonEvent::SpecHandoverBypassedReview {
                        repo: &plan.issue.repo,
                        issue_id: &plan.issue.issue_id,
                        bypass: *bypass,
                    })?;
                }
                self.issue_agent(plan, AgentStage::Implement, snapshot, overlay)?
            }
            LaunchIntent::CiRepair { candidate, checkout, entry } => {
                let worktree = match checkout {
                    Some(existing) => self.fingerprint_worktree(existing, &candidate.fingerprint)?,
                    None => {
                        let project = self.project(&candidate.repo)?;
                        let slug = format!("pr-{}", candidate.pr_number);
                        let opened =
                            self.deps.worktrees.open_for_pull_request(&project.path, &slug, &candidate.head_ref);
                        self.fingerprint_worktree(&attempt("open worktree", opened)?, &candidate.fingerprint)?
                    }
                };
                let target = RepairTarget {
                    repo: &candidate.repo,
                    pr_number: candidate.pr_number,
                    title: &candidate.title,
                    head_ref: &candidate.head_ref,
                    worktree,
                    fingerprint: &candidate.fingerprint,
                };
                let demiurge = demiurge_presence(snapshot, overlay);
                self.repair_spec(target, entry, snapshot, overlay, |worktree, marker| {
                    format_ci_repair_prompt(candidate, worktree, marker, demiurge)
                })?
            }
            LaunchIntent::Comments { batch, checkout, entry } => {
                let project = self.project(&batch.repo)?;
                let checkout = &self.fingerprint_worktree(checkout, &batch.fingerprint)?;
                let taken = self.taken_names(snapshot, overlay);
                let (work, servitor) = match &batch.work {
                    BranchWork::Issue { issue, .. } => {
                        (AgentWork::Implement(issue.clone()), Servitor::for_issue(issue, &batch.title, &taken))
                    }
                    BranchWork::PullRequest(number) => (
                        AgentWork::Repair { pr_number: *number },
                        Servitor::for_pull_request(*number, &batch.title, &taken),
                    ),
                };
                let demiurge = demiurge_presence(snapshot, overlay);
                AgentLaunchSpec {
                    name: servitor.name,
                    title: servitor.title,
                    heading: servitor.heading,
                    repo: batch.repo.clone(),
                    harness: entry.harness.clone(),
                    model: entry.model.clone(),
                    effort: entry.effort.clone(),
                    work,
                    prompt: format_comment_prompt(batch, checkout, demiurge),
                    worktree: checkout.clone(),
                    branch: batch.branch.clone(),
                    cargo_target_dir: self.cargo_target_dir(project),
                    environment: agent_environment(project, Role::Implementation, checkout),
                    fingerprint: batch.fingerprint.clone(),
                }
            }
            LaunchIntent::ConflictRepair { conflict, checkout, entry } => {
                let target = RepairTarget {
                    repo: &conflict.repo,
                    pr_number: conflict.pr_number,
                    title: &conflict.title,
                    head_ref: &conflict.head_ref,
                    worktree: self.fingerprint_worktree(checkout, &conflict.fingerprint)?,
                    fingerprint: &conflict.fingerprint,
                };
                let demiurge = demiurge_presence(snapshot, overlay);
                self.repair_spec(target, entry, snapshot, overlay, |worktree, marker| {
                    format_conflict_prompt(conflict, worktree, marker, demiurge)
                })?
            }
        };

        if spec.environment.declared.is_unconfigured() {
            self.log(&DaemonEvent::RoleWithoutContext { repo: Some(&spec.repo), role: spec.environment.role })?;
        }
        // Reserve the servitor name before launching: a rate-limited terminal may stay registered under that handle.
        overlay.reserve_terminal_name(spec.name.clone());
        let (terminal_address, tab) = match attempt("launch agent", self.deps.launcher.launch(&spec))? {
            LaunchOutcome::Launched { terminal_address, tab } => (terminal_address, tab),
            LaunchOutcome::RateLimited { reason } => return self.cool_down(&spec.harness, &reason, overlay, summary),
        };

        let agent = agent_terminal(&spec, &terminal_address);
        match launch {
            LaunchIntent::Spec(plan) | LaunchIntent::Implement(plan) => {
                self.log(&DaemonEvent::AgentLaunched {
                    repo: &plan.issue.repo,
                    issue_id: &plan.issue.issue_id,
                    title: &plan.issue.title,
                    priority: plan.issue.priority,
                    stage: spec.work.stage(),
                    agent: &agent,
                })?;
                self.record_issue_run(plan, &spec, terminal_address, overlay, summary)?;
            }
            LaunchIntent::HandOver { plan, spec_agents, .. } => {
                self.log(&DaemonEvent::SpecHandedOver {
                    repo: &plan.issue.repo,
                    issue_id: &plan.issue.issue_id,
                    closed: spec_agents,
                    agent: &agent,
                })?;
                self.record_issue_run(plan, &spec, terminal_address, overlay, summary)?;
            }
            LaunchIntent::CiRepair { candidate, .. } => {
                self.record_repair_attempt(candidate)?;
                self.log(&DaemonEvent::RepairLaunched {
                    repo: &candidate.repo,
                    pr_number: candidate.pr_number,
                    failed_run_url: &candidate.run_url,
                    agent: &agent,
                })?;
                overlay.add_agent(&spec, terminal_address);
                summary.repaired_prs.push(candidate.pr_number);
            }
            LaunchIntent::Comments { batch, .. } => {
                self.record_comments(batch, overlay)?;
                overlay.add_agent(&spec, terminal_address);
                self.log(&DaemonEvent::CommentsLaunched { batch, agent: &agent })?;
            }
            LaunchIntent::ConflictRepair { conflict, .. } => {
                overlay.add_agent(&spec, terminal_address);
                self.log(&DaemonEvent::ConflictLaunched { conflict, agent: &agent })?;
            }
        }
        if let TabNaming::Pending { reason } = &tab {
            self.log(&DaemonEvent::TabNotNamed { agent: &agent, reason })?;
        }
        Ok(Applied::Done)
    }

    /// Builds the launch of a spec or implementing agent in the issue's worktree, its prompt carrying the description
    /// as the tracker holds it now.
    fn issue_agent(
        &self,
        plan: &DispatchPlan,
        stage: AgentStage,
        snapshot: &WorldSnapshot,
        overlay: &PassOverlay,
    ) -> Outcome<AgentLaunchSpec> {
        let issue = &plan.issue;
        let project = self.project(&issue.repo)?;
        let branch = issue.branch();
        let recorded = self.deps.ledger.record_fingerprint(&issue.repo, &issue.issue_id, &plan.fingerprint);
        let fingerprint = attempt("record fingerprint", recorded)?;
        let opened = self.deps.worktrees.open_or_reuse(
            &project.path,
            &project.config.default_branch,
            &issue.issue_id.worktree_slug(),
            &branch,
        );
        let worktree = self.fingerprint_worktree(&attempt("open worktree", opened)?, &fingerprint)?;
        let description = attempt("read issue", project.tracker.get_issue(&issue.issue_id))?.body.unwrap_or_default();
        let review_passes = self
            .config
            .demiurge
            .as_ref()
            .map(|d| d.effective_review_passes(issue.priority, &issue.labels))
            .unwrap_or_default();
        let spec_file = match stage {
            AgentStage::Spec => None,
            AgentStage::Implement | AgentStage::Repair => {
                attempt("read spec file", spec_missing_from_issue(project, &issue.issue_id, &description))?
            }
        };
        let kickoff = IssueKickoff {
            issue,
            description: &description,
            worktree: &worktree,
            branch: &branch,
            default_branch: &project.config.default_branch,
            demiurge_live: is_demiurge_live(snapshot, overlay),
            review_passes,
            spec_destination: &project.config.spec.destination,
            checkout: &project.path,
            spec_file,
        };
        let (work, prompt) = match stage {
            AgentStage::Spec => (AgentWork::Spec(issue.issue_id.clone()), kickoff.spec_prompt()),
            AgentStage::Implement | AgentStage::Repair => {
                (AgentWork::Implement(issue.issue_id.clone()), kickoff.implement_prompt())
            }
        };
        let servitor = Servitor::for_issue(&issue.issue_id, &issue.title, &self.taken_names(snapshot, overlay));
        Ok(AgentLaunchSpec {
            name: servitor.name,
            title: servitor.title,
            heading: servitor.heading,
            repo: issue.repo.clone(),
            harness: plan.entry.harness.clone(),
            model: plan.entry.model.clone(),
            effort: plan.entry.effort.clone(),
            work,
            prompt,
            environment: agent_environment(project, Role::of_stage(stage), &worktree),
            worktree,
            branch,
            cargo_target_dir: self.cargo_target_dir(project),
            fingerprint,
        })
    }

    /// Returns `worktree` once it carries `fingerprint`. A worktree without a fingerprint, such as one this launch
    /// created, takes it. One carrying other work refuses the launch, so no agent starts beside work that is not its own.
    fn fingerprint_worktree(&self, worktree: &Path, fingerprint: &Fingerprint) -> Outcome<PathBuf> {
        match attempt("read worktree fingerprint", self.deps.worktrees.read_fingerprint(worktree))? {
            None => {
                attempt("write worktree fingerprint", self.deps.worktrees.write_fingerprint(worktree, fingerprint))?
            }
            Some(carried) if carried == *fingerprint => {}
            Some(carried) => {
                let error = Error::Validation(format!(
                    "worktree {} carries fingerprint {carried}, not {fingerprint}, so no agent starts there",
                    worktree.display()
                ));
                return Err(Failure { call: "check worktree fingerprint", error });
            }
        }
        Ok(worktree.to_path_buf())
    }

    fn record_issue_run(
        &self,
        plan: &DispatchPlan,
        spec: &AgentLaunchSpec,
        terminal_address: String,
        overlay: &mut PassOverlay,
        summary: &mut PassSummary,
    ) -> Outcome<()> {
        let run = run_record(spec, &plan.issue.issue_id, self.now_epoch_secs);
        attempt("record run start", self.deps.ledger.record_run_start(&run))?;
        overlay.mint(&plan.issue.repo, &plan.issue.issue_id, spec.fingerprint.clone());
        overlay.add_agent(spec, terminal_address);
        summary.launched.push(plan.clone());
        Ok(())
    }

    fn message_agent(
        &self,
        terminal: &str,
        message: &str,
        purpose: &MessagePurpose,
        snapshot: &WorldSnapshot,
        overlay: &mut PassOverlay,
        summary: &mut PassSummary,
    ) -> Outcome<Applied> {
        let demiurge = demiurge_presence(snapshot, overlay);
        let outgoing = message_with_demiurge_instruction(message, purpose, demiurge);
        attempt("send message to agent", self.deps.launcher.send(terminal, &outgoing))?;
        if !matches!(purpose, MessagePurpose::SpecReview(_)) {
            overlay.message_terminal(terminal);
        }
        match purpose {
            MessagePurpose::CiRepair(candidate) => {
                self.record_repair_attempt(candidate)?;
                self.log(&DaemonEvent::RepairMessaged {
                    repo: &candidate.repo,
                    pr_number: candidate.pr_number,
                    terminal,
                    workflow_name: &candidate.workflow_name,
                    failed_run_url: &candidate.run_url,
                })?;
                summary.repaired_prs.push(candidate.pr_number);
            }
            MessagePurpose::Nudge(notice) => {
                self.log(&DaemonEvent::AgentNudged { notice })?;
                summary.nudged.push(terminal.to_owned());
            }
            MessagePurpose::StackSettled(settlement) => {
                let merged = match &settlement.outcome {
                    StackOutcome::Merged { merge_commit_sha, .. } => Some(merge_commit_sha.as_str()),
                    StackOutcome::Closed => None,
                };
                self.log(&DaemonEvent::StackedBaseMessaged {
                    repo: &settlement.repo,
                    pr_number: settlement.pr_number,
                    underneath: settlement.underneath,
                    terminal,
                    merged,
                })?;
            }
            MessagePurpose::Comments(batch) => {
                self.record_comments(batch, overlay)?;
                self.log(&DaemonEvent::CommentsMessaged { batch, terminal })?;
            }
            MessagePurpose::BranchUpdated(notice) => {
                self.log(&DaemonEvent::BranchUpdateMessaged { notice, terminal })?;
            }
            MessagePurpose::Conflict(conflict) => {
                self.log(&DaemonEvent::ConflictMessaged { conflict, terminal })?;
            }
            MessagePurpose::SpecReview(req) => {
                self.log(&DaemonEvent::SpecReviewRequested {
                    repo: &req.repo,
                    issue_id: &req.issue_id,
                    episode: req.episode,
                    terminal,
                })?;
            }
        }
        Ok(Applied::Done)
    }

    /// Stops a stalled agent's terminal, then releases its issue with the report as a comment.
    fn stop_agent(
        &self,
        repo: &RepoId,
        report: &StallReport,
        overlay: &mut PassOverlay,
        summary: &mut PassSummary,
    ) -> Outcome<Applied> {
        let project = self.project(repo)?;
        let terminal = &report.observation.agent.terminal;
        // Stop the terminal first, so its slot and the sleep block free up even when the tracker refuses the release.
        attempt("stop stalled agent", self.deps.launcher.kill_and_remove(terminal))?;
        overlay.close_terminals(std::slice::from_ref(terminal));
        if let Some(issue) = report.observation.claimed_issue() {
            // Sign the report so comment handover takes it for the stopped agent's own comment, not work for a new one.
            let signed = format!("{}\n\n{}", report.issue_comment(), AgentMarker::for_issue(issue));
            attempt("release stalled issue", project.tracker.drop_claim(issue, &signed))?;
        }
        self.log(&DaemonEvent::AgentStopped { report })?;
        summary.stopped.push(terminal.clone());
        Ok(Applied::Done)
    }

    fn merge_pull_request(
        &self,
        repo: &RepoId,
        pr_number: u64,
        head_sha: &str,
        method: MergeMethod,
    ) -> Outcome<Applied> {
        let project = self.project(repo)?;
        match attempt("merge pull request", project.forge.merge_pull_request(pr_number, head_sha, method))? {
            HeadGuarded::Applied => {
                let default_branch = &project.config.default_branch;
                self.log(&DaemonEvent::PullRequestMerged { repo, pr_number, head_sha, method, default_branch })?;
                Ok(Applied::Done)
            }
            HeadGuarded::HeadMoved => self.defer(repo, pr_number, head_sha, QueueStep::Merge),
        }
    }

    /// Records the update before the forge's asynchronous merge lands, so a later pass can tell the agent once the new
    /// head shows.
    fn update_branch(
        &self,
        repo: &RepoId,
        pr_number: u64,
        head_sha: &str,
        default_tip: &str,
        prior_approval: PriorApproval,
    ) -> Outcome<Applied> {
        let project = self.project(repo)?;
        match attempt("update pull request branch", project.forge.update_pull_request_branch(pr_number, head_sha))? {
            HeadGuarded::Applied => {
                let update = BranchUpdate {
                    pr_number,
                    old_head_sha: head_sha.to_owned(),
                    default_tip_sha: default_tip.to_owned(),
                    updated_at: self.now_epoch_secs,
                    was_approved: prior_approval.is_maintainer(),
                };
                attempt("record branch update", self.deps.ledger.record_branch_update(repo, &update))?;
                let default_branch = &project.config.default_branch;
                self.log(&DaemonEvent::BranchUpdated { repo, pr_number, head_sha, default_branch, default_tip })?;
                Ok(Applied::Done)
            }
            HeadGuarded::HeadMoved => self.defer(repo, pr_number, head_sha, QueueStep::BranchUpdate),
        }
    }

    fn notify_reapproval_needed(
        &self,
        repo: &RepoId,
        pr_number: u64,
        old_head_sha: &str,
        new_head_sha: &str,
    ) -> Outcome<Applied> {
        let project = self.project(repo)?;
        let default_branch = &project.config.default_branch;
        let body = format!(
            "Updating this branch with `{default_branch}` moved the head from `{old_head_sha}` to `{new_head_sha}`. \
             Approvals cover one head commit, so this pull request needs a fresh maintainer approval before it can merge."
        );
        attempt("comment on pull request", project.forge.comment_on_pull_request(pr_number, &body))?;
        self.log(&DaemonEvent::ReapprovalNotified { repo, pr_number, new_head_sha })?;
        Ok(Applied::Done)
    }

    fn revert_ready_stage(
        &self,
        repo: &RepoId,
        issue_id: &IssueId,
        actor: &str,
        target: Stage,
        note: &str,
        overlay: &mut PassOverlay,
    ) -> Outcome<Applied> {
        let project = self.project(repo)?;
        let _transition = attempt("revert issue stage", project.tracker.revert_stage(issue_id, target, note))?;
        overlay.revert_issue(repo, issue_id);
        self.log(&DaemonEvent::IssueStageReverted { repo, issue_id, actor, target })?;
        Ok(Applied::Done)
    }

    fn defer(&self, repo: &RepoId, pr_number: u64, head_sha: &str, step: QueueStep) -> Outcome<Applied> {
        self.log(&DaemonEvent::MergeDeferred { repo, pr_number, head_sha, step })?;
        Ok(Applied::Deferred)
    }

    fn change_base(&self, repo: &RepoId, pr_number: u64, underneath: u64, from: &str, to: &str) -> Outcome<Applied> {
        let project = self.project(repo)?;
        attempt("change pull request base", project.forge.change_pull_request_base(pr_number, to))?;
        self.log(&DaemonEvent::PullRequestBaseChanged { repo, pr_number, underneath, from, to })?;
        Ok(Applied::Done)
    }

    /// Records each comment of `batch` as handed over, so neither a later reconciler nor a restarted daemon hands it
    /// over again.
    fn record_comments(&self, batch: &CommentBatch, overlay: &mut PassOverlay) -> Outcome<()> {
        let keys: Vec<EffectKey> = batch.keys().collect();
        for key in &keys {
            attempt("record effect", self.deps.ledger.record_effect(key, self.now_epoch_secs))?;
        }
        overlay.handle_comments(keys);
        Ok(())
    }

    fn skip_comment(
        &self,
        repo: &RepoId,
        comment: &ForgeComment,
        reason: SkipReason,
        overlay: &mut PassOverlay,
    ) -> Outcome<Applied> {
        self.log(&DaemonEvent::CommentSkipped { repo, comment, reason })?;
        overlay.handle_comments([comment_key(repo, comment)]);
        Ok(Applied::Done)
    }

    /// Logs a held message once per pass, since a reconciler run again after a rate limit holds it a second time.
    fn hold_message(&self, repo: &RepoId, held: &HeldMessage, summary: &mut PassSummary) -> Outcome<Applied> {
        let entry = (repo.clone(), held.clone());
        if !summary.held_messages.contains(&entry) {
            self.log(&DaemonEvent::MessageHeld { repo, held })?;
            summary.held_messages.push(entry);
        }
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

    fn claim_issue(&self, repo: &RepoId, issue_id: &IssueId, overlay: &mut PassOverlay) -> Outcome<Applied> {
        let project = self.project(repo)?;
        let transition = attempt("claim issue", project.tracker.claim_issue(issue_id))?;
        self.log(&DaemonEvent::IssueClaimed { repo, issue_id, transition: &transition })?;
        overlay.claim_issue(repo, issue_id);
        Ok(Applied::Done)
    }

    fn release_issue(
        &self,
        repo: &RepoId,
        issue_id: &IssueId,
        labels: &[String],
        summary: &mut PassSummary,
    ) -> Outcome<Applied> {
        let project = self.project(repo)?;
        attempt("release issue", project.tracker.release_issue(issue_id, labels))?;
        self.log(&DaemonEvent::IssueReleased { repo, issue_id, removed: labels })?;
        summary.released_issues.push((repo.clone(), issue_id.clone()));
        Ok(Applied::Done)
    }

    /// Claims a reclaimed issue in the overlay too, so dispatch launches no agent on it in the same pass.
    fn move_issue_stage(
        &self,
        repo: &RepoId,
        moved: &StageMove,
        overlay: &mut PassOverlay,
        summary: &mut PassSummary,
    ) -> Outcome<Applied> {
        let StageMove { issue_id, pr_number, cause, to } = moved;
        let project = self.project(repo)?;
        let transition = attempt("move issue stage", project.tracker.set_stage(issue_id, *to))?;
        let event =
            DaemonEvent::IssueMoved { repo, issue_id, pr_number: *pr_number, cause: *cause, transition: &transition };
        self.log(&event)?;
        if *cause == PullRequestEvent::Reopened {
            overlay.claim_issue(repo, issue_id);
        }
        summary.moved_issues.push((repo.clone(), issue_id.clone()));
        Ok(Applied::Done)
    }

    /// Records the verdict in the overlay: dispatch claims a passing issue in this pass, and a failing one leaves the
    /// queue, since triage moved it to Backlog.
    fn triage_issue(&self, repo: &RepoId, issue_id: &IssueId, overlay: &mut PassOverlay) -> Outcome<Applied> {
        let project = self.project(repo)?;
        let backend = attempt("triage issue", (self.deps.decision_model)(&project.config))?;
        let label = repo.to_string();
        let triaged = run_issue_triage(
            project.tracker,
            backend.as_deref(),
            &label,
            issue_id,
            &project.path,
            Some(self.deps.ledger),
        );
        let outcome = attempt("triage issue", triaged)?;
        match outcome {
            IssueTriageOutcome::Ready => overlay.pass_triage(repo, issue_id),
            IssueTriageOutcome::NotReady(_) => overlay.send_back(repo, issue_id),
        }
        self.log(&DaemonEvent::IssueTriaged {
            repo,
            issue_id,
            outcome: &outcome,
            on_fail: project.config.triage.on_fail,
        })?;
        Ok(Applied::Done)
    }

    fn cool_down(
        &self,
        harness: &str,
        reason: &str,
        overlay: &mut PassOverlay,
        summary: &mut PassSummary,
    ) -> Outcome<Applied> {
        let cooldown_ends_at = self.config.default_cooldown_end(self.now_epoch_secs);
        self.record_cooldown(harness, cooldown_ends_at, reason, overlay)?;
        self.log(&DaemonEvent::HarnessRateLimited { harness, cooldown_ends_at, reason })?;
        summary.note_rate_limited(harness);
        Ok(Applied::RateLimited)
    }

    /// Cools the harness down until the limit resets. It returns `Done` rather than `RateLimited`, so the pause's key is
    /// recorded and its line written once, and the reconcilers are not planned again. The pass counts the harness as
    /// rate-limited from the live terminals, not here.
    fn pause_at_usage_limit(&self, pause: &UsageLimitPause, overlay: &mut PassOverlay) -> Outcome<Applied> {
        let harness = &pause.agent.harness;
        let cooldown_ends_at =
            pause.limit.resets_at.unwrap_or_else(|| self.config.default_cooldown_end(self.now_epoch_secs));
        self.record_cooldown(harness, cooldown_ends_at, &pause.limit.notice, overlay)?;
        self.log(&DaemonEvent::AgentPausedAtUsageLimit { pause, cooldown_ends_at })?;
        Ok(Applied::Done)
    }

    fn record_cooldown(&self, harness: &str, until: u64, reason: &str, overlay: &mut PassOverlay) -> Outcome<()> {
        attempt("record harness cooldown", self.deps.ledger.set_harness_cooldown(harness, until, reason))?;
        overlay.cool_down(harness);
        Ok(())
    }

    /// Builds the launch spec of a repair agent on `target`, writing its prompt with the branch's agent marker.
    fn repair_spec(
        &self,
        target: RepairTarget<'_>,
        entry: &PoolEntry,
        snapshot: &WorldSnapshot,
        overlay: &PassOverlay,
        prompt: impl FnOnce(&Path, &AgentMarker) -> String,
    ) -> Outcome<AgentLaunchSpec> {
        let project = self.project(target.repo)?;
        let taken = self.taken_names(snapshot, overlay);
        let servitor = Servitor::for_pull_request(target.pr_number, target.title, &taken);
        let marker = branch_marker(snapshot, project, target.head_ref, target.pr_number);
        Ok(AgentLaunchSpec {
            name: servitor.name,
            title: servitor.title,
            heading: servitor.heading,
            repo: target.repo.clone(),
            harness: entry.harness.clone(),
            model: entry.model.clone(),
            effort: entry.effort.clone(),
            work: AgentWork::Repair { pr_number: target.pr_number },
            prompt: prompt(&target.worktree, &marker),
            environment: agent_environment(project, Role::Implementation, &target.worktree),
            worktree: target.worktree,
            branch: target.head_ref.to_owned(),
            cargo_target_dir: self.cargo_target_dir(project),
            fingerprint: target.fingerprint.clone(),
        })
    }

    fn taken_names(&self, snapshot: &WorldSnapshot, overlay: &PassOverlay) -> BTreeSet<String> {
        let mut names = overlay.taken_terminal_names.clone();
        for term in &snapshot.terminals {
            if !overlay.killed_terminals.contains(&term.address)
                && let Some(name) = &term.name
            {
                names.insert(name.clone());
            }
        }
        names
    }

    fn project(&self, repo: &RepoId) -> Outcome<&ProjectHandle<'_>> {
        let unknown = || Error::Config(format!("{repo} is not a project this pass polls"));
        attempt("find project", self.projects.iter().find(|project| &project.repo == repo).ok_or_else(unknown))
    }

    fn cargo_target_dir(&self, project: &ProjectHandle<'_>) -> Option<PathBuf> {
        project.config.worktree.shared_target_dir.then(|| self.deps.worktrees.shared_target_dir(&project.path))
    }

    fn log(&self, event: &DaemonEvent<'_>) -> Outcome<()> {
        attempt("write daemon log", self.deps.log.record(event))
    }
}

/// Returns what an agent in `role` receives in `project`, its manifest paths resolving against `checkout`.
fn agent_environment(project: &ProjectHandle<'_>, role: Role, checkout: &Path) -> AgentEnvironment {
    AgentEnvironment::for_project(role, &project.repo, checkout, &project.config.agents)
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

fn run_record(spec: &AgentLaunchSpec, issue_id: &IssueId, started_at: u64) -> RunRecord {
    RunRecord {
        repo: spec.repo.to_string(),
        issue_number: issue_id.telemetry_number(),
        harness: spec.harness.clone(),
        model: spec.model.clone(),
        effort: spec.effort.clone(),
        worktree: spec.worktree.display().to_string(),
        branch: spec.branch.clone(),
        started_at: started_at.to_string(),
    }
}

/// Pull request a repair agent works on, and the checkout it works in.
struct RepairTarget<'a> {
    repo: &'a RepoId,
    pr_number: u64,
    title: &'a str,
    head_ref: &'a str,
    worktree: PathBuf,
    fingerprint: &'a Fingerprint,
}

/// Returns the marker of the agent on `branch`, the head of pull request `pr_number` in `project`.
fn branch_marker(snapshot: &WorldSnapshot, project: &ProjectHandle<'_>, branch: &str, pr_number: u64) -> AgentMarker {
    let issues = snapshot
        .projects
        .iter()
        .find(|world| world.repo == project.repo)
        .and_then(|world| world.issues.as_ref())
        .map_or(&[][..], Vec::as_slice);
    BranchWork::on_branch(branch, issues, project.config.tracker.kind, pr_number).marker()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DemiurgePresence {
    Live,
    Absent,
}

fn demiurge_presence(snapshot: &WorldSnapshot, overlay: &PassOverlay) -> DemiurgePresence {
    if is_demiurge_live(snapshot, overlay) { DemiurgePresence::Live } else { DemiurgePresence::Absent }
}

fn is_demiurge_live(snapshot: &WorldSnapshot, overlay: &PassOverlay) -> bool {
    snapshot
        .terminals
        .iter()
        .chain(overlay.launched_agents.iter())
        .filter(|t| !overlay.killed_terminals.contains(&t.address))
        .any(is_demiurge_terminal)
}

fn message_with_demiurge_instruction(message: &str, purpose: &MessagePurpose, demiurge: DemiurgePresence) -> String {
    if demiurge == DemiurgePresence::Absent {
        return message.to_owned();
    }
    match purpose {
        MessagePurpose::CiRepair(_)
        | MessagePurpose::StackSettled(_)
        | MessagePurpose::BranchUpdated(_)
        | MessagePurpose::Conflict(_) => format!("{message} {DEMIURGE_REPORT_INSTRUCTION}"),
        MessagePurpose::Comments(_) => format!("{message}\n\n{DEMIURGE_REPORT_INSTRUCTION}"),
        MessagePurpose::Nudge(_) | MessagePurpose::SpecReview(_) => message.to_owned(),
    }
}

fn format_ci_repair_prompt(
    candidate: &CiRepairCandidate,
    worktree: &Path,
    marker: &AgentMarker,
    demiurge: DemiurgePresence,
) -> String {
    let mut rendered = CI_REPAIR_PROMPT_TEMPLATE
        .replace("{{decisions}}", &DECISIONS_PROMPT.replace("{{issue_arg}}", "<issue>"))
        .replace("{{agent_marker}}", &marker.to_string())
        .replace("{{pr_number}}", &candidate.pr_number.to_string())
        .replace("{{repo}}", &candidate.repo.to_string())
        .replace("{{worktree}}", &worktree.display().to_string())
        .replace("{{branch}}", &candidate.head_ref)
        .replace("{{head_sha}}", &candidate.head_sha)
        .replace("{{workflow_name}}", &candidate.workflow_name)
        .replace("{{run_url}}", &candidate.run_url);
    if demiurge == DemiurgePresence::Live {
        rendered.push_str("\n\n");
        rendered.push_str(DEMIURGE_REPORT_INSTRUCTION);
    }
    rendered
}

fn format_conflict_prompt(
    conflict: &ConflictRepair,
    worktree: &Path,
    marker: &AgentMarker,
    demiurge: DemiurgePresence,
) -> String {
    let mut rendered = CONFLICT_REPAIR_PROMPT_TEMPLATE
        .replace("{{agent_marker}}", &marker.to_string())
        .replace("{{pr_number}}", &conflict.pr_number.to_string())
        .replace("{{repo}}", &conflict.repo.to_string())
        .replace("{{worktree}}", &worktree.display().to_string())
        .replace("{{branch}}", &conflict.head_ref)
        .replace("{{head_sha}}", &conflict.head_sha)
        .replace("{{default_branch}}", &conflict.default_branch)
        .replace("{{default_tip}}", &conflict.default_tip);
    if demiurge == DemiurgePresence::Live {
        rendered.push_str("\n\n");
        rendered.push_str(DEMIURGE_REPORT_INSTRUCTION);
    }
    rendered
}

/// Fills the comments in last, so placeholder-like text a commenter wrote stays as written.
fn format_comment_prompt(batch: &CommentBatch, worktree: &Path, demiurge: DemiurgePresence) -> String {
    let mut rendered = COMMENT_HANDOVER_PROMPT_TEMPLATE
        .replace("{{target}}", &batch.work.describe())
        .replace("{{repo}}", &batch.repo.to_string())
        .replace("{{worktree}}", &worktree.display().to_string())
        .replace("{{branch}}", &batch.branch)
        .replace("{{agent_marker}}", &batch.work.marker().to_string())
        .replace("{{comments}}", &format_comment_entries(&batch.comments));
    if demiurge == DemiurgePresence::Live {
        rendered.push_str("\n\n");
        rendered.push_str(DEMIURGE_REPORT_INSTRUCTION);
    }
    rendered
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use egregore_domain::daemon::CiRepairCandidate;
    use egregore_domain::daemon::comment_handover::AgentMarker;
    use egregore_domain::fingerprint::Fingerprint;
    use egregore_domain::ports::{IssueId, RepoId};

    use super::{DemiurgePresence, format_ci_repair_prompt};

    fn candidate() -> CiRepairCandidate {
        CiRepairCandidate {
            repo: RepoId::parse("acme/app").expect("repo"),
            pr_number: 42,
            title: "Fix".to_owned(),
            head_sha: "abc123".to_owned(),
            head_ref: "egregore/issue-12".to_owned(),
            workflow_name: "CI".to_owned(),
            run_url: "https://ci.example/1".to_owned(),
            failed_at_epoch_secs: 1_700_000_000,
            attempt: 1,
            fingerprint: Fingerprint::parse("fx-abc123").expect("fingerprint"),
        }
    }

    #[test]
    fn repair_prompts_tell_the_agent_to_keep_the_fingerprint_marker_in_the_pull_request_body() {
        let marker = AgentMarker::for_issue(&IssueId::GitHub(12));
        let ci = format_ci_repair_prompt(&candidate(), Path::new("/wt"), &marker, DemiurgePresence::Absent);

        assert!(
            ci.contains(
                "The pull request body ends with an `egregore:fingerprint` marker that `egregore open` wrote. Keep it \
                 whenever you edit the body: without it, egregore stops sending you work on the pull request."
            ),
            "{ci}"
        );
    }

    #[test]
    fn ci_repair_prompt_reserves_egregore_ask_for_functional_questions() {
        let candidate = candidate();

        let prompt = format_ci_repair_prompt(
            &candidate,
            Path::new("/wt/issue-12"),
            &AgentMarker::for_issue(&IssueId::GitHub(12)),
            DemiurgePresence::Absent,
        );
        assert!(!prompt.contains("hc send egregore-demiurge"), "{prompt}");

        let with_demiurge = format_ci_repair_prompt(
            &candidate,
            Path::new("/wt/issue-12"),
            &AgentMarker::for_issue(&IssueId::GitHub(12)),
            DemiurgePresence::Live,
        );
        assert!(with_demiurge.contains("hc send egregore-demiurge"), "{with_demiurge}");

        let decide = prompt
            .find("Decide implementation, tooling, and verification choices yourself")
            .expect("agent decides by default");
        let ask = prompt
            .find("`egregore ask <issue> --question ... --why ... --option ... --option ... --recommendation ... --context ...` only when")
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
    fn ci_repair_prompt_treats_review_size_limits_as_hold_reasons_never_targets() {
        let prompt = format_ci_repair_prompt(
            &candidate(),
            Path::new("/wt/issue-12"),
            &AgentMarker::for_issue(&IssueId::GitHub(12)),
            DemiurgePresence::Absent,
        );

        assert!(
            prompt.contains(
                "Review triage size limits, `max_diff_lines` and the decision model's context, are hold reasons for the \
                 maintainer, not targets. Never split, trim, compress, or restack a change to fit them, and never \
                 propose doing so."
            ),
            "{prompt}"
        );
    }
}
