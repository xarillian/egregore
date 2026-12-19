//! Applies primitive effects emitted by pure reconcilers while isolating failures per `(reconciler, repo)`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use egregore_domain::daemon::comment_handover::{AgentMarker, BranchWork};
use egregore_domain::daemon::effect::{LaunchIntent, MessagePurpose, StackOutcome};
use egregore_domain::daemon::roles::{PoolEntry, Role};
use egregore_domain::daemon::stall::{StallReport, UsageLimitPause};
use egregore_domain::daemon::world::{PassOverlay, WorldSnapshot};
use egregore_domain::daemon::{CiRepairCandidate, DispatchPlan};
use egregore_domain::daemon_log::{AgentTerminal, DaemonEvent};
use egregore_domain::demiurge::is_demiurge_terminal;
use egregore_domain::environment::{AgentEnvironment, AgentsConfig};
use egregore_domain::error::Result;
use egregore_domain::fingerprint::Fingerprint;
use egregore_domain::ports::{
    AgentLaunchSpec, AgentStage, AgentWork, IssueId, JobLog, LaunchOutcome, RepoId, RunRecord, TabNaming,
};
use egregore_domain::servitor::Servitor;
use egregore_domain::spec::extract_spec;

use super::{IssueKickoff, PassSummary, ProjectHandle};
use crate::demiurge::DEMIURGE_REPORT_INSTRUCTION;
use crate::prompts::{
    DemiurgePresence, assemble_ci_repair_prompt, assemble_comment_handover_prompt, assemble_conflict_repair_prompt,
};
use crate::spec_folder::{SpecFile, SpecFolder};

use super::{Applied, Executor, Outcome, attempt};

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
    pub(super) fn launch_agent(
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
                let logs = self.failed_job_logs(candidate)?;
                self.repair_spec(target, entry, snapshot, overlay, |worktree, marker| {
                    assemble_ci_repair_prompt(candidate, worktree, marker, &logs, demiurge)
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
                    prompt: assemble_comment_handover_prompt(batch, checkout, demiurge),
                    worktree: checkout.clone(),
                    branch: batch.branch.clone(),
                    cargo_target_dir: self.cargo_target_dir(project),
                    environment: agent_environment(&self.config.agents, project, Role::Implementation, checkout),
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
                    assemble_conflict_repair_prompt(conflict, worktree, marker, demiurge)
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
    pub(super) fn issue_agent(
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
        // Review passes stay tied to the demiurge, which checks that they ran before calling a pull request ready.
        let review_passes = if self.config.demiurge.is_some() {
            project.config.review.effective_passes(issue.priority, &issue.labels)
        } else {
            Vec::new()
        };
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
            environment: agent_environment(&self.config.agents, project, Role::of_stage(stage), &worktree),
            worktree,
            branch,
            cargo_target_dir: self.cargo_target_dir(project),
            fingerprint,
        })
    }

    /// Returns `worktree` once it carries `fingerprint`. A worktree without a fingerprint, such as one this launch
    /// created, takes it. One carrying other work refuses the launch, so no agent starts beside work that is not its own.
    pub(super) fn record_issue_run(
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

    pub(super) fn message_agent(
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
    pub(super) fn stop_agent(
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

    pub(super) fn cool_down(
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
    pub(super) fn pause_at_usage_limit(&self, pause: &UsageLimitPause, overlay: &mut PassOverlay) -> Outcome<Applied> {
        let harness = &pause.agent.harness;
        let cooldown_ends_at =
            pause.limit.resets_at.unwrap_or_else(|| self.config.default_cooldown_end(self.now_epoch_secs));
        self.record_cooldown(harness, cooldown_ends_at, &pause.limit.notice, overlay)?;
        self.log(&DaemonEvent::AgentPausedAtUsageLimit { pause, cooldown_ends_at })?;
        Ok(Applied::Done)
    }

    pub(super) fn record_cooldown(
        &self,
        harness: &str,
        until: u64,
        reason: &str,
        overlay: &mut PassOverlay,
    ) -> Outcome<()> {
        attempt("record harness cooldown", self.deps.ledger.set_harness_cooldown(harness, until, reason))?;
        overlay.cool_down(harness);
        Ok(())
    }

    /// Reads the failed job log tails for `candidate`, logging a failure as one `daemon.log` line and falling back to
    /// an empty list so the repair still launches with the run URL alone.
    fn failed_job_logs(&self, candidate: &CiRepairCandidate) -> Outcome<Vec<JobLog>> {
        let Some(run_id) = candidate.run_id else {
            return Ok(Vec::new());
        };
        let project = self.project(&candidate.repo)?;
        match project.forge.failed_job_logs(run_id) {
            Ok(logs) => Ok(logs),
            Err(error) => {
                self.log(&DaemonEvent::CallFailed {
                    repo: Some(&candidate.repo),
                    call: "read CI job logs",
                    error: &error,
                })?;
                Ok(Vec::new())
            }
        }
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
            environment: agent_environment(&self.config.agents, project, Role::Implementation, &target.worktree),
            worktree: target.worktree,
            branch: target.head_ref.to_owned(),
            cargo_target_dir: self.cargo_target_dir(project),
            fingerprint: target.fingerprint.clone(),
        })
    }

    pub(super) fn taken_names(&self, snapshot: &WorldSnapshot, overlay: &PassOverlay) -> BTreeSet<String> {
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
}

fn agent_environment(
    machine: &AgentsConfig,
    project: &ProjectHandle<'_>,
    role: Role,
    checkout: &Path,
) -> AgentEnvironment {
    AgentEnvironment::for_project(role, &project.repo, checkout, machine, &project.config.agents)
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
