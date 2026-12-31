//! Effects that start, message, stop, or cool down agents, and the launch specs and prompts they carry.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use egregore_factory_rules::daemon::comment_handover::{AgentMarker, BranchWork, CommentSignature};
use egregore_factory_rules::daemon::conflict_handover::ConflictRepair;
use egregore_factory_rules::daemon::effect::{
    EffectKey, EffectKind, Intent, LaunchIntent, MessagePurpose, ReplacedWork, SpecDenial, StackOutcome,
    WithdrawalCause, issue_subject,
};
use egregore_factory_rules::daemon::reconciler::BoardMail;
use egregore_factory_rules::daemon::repair_fingerprint::RepairFingerprint;
use egregore_factory_rules::daemon::roles::{PoolEntry, Role};
use egregore_factory_rules::daemon::stall::UsageLimitPause;
use egregore_factory_rules::daemon::world::{PULL_REQUEST_LABEL, PassOverlay, WorldSnapshot};
use egregore_factory_rules::daemon::{CiRepairCandidate, DispatchPlan, FailedCheck, RepairCause};
use egregore_factory_rules::daemon_log::DaemonEvent;
use egregore_factory_rules::environment::AgentEnvironment;
use egregore_factory_rules::error::Error;
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{
    AgentLaunchSpec, AgentObservation, AgentStage, AgentWork, ArchonActivity, ArchonMailbox, ArchonWorktree,
    ChosenIssue, Cooldown, GuardedFiles, IssueId, JobLog, LaunchOutcome, LaunchRoom, Letter, PullRequestMail, RepoId,
    RunWork, StallOutcome,
};
use egregore_factory_rules::templates::COMMENT_SIGNATURE;

use super::{Applied, Executor, Failure, Outcome, PassSummary, ProjectHandle, attempt};
use crate::prompts::{
    AdversarialReview, KickoffContext, assemble_ci_repair_prompt, assemble_comment_handover_prompt,
    assemble_conflict_repair_prompt, assemble_kickoff_prompt, assemble_spec_prompt,
};
use crate::servitor::Servitor;

impl Executor<'_> {
    pub(super) fn launch_agent(
        &self,
        intent: &Intent,
        launch: &LaunchIntent,
        snapshot: &WorldSnapshot,
        overlay: &mut PassOverlay,
        summary: &mut PassSummary,
    ) -> Outcome<Applied> {
        let launched = self.start_agent(intent, launch, snapshot, overlay, summary);
        if let (Err(_) | Ok(Applied::NotStarted), LaunchIntent::Review(launch)) = (&launched, launch) {
            self.record_failed_reviewer_start(launch, overlay)?;
        }
        launched
    }

    fn start_agent(
        &self,
        intent: &Intent,
        launch: &LaunchIntent,
        snapshot: &WorldSnapshot,
        overlay: &mut PassOverlay,
        summary: &mut PassSummary,
    ) -> Outcome<Applied> {
        let spec = match launch {
            LaunchIntent::Spec(plan) => self.issue_agent(plan, AgentStage::Spec, None, None, snapshot, overlay)?,
            LaunchIntent::Respec { plan, denial } => {
                self.issue_agent(plan, AgentStage::Spec, Some(denial), None, snapshot, overlay)?
            }
            LaunchIntent::Review(launch) if self.has_moved_on(&launch.review)? => return Ok(Applied::Deferred),
            LaunchIntent::Review(launch) => self.reviewer(launch, snapshot, overlay)?,
            LaunchIntent::Implement(plan) | LaunchIntent::AfterReview { plan, .. } => {
                self.issue_agent(plan, AgentStage::Implement, None, None, snapshot, overlay)?
            }
            LaunchIntent::HandOver { plan, spec_agents } => {
                for address in spec_agents {
                    attempt("close spec agent", self.deps.launcher.kill_and_remove(address))?;
                    self.end_run(address, "spec handed over")?;
                }
                overlay.close_terminals(spec_agents);
                self.issue_agent(plan, AgentStage::Implement, None, None, snapshot, overlay)?
            }
            LaunchIntent::CiRepair { candidate, checkout, entry } => {
                let target = RepairTarget {
                    repo: &candidate.repo,
                    pr_number: candidate.pr_number,
                    title: &candidate.title,
                    head_ref: &candidate.head_ref,
                    issue: candidate.issue.as_ref(),
                };
                let Some(site) = self.open_repair_site(&target, &candidate.fingerprint, checkout.as_deref())? else {
                    return Ok(Applied::Deferred);
                };
                let logs = self.failed_job_logs(candidate)?;
                self.repair_spec(&target, site, entry, snapshot, overlay, |worktree, signature| {
                    assemble_ci_repair_prompt(candidate, worktree, signature, &logs)
                })?
            }
            LaunchIntent::Comments { batch, checkout, entry } => {
                let project = self.project(&batch.repo)?;
                let checkout = &self.fingerprint_worktree(checkout, &batch.fingerprint)?;
                let taken = self.taken_names(snapshot, overlay);
                let issue = issue_of(&batch.work);
                let (work, servitor) = match &batch.work {
                    BranchWork::Issue { issue, .. } => {
                        (AgentWork::Implement(issue.clone()), Servitor::for_issue(issue, &batch.title, &taken))
                    }
                    BranchWork::PullRequest(number) => (
                        AgentWork::Repair { pr_number: *number },
                        Servitor::for_pull_request(*number, &batch.title, &taken),
                    ),
                };
                let signature = sign_as(snapshot, project, entry, batch.work.marker());
                let prompt = assemble_comment_handover_prompt(batch, checkout, &signature);
                let checkout = AgentCheckout {
                    worktree: checkout.clone(),
                    branch: batch.branch.clone(),
                    fingerprint: Some(batch.fingerprint.clone()),
                    issue,
                };
                self.launch_spec(project, servitor, entry, &work, prompt, checkout)?
            }
            LaunchIntent::ConflictRepair { conflict, entry } => {
                let target = RepairTarget {
                    repo: &conflict.repo,
                    pr_number: conflict.pr_number,
                    title: &conflict.title,
                    head_ref: &conflict.head_ref,
                    issue: conflict.issue.as_ref(),
                };
                let site = self.open_repair_site(&target, &conflict.fingerprint, conflict.checkout.as_deref())?;
                let Some(site) = site else {
                    return Ok(Applied::Deferred);
                };
                // Before the launch, so the new sandbox mounts what this writes.
                self.bring_before_launch(conflict, &site.worktree)?;
                self.repair_spec(&target, site, entry, snapshot, overlay, |worktree, signature| {
                    assemble_conflict_repair_prompt(conflict, worktree, signature)
                })?
            }
            LaunchIntent::Resume { stalled, .. } if overlay.harnesses_not_resuming.contains(&stalled.run.harness) => {
                // A harness that hangs uses up its whole start timeout, so try it once in each pass.
                return Ok(Applied::Deferred);
            }
            LaunchIntent::Resume { stalled, work, title, issue, worktree, branch, entry } => {
                self.close_stalled(stalled, snapshot, overlay)?;
                let checkout = AgentCheckout {
                    worktree: worktree.clone(),
                    branch: branch.clone(),
                    fingerprint: Some(self.stalled_fingerprint(stalled)?),
                    issue: issue.as_ref().map(ToString::to_string),
                };
                self.resumed_agent(stalled, work, title, checkout, entry, &self.taken_names(snapshot, overlay))?
            }
            LaunchIntent::Replace(replacement) => {
                self.close_stalled(&replacement.stalled, snapshot, overlay)?;
                let Some(spec) = self.replacing_agent(replacement, snapshot, overlay)? else {
                    return Ok(Applied::Deferred);
                };
                spec
            }
        };

        if spec.environment.declared.is_unconfigured()
            && let Some(role) = Role::ALL.into_iter().find(|r| r.as_str() == spec.environment.profile_label)
        {
            self.log(&DaemonEvent::RoleWithoutContext { repo: Some(&spec.repo), role: &role })?;
        }
        // Making the worktree and the prompt can take long enough for the operator to change their mind.
        if self.is_overruled(intent, overlay)? {
            return Ok(Applied::Overruled);
        }
        // Reserve the servitor name before launching: a rate-limited terminal may stay registered under that handle.
        overlay.reserve_terminal_name(spec.name.clone());
        let terminal_address = match attempt("launch agent", self.deps.launcher.launch(&spec))? {
            LaunchOutcome::Launched { terminal_address, .. } => terminal_address,
            LaunchOutcome::RateLimited { reason } => {
                if matches!(launch, LaunchIntent::Replace(_) | LaunchIntent::Review(_)) {
                    self.close_refused(&spec.name)?;
                }
                return self.cool_down(&spec.harness, &reason, overlay, summary);
            }
            LaunchOutcome::NotStarted { reason } => {
                // A harness that hangs uses up its whole start timeout, so launch nothing more on it in this pass.
                overlay.fail_start(&spec.harness);
                let error = &Error::Config(reason);
                self.log(&DaemonEvent::CallFailed { repo: Some(&spec.repo), call: "launch agent", error })?;
                return Ok(Applied::NotStarted);
            }
            LaunchOutcome::NotResumed { reason, cause } => {
                return self.follow_failed_resume(launch, &reason, cause, overlay);
            }
        };

        let started = self.deps.ledger.record_run_start(&launched_run(&spec, &terminal_address), self.now_epoch_secs);
        self.log(&DaemonEvent::Changed { change: &attempt("record run start", started)? })?;
        match launch {
            LaunchIntent::Spec(plan)
            | LaunchIntent::Implement(plan)
            | LaunchIntent::HandOver { plan, .. }
            | LaunchIntent::Respec { plan, .. } => {
                self.record_issue_run(plan, &spec, terminal_address, overlay, summary)?;
            }
            LaunchIntent::CiRepair { candidate, .. } => {
                self.record_repair_attempt(candidate)?;
                overlay.add_agent(&spec, terminal_address);
                summary.repaired_prs.push(candidate.pr_number);
            }
            LaunchIntent::Comments { batch, .. } => {
                self.record_comments(batch, overlay)?;
                overlay.add_agent(&spec, terminal_address);
            }
            LaunchIntent::ConflictRepair { .. } => overlay.add_agent(&spec, terminal_address),
            LaunchIntent::Review(launch) => {
                self.record_reviewer_start(launch, &terminal_address, overlay)?;
                overlay.add_agent(&spec, terminal_address);
            }
            LaunchIntent::AfterReview { plan, review } => {
                self.record_issue_run(plan, &spec, terminal_address, overlay, summary)?;
                self.record_review_delivery(review, overlay)?;
            }
            LaunchIntent::Resume { stalled, .. } => {
                overlay.add_agent(&spec, terminal_address);
                self.end_stall(stalled, StallOutcome::Resumed, overlay)?;
            }
            LaunchIntent::Replace(replacement) => {
                match &replacement.work {
                    ReplacedWork::Issue { plan, .. } => {
                        self.record_issue_run(plan, &spec, terminal_address, overlay, summary)?;
                    }
                    ReplacedWork::PullRequest { .. } => overlay.add_agent(&spec, terminal_address),
                }
                self.end_stall(&replacement.stalled, StallOutcome::Replaced, overlay)?;
            }
        }
        Ok(Applied::Done)
    }

    /// Builds the launch of a spec or implementing agent in the issue's worktree, its prompt carrying the description
    /// as the tracker holds it now, `denial` for a spec agent that revises a denied spec, and the `earlier_agent` section
    /// for one that takes over from a stalled agent.
    pub(super) fn issue_agent(
        &self,
        plan: &DispatchPlan,
        stage: AgentStage,
        denial: Option<&SpecDenial>,
        earlier_agent: Option<&str>,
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
        let priority = project.config.labels.priority(issue.priority);
        let review_passes = project.config.review.effective_passes(&plan.entry.harness, priority, &issue.labels);
        let spec_ref = match stage {
            AgentStage::Spec if denial.is_none() => None,
            AgentStage::Spec | AgentStage::Implement | AgentStage::Review | AgentStage::Repair => {
                self.stored_spec(&issue.repo, &issue.issue_id)?
            }
        };
        let reviews_so_far = self.reviews_so_far(issue, &project.config.adversarial_review)?;
        let signature = sign_as(snapshot, project, &plan.entry, AgentMarker::for_issue(&issue.issue_id));
        let kickoff = KickoffContext {
            repo: &issue.repo,
            issue_id: &issue.issue_id,
            title: &issue.title,
            description: &description,
            worktree: &worktree,
            branch: &branch,
            default_branch: &project.config.default_branch,
            review_passes: &review_passes,
            spec_ref: spec_ref.as_ref().map(|(reference, body)| (reference.as_str(), body.as_str())),
            denial,
            earlier_agent,
            adversarial_review: match &reviews_so_far {
                Some(reviews) => AdversarialReview::TakenOver(reviews),
                None if project.config.adversarial_review.enabled => AdversarialReview::On,
                None => AdversarialReview::Off,
            },
            signature: &signature,
        };
        let (work, prompt) = match stage {
            AgentStage::Spec => (AgentWork::Spec(issue.issue_id.clone()), assemble_spec_prompt(&kickoff)),
            AgentStage::Implement | AgentStage::Review | AgentStage::Repair => {
                (AgentWork::Implement(issue.issue_id.clone()), assemble_kickoff_prompt(&kickoff))
            }
        };
        let servitor = Servitor::for_issue(&issue.issue_id, &issue.title, &self.taken_names(snapshot, overlay));
        let checkout =
            AgentCheckout { worktree, branch, fingerprint: Some(fingerprint), issue: Some(issue.issue_id.to_string()) };
        self.launch_spec(project, servitor, &plan.entry, &work, prompt, checkout)
    }

    /// Returns the reference and the text of the latest spec for `issue_id`.
    pub(super) fn stored_spec(&self, repo: &RepoId, issue_id: &IssueId) -> Outcome<Option<(String, String)>> {
        let latest = attempt("read stored spec", self.deps.specs.latest_spec(repo, issue_id, None))?;
        Ok(latest.map(|spec| (format!("{} rev {}", spec.id, spec.revision), spec.body)))
    }

    /// Posts `issue_id`'s latest spec on the board for the operator to rule on.
    pub(super) fn send_spec_to_operator(&self, repo: &RepoId, issue_id: &IssueId) -> Outcome<Applied> {
        let latest = self.deps.specs.latest_spec(repo, issue_id, None);
        if let Some(spec) = attempt("read stored spec", latest)? {
            let why = if self.config.aeon.is_none() {
                "No aeon is configured to review it."
            } else {
                "`[spec] approval` is `operator`, so only you approve it."
            };
            let sent = self.deps.specs.send_spec_to_operator(&spec, "factory", why, self.now_epoch_secs);
            attempt("post spec", sent)?;
            self.log(&DaemonEvent::SpecSentToOperator { repo, issue_id })?;
        }
        Ok(Applied::Done)
    }

    /// Takes the spec in `thread` off the board and says why there. The spec of an issue that the pass did not list stays
    /// while the tracker still offers the issue, because a listing can leave out an open one.
    pub(super) fn withdraw_spec(&self, repo: &RepoId, thread: &str, cause: &WithdrawalCause) -> Outcome<Applied> {
        let why = match cause {
            WithdrawalCause::ClaimedAgain => {
                "The issue was claimed again after this spec, so its new claim gets a spec of its own."
            }
            WithdrawalCause::Unlisted(issue_id) => {
                if self.offers_issue(repo, issue_id)? {
                    return Ok(Applied::Done);
                }
                self.forget_review_requests(repo, issue_id)?;
                "The issue closed or no longer passes `[pickup]`, so no agent will build this spec."
            }
        };
        attempt("withdraw spec", self.deps.board.withdraw_spec(thread, why, self.now_epoch_secs))?;
        Ok(Applied::Done)
    }

    /// Returns whether `issue_id` is open and either passes `[pickup]` or was added by the operator.
    fn offers_issue(&self, repo: &RepoId, issue_id: &IssueId) -> Outcome<bool> {
        let tracker = self.project(repo)?.tracker;
        let asked = BTreeSet::from([issue_id.clone()]);
        let chosen = attempt("read issue choices", self.deps.ledger.chosen_issues())?;
        if chosen.get(&(repo.clone(), issue_id.clone())).is_some_and(ChosenIssue::is_in_queue) {
            return Ok(!attempt("read issue", tracker.find_issues(&asked))?.issues.is_empty());
        }
        Ok(!attempt("read issue", tracker.issues_passing_pickup(&asked))?.is_empty())
    }

    /// Forgets that an aeon was asked about the specs of `issue_id`, so the live one is asked again if the issue reopens
    /// under the same claim.
    fn forget_review_requests(&self, repo: &RepoId, issue_id: &IssueId) -> Outcome<()> {
        let (kind, subject) = (EffectKind::SpecReviewRequest, issue_subject(repo, issue_id));
        for asked in attempt("read spec review requests", self.deps.ledger.applied_effects(kind, &subject))? {
            let request = EffectKey { kind, subject: subject.clone(), event: asked.event };
            attempt("forget spec review request", self.deps.ledger.forget_effect(&request))?;
        }
        Ok(())
    }

    /// Records the run of a launched issue agent and counts its issue as launched in this pass.
    pub(super) fn record_issue_run(
        &self,
        plan: &DispatchPlan,
        spec: &AgentLaunchSpec,
        terminal_address: String,
        overlay: &mut PassOverlay,
        summary: &mut PassSummary,
    ) -> Outcome<()> {
        if let Some(fingerprint) = &spec.fingerprint {
            overlay.mint(&plan.issue.repo, &plan.issue.issue_id, fingerprint.clone());
        }
        overlay.add_agent(spec, terminal_address);
        summary.launched.push(plan.clone());
        Ok(())
    }

    pub(super) fn message_agent(
        &self,
        terminal: &str,
        purpose: &MessagePurpose,
        overlay: &mut PassOverlay,
        summary: &mut PassSummary,
    ) -> Outcome<Applied> {
        if let MessagePurpose::Conflict(conflict) = purpose
            && let Some(worktree) = &conflict.checkout
            && let GuardedFiles::NeedsNewSandbox(paths) = self.bring_guarded_files(conflict, worktree)?
        {
            return self.replace_sandbox(conflict, terminal, &paths, overlay);
        }
        attempt("send message to agent", self.deps.launcher.send(terminal, &purpose.message()))?;
        if !matches!(purpose, MessagePurpose::SpecReview(_)) {
            overlay.message_terminal(terminal);
        }
        self.record_hand_over(purpose, overlay, summary)?;
        match purpose {
            MessagePurpose::CiRepair { candidate, .. } => {
                let CiRepairCandidate { repo, pr_number, cause, .. } = candidate.as_ref();
                let pr_number = *pr_number;
                self.log(&match cause {
                    RepairCause::Check(FailedCheck { workflow_name, run_url, .. }) => DaemonEvent::RepairMessaged {
                        repo,
                        pr_number,
                        terminal,
                        workflow_name,
                        failed_run_url: run_url,
                    },
                    RepairCause::SentBack(verdict) => {
                        DaemonEvent::VerdictHandedOver { repo, pr_number, terminal, verdict }
                    }
                })?;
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
            MessagePurpose::Comments { batch, .. } => {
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
            MessagePurpose::SpecDenied(denial) => {
                self.log(&DaemonEvent::SpecDenialMessaged { denial, terminal })?;
            }
            MessagePurpose::Verdict(notice) => {
                self.log(&DaemonEvent::VerdictHandedOver {
                    repo: &notice.repo,
                    pr_number: notice.pr_number,
                    terminal,
                    verdict: &notice.status.verdict,
                })?;
            }
            MessagePurpose::ReviewOutcome(outcome) => {
                self.log(&DaemonEvent::ReviewOutcomeMessaged { id: &outcome.review.id, terminal })?;
            }
            MessagePurpose::BoardMail(mail) => self.record_letters(mail, terminal)?,
            // Remove the request rather than mark it resumed, so a stop that lands now asks the agent again.
            MessagePurpose::Continue(agent) => {
                attempt("clear stop request", self.deps.ledger.clear_stop_request(terminal))?;
                self.log(&DaemonEvent::AgentToldToContinue { agent })?;
            }
        }
        Ok(Applied::Done)
    }

    /// Queues `purpose`'s message on pull request `pr_number` for the archon that owns its branch, and records it as a
    /// message to a servitor is.
    pub(super) fn mail_archon(
        &self,
        owned: &ArchonWorktree,
        purpose: &MessagePurpose,
        overlay: &mut PassOverlay,
        summary: &mut PassSummary,
    ) -> Outcome<Applied> {
        let (Some(archons), Some(pr_number)) = (self.deps.archons, purpose.pull_request()) else {
            return Ok(Applied::Deferred);
        };
        let ArchonWorktree { repo, archon, path, .. } = owned;
        if let MessagePurpose::Conflict(conflict) = purpose
            && !self.bring_for_archon(archons, conflict, owned)?
        {
            return Ok(Applied::Deferred);
        }
        let mail = PullRequestMail {
            archon: archon.to_owned(),
            repo: repo.clone(),
            pr_number,
            event: purpose.event(),
            title: format!("Your pull request {repo}#{pr_number}, in {}", path.display()),
            body: purpose.message(),
        };
        attempt("queue work for an archon", archons.queue(&mail, self.now_epoch_secs))?;
        overlay.mail_pull_request(repo, pr_number);
        self.record_hand_over(purpose, overlay, summary)?;
        self.log(&DaemonEvent::ArchonMailed { archon, pr_number, purpose })?;
        Ok(Applied::Done)
    }

    /// Brings the guarded files into the worktree `owned`, and returns whether they are there. While the archon is
    /// occupied, nothing is written under its hands. The terminal of one whose sandbox lacks a mount the merge needs is
    /// closed, so a later pass finds the worktree free.
    fn bring_for_archon(
        &self,
        archons: &dyn ArchonMailbox,
        conflict: &ConflictRepair,
        owned: &ArchonWorktree,
    ) -> Outcome<bool> {
        let ArchonWorktree { archon, path, .. } = owned;
        if attempt("read archon activity", archons.activity(archon))? == ArchonActivity::Occupied {
            return Ok(false);
        }
        let GuardedFiles::NeedsNewSandbox(paths) = self.bring_guarded_files(conflict, path)? else {
            return Ok(true);
        };
        let left = attempt("close the terminal of an archon", archons.close_terminal(archon))?;
        if left == ArchonActivity::Resting {
            self.log(&DaemonEvent::ArchonSandboxReplaced { conflict, archon, paths: &paths })?;
        }
        Ok(false)
    }

    /// Records in the ledger that an agent got `purpose`, so that no later pass hands it over again.
    fn record_hand_over(
        &self,
        purpose: &MessagePurpose,
        overlay: &mut PassOverlay,
        summary: &mut PassSummary,
    ) -> Outcome<()> {
        match purpose {
            MessagePurpose::CiRepair { candidate, .. } => {
                self.record_repair_attempt(candidate)?;
                summary.repaired_prs.push(candidate.pr_number);
                Ok(())
            }
            MessagePurpose::Comments { batch, .. } => self.record_comments(batch, overlay),
            MessagePurpose::Verdict(notice) => self.record_handed_over_verdict(notice),
            MessagePurpose::ReviewOutcome(outcome) => self.record_review_delivery(&outcome.review.id, overlay),
            MessagePurpose::Nudge(_)
            | MessagePurpose::StackSettled(_)
            | MessagePurpose::BranchUpdated(_)
            | MessagePurpose::Conflict(_)
            | MessagePurpose::SpecReview(_)
            | MessagePurpose::SpecDenied(_)
            | MessagePurpose::BoardMail(_)
            | MessagePurpose::Continue(_) => Ok(()),
        }
    }

    /// Writes the default branch's guarded files into `worktree` before its agent merges, and logs them.
    fn bring_guarded_files(&self, conflict: &ConflictRepair, worktree: &Path) -> Outcome<GuardedFiles> {
        let brought =
            self.deps.worktrees.bring_guarded_files(worktree, &conflict.default_branch, &conflict.default_tip);
        let brought = attempt("bring guarded files", brought)?;
        if let GuardedFiles::Brought(paths) = &brought
            && !paths.is_empty()
        {
            self.log(&DaemonEvent::GuardedFilesBrought { conflict, paths })?;
        }
        Ok(brought)
    }

    /// Brings the guarded files into a worktree no agent runs in yet, so a sandbox there is one that should be gone.
    fn bring_before_launch(&self, conflict: &ConflictRepair, worktree: &Path) -> Outcome<()> {
        let GuardedFiles::NeedsNewSandbox(paths) = self.bring_guarded_files(conflict, worktree)? else {
            return Ok(());
        };
        let error = Error::Validation(format!(
            "a sandbox still runs on {} and does not mount {} read-only",
            worktree.display(),
            paths.join(", ")
        ));
        Err(Failure { call: "bring guarded files", error })
    }

    /// Closes an agent whose sandbox lacks a mount the merge needs. Nothing is recorded against the hand-over, so the
    /// next pass launches an agent whose sandbox has it.
    fn replace_sandbox(
        &self,
        conflict: &ConflictRepair,
        terminal: &str,
        paths: &[String],
        overlay: &mut PassOverlay,
    ) -> Outcome<Applied> {
        attempt("close agent to replace its sandbox", self.deps.launcher.kill_and_remove(terminal))?;
        self.end_run(terminal, "sandbox lacks a mount")?;
        overlay.close_terminals(&[terminal.to_owned()]);
        self.log(&DaemonEvent::SandboxReplaced { conflict, terminal, paths })?;
        Ok(Applied::Deferred)
    }

    /// Records each letter of `mail` as heard by all its addressees, so that no agent hears it again.
    fn record_letters(&self, mail: &BoardMail, terminal: &str) -> Outcome<()> {
        mail.letters.iter().try_for_each(|letter| self.record_letter(&mail.repo, letter, terminal))
    }

    fn record_letter(&self, repo: &RepoId, letter: &Letter, reader: &str) -> Outcome<()> {
        for key in letter.keys() {
            attempt("record board news", self.deps.ledger.record_effect(&key, self.now_epoch_secs))?;
        }
        self.log(&DaemonEvent::LetterDelivered { repo: Some(repo), terminal: reader, letter })
    }

    /// Queues `letter` for `archon`, and records it as heard.
    pub(super) fn mail_letter(&self, repo: &RepoId, archon: &str, letter: &Letter) -> Outcome<Applied> {
        let Some(archons) = self.deps.archons else {
            return Ok(Applied::Deferred);
        };
        attempt("queue a mention for an archon", archons.queue_letter(archon, letter, self.now_epoch_secs))?;
        self.record_letter(repo, letter, archon)?;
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
        let cooled = self.deps.runtime_state.set_harness_cooldown(harness, cooldown_ends_at);
        attempt("record harness cooldown", cooled)?;
        overlay.cool_down(harness, cooldown_ends_at);
        self.log(&DaemonEvent::HarnessRateLimited { harness, cooldown_ends_at, reason })?;
        summary.note_rate_limited(harness);
        Ok(Applied::RateLimited)
    }

    /// Cools the harness down until the limit resets. It returns `Done` rather than `RateLimited`, so the pause's key is
    /// recorded and its line written once, and the reconcilers are not planned again. The pass counts the harness as
    /// rate-limited from the live terminals, not here.
    ///
    /// Does nothing when the operator ended the harness's cooldown after the agent went to rest. The pass can have read
    /// the ledger before that end.
    pub(super) fn pause_at_usage_limit(&self, pause: &UsageLimitPause, overlay: &mut PassOverlay) -> Outcome<Applied> {
        let harness = &pause.agent.harness;
        let cooldown_ends_at =
            pause.limit.resets_at.unwrap_or_else(|| self.config.default_cooldown_end(self.now_epoch_secs));
        let cooldown = Cooldown { harness: harness.clone(), model: None, until: cooldown_ends_at };
        let cooled = self.deps.runtime_state.set_cooldown_unless_ended(&cooldown, pause.rested_at);
        if !attempt("record harness cooldown", cooled)? {
            return Ok(Applied::Done);
        }
        overlay.cool_down(harness, cooldown_ends_at);
        self.log(&DaemonEvent::AgentPausedAtUsageLimit { pause, cooldown_ends_at })?;
        Ok(Applied::Done)
    }

    /// Reads the failed job log tails for `candidate`, logging a failure as one `daemon.log` line and falling back to
    /// an empty list so the repair still launches with the run URL alone.
    fn failed_job_logs(&self, candidate: &CiRepairCandidate) -> Outcome<Vec<JobLog>> {
        let RepairCause::Check(FailedCheck { run_id: Some(run_id), .. }) = candidate.cause else {
            return Ok(Vec::new());
        };
        let project = self.project(&candidate.repo)?;
        let logs = project.forge.failed_job_logs(run_id);
        let logs = self.deps.tolerate(Some(&candidate.repo), "read CI job logs", logs);
        Ok(attempt("write daemon log", logs)?.unwrap_or_default())
    }

    /// Returns where the repair of `target` runs once its worktree carries `fingerprint`: the existing `checkout`, or a
    /// `pr-<number>` worktree at the pull request's pushed head. Stores a new fingerprint before it opens the worktree,
    /// and uses the one the ledger returns.
    ///
    /// Logs a worktree that does not open and returns `None`, so that one refused branch does not hold up the repairs of
    /// the other pull requests.
    pub(super) fn open_repair_site(
        &self,
        target: &RepairTarget<'_>,
        fingerprint: &RepairFingerprint,
        checkout: Option<&Path>,
    ) -> Outcome<Option<RepairSite>> {
        let fingerprint = match fingerprint {
            RepairFingerprint::Stored(stored) => stored.clone(),
            RepairFingerprint::New(minted) => {
                let recorded = self.deps.ledger.record_pull_request_fingerprint(target.repo, target.pr_number, minted);
                attempt("record pull request fingerprint", recorded)?
            }
        };
        let worktree = match checkout {
            Some(existing) => existing.to_path_buf(),
            None => {
                let project = self.project(target.repo)?;
                let slug = format!("pr-{}", target.pr_number);
                let opened = self.deps.worktrees.open_for_pull_request(&project.path, &slug, target.head_ref);
                let opened = self.deps.tolerate(Some(target.repo), "open worktree", opened);
                let Some(opened) = attempt("write daemon log", opened)? else {
                    return Ok(None);
                };
                opened
            }
        };
        Ok(Some(RepairSite { worktree: self.fingerprint_worktree(&worktree, &fingerprint)?, fingerprint }))
    }

    /// Builds the launch spec of a repair agent on `target` in `site`, writing its prompt with the agent's comment
    /// signature.
    pub(super) fn repair_spec(
        &self,
        target: &RepairTarget<'_>,
        site: RepairSite,
        entry: &PoolEntry,
        snapshot: &WorldSnapshot,
        overlay: &PassOverlay,
        prompt: impl FnOnce(&Path, &CommentSignature) -> String,
    ) -> Outcome<AgentLaunchSpec> {
        let project = self.project(target.repo)?;
        let taken = self.taken_names(snapshot, overlay);
        let servitor = Servitor::for_pull_request(target.pr_number, target.title, &taken);
        let branch_work = branch_work(snapshot, project, target.head_ref, target.pr_number);
        let prompt = prompt(&site.worktree, &sign_as(snapshot, project, entry, branch_work.marker()));
        let work = AgentWork::Repair { pr_number: target.pr_number };
        let checkout = AgentCheckout {
            worktree: site.worktree,
            branch: target.head_ref.to_owned(),
            fingerprint: Some(site.fingerprint),
            issue: target.issue.map(ToString::to_string),
        };
        self.launch_spec(project, servitor, entry, &work, prompt, checkout)
    }

    /// Builds the launch spec of `servitor` doing `work` with `prompt` on `entry`'s harness, in `checkout` of
    /// `project`.
    pub(super) fn launch_spec(
        &self,
        project: &ProjectHandle<'_>,
        servitor: Servitor,
        entry: &PoolEntry,
        work: &AgentWork,
        prompt: String,
        checkout: AgentCheckout,
    ) -> Outcome<AgentLaunchSpec> {
        let AgentCheckout { worktree, branch, fingerprint, issue } = checkout;
        let role = Role::of_stage(work.stage());
        let (room, shared_target_dir) = if role == Role::Reviewer {
            (LaunchRoom::Reviewer, None)
        } else {
            (LaunchRoom::Servitor, self.shared_target_dir(project)?)
        };
        let environment =
            AgentEnvironment::for_project(role, &project.repo, &worktree, &self.config.agents, &project.config.agents);
        Ok(AgentLaunchSpec {
            name: servitor.name,
            title: servitor.title,
            heading: servitor.heading,
            repo: project.repo.clone(),
            harness: entry.harness.clone(),
            model: entry.model.clone(),
            effort: entry.effort.clone(),
            context_limit: entry.context_limit.clone(),
            work: work.to_work_ref(),
            prompt,
            environment: environment.to_environment_bundle(),
            worktree,
            branch,
            shared_target_dir,
            fingerprint,
            issue,
            resume: None,
            room,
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

/// Where a launched agent works: its checkout, the branch there, and the fingerprint and issue of its work.
pub(super) struct AgentCheckout {
    pub(super) worktree: PathBuf,
    pub(super) branch: String,
    /// `None` for a reviewer, which must not pass for the agent that implements the change.
    pub(super) fingerprint: Option<Fingerprint>,
    pub(super) issue: Option<String>,
}

fn issue_of(work: &BranchWork) -> Option<String> {
    match work {
        BranchWork::Issue { issue, .. } => Some(issue.to_string()),
        BranchWork::PullRequest(_) => None,
    }
}

fn launched_run(spec: &AgentLaunchSpec, terminal: &str) -> AgentObservation {
    let pull_request = spec.work.labels.iter().find(|(label, _)| label == PULL_REQUEST_LABEL);
    let work = pull_request
        .and_then(|(_, number)| number.parse().ok())
        .map_or_else(|| RunWork::Issue(spec.work.key.clone()), RunWork::PullRequest);
    AgentObservation {
        repo: spec.repo.clone(),
        work,
        stage: AgentStage::from_label(&spec.work.kind).unwrap_or(AgentStage::Implement),
        agent: spec.name.clone(),
        terminal: terminal.to_owned(),
        harness: spec.harness.clone(),
        model: Some(spec.model.clone()),
        effort: Some(spec.effort.clone()),
        worktree: spec.worktree.display().to_string(),
        branch: Some(spec.branch.clone()),
        state: "working".to_owned(),
        status_message: None,
        fingerprint: spec.fingerprint.clone(),
        session: spec.resume.clone(),
    }
}

/// Pull request a repair agent works on, and the issue it belongs to.
pub(super) struct RepairTarget<'a> {
    pub(super) repo: &'a RepoId,
    pub(super) pr_number: u64,
    pub(super) title: &'a str,
    pub(super) head_ref: &'a str,
    pub(super) issue: Option<&'a IssueId>,
}

/// The worktree a repair agent works in, and the stored fingerprint that both carry.
pub(super) struct RepairSite {
    worktree: PathBuf,
    fingerprint: Fingerprint,
}

/// Returns the signature of the agent that `marker` names, launched for `project` on `entry`'s model.
fn sign_as(
    snapshot: &WorldSnapshot,
    project: &ProjectHandle<'_>,
    entry: &PoolEntry,
    marker: AgentMarker,
) -> CommentSignature {
    let template =
        snapshot.project(&project.repo).map_or(COMMENT_SIGNATURE.shipped(), |world| world.comment_signature.as_str());
    CommentSignature::new(template, Some(&entry.model), marker)
}

/// Returns the work of the agent on `branch`, the head of pull request `pr_number` in `project`.
fn branch_work(snapshot: &WorldSnapshot, project: &ProjectHandle<'_>, branch: &str, pr_number: u64) -> BranchWork {
    let issues = snapshot.project(&project.repo).map_or(&[][..], |world| world.issues.as_slice());
    BranchWork::on_branch(branch, issues, project.config.tracker.kind, pr_number)
}
