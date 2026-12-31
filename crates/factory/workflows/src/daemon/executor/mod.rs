//! Applies primitive effects emitted by pure reconcilers while isolating failures per `(reconciler, repo)`.

use std::collections::BTreeSet;
use std::path::PathBuf;

use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::effect::{Effect, Intent};
use egregore_factory_rules::daemon::overrule::is_overruled;
use egregore_factory_rules::daemon::reconciler::Reconciler;
use egregore_factory_rules::daemon::world::{PassOverlay, WorldView};
use egregore_factory_rules::daemon_log::DaemonEvent;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{LintHold, RepoId};

use super::{DaemonDeps, Failure, ObservedPass, Outcome, PassSummary, ProjectHandle, attempt};

mod adversarial_review_effects;
mod forge_effects;
mod launch;
mod review_effects;
mod stall_effects;
mod worktree_effects;

/// Carries out primitive reconciler effects for one daemon pass and records each idempotency key in SQLite.
pub(super) struct Executor<'p> {
    pub(super) config: &'p DaemonConfig,
    pub(super) projects: &'p [ProjectHandle<'p>],
    pub(super) deps: &'p DaemonDeps<'p>,
    pub(super) observed: &'p ObservedPass,
    pub(super) now_epoch_secs: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Round {
    Settled,
    /// A launch hit a rate limit or did not start in time, so the reconciler plans again without its harness.
    Replan,
    /// An issue left the queue in issue triage, so the reconciler plans again to offer its slot to the next one.
    SlotFreed,
    /// The maintainer paused or stopped the daemon, so the pass applies nothing more.
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Applied {
    Done,
    Duplicate,
    RateLimited,
    /// The harness did not start the agent in time.
    NotStarted,
    /// Issue triage sent the issue back, asked the operator about it, or found it outside the triage stage.
    LeftQueue,
    /// The effect could not run yet, as when the forge refused a write because the branch moved, so its key stays
    /// unrecorded for a later pass.
    Deferred,
    /// The operator chose otherwise about the issue since the pass read it.
    Overruled,
    /// The daemon was paused or stopped while the effect ran, so its result was dropped before anything was written.
    Paused,
}

type Scope = (&'static str, RepoId);

impl Executor<'_> {
    /// Runs `reconcilers` in order and returns both the in-pass overlay and every repository that saw an error.
    pub(super) fn run(
        &self,
        reconcilers: &[&dyn Reconciler],
        mut overlay: PassOverlay,
        summary: &mut PassSummary,
    ) -> Result<(PassOverlay, BTreeSet<RepoId>)> {
        let mut skipped_scopes = BTreeSet::new();

        'reconcilers: for reconciler in reconcilers {
            let mut replans_left = self.config.harnesses.len();
            loop {
                // A long pass can reach the limit after its mirrors were read.
                overlay.hold_at_memory_limit(self.deps.runtime_state.memory_limit_since()?);
                let intents = reconciler.reconcile(&self.view(&overlay));
                match self.apply_reconciler(reconciler.name(), &intents, &mut overlay, &mut skipped_scopes, summary)? {
                    Round::Settled => break,
                    Round::Replan if replans_left == 0 => break,
                    Round::Replan => replans_left -= 1,
                    // Each issue that leaves the queue leaves the forecast and counts toward the triage cap, so this ends.
                    Round::SlotFreed => {}
                    Round::Paused => break 'reconcilers,
                }
            }
        }

        let skipped_repos = skipped_scopes.into_iter().map(|(_, repo)| repo).collect();
        Ok((overlay, skipped_repos))
    }

    fn apply_reconciler(
        &self,
        reconciler: &'static str,
        intents: &[Intent],
        overlay: &mut PassOverlay,
        skipped_scopes: &mut BTreeSet<Scope>,
        summary: &mut PassSummary,
    ) -> Result<Round> {
        for intent in intents {
            let scope = (reconciler, intent.repo.clone());
            if skipped_scopes.contains(&scope) {
                continue;
            }
            // The issue's agent has started, and it cannot submit its work until the ledger has the claim.
            let is_claim = matches!(intent.effect, Effect::ClaimIssue { .. });
            if !is_claim && self.paused()? {
                return Ok(Round::Paused);
            }
            if reaches_an_agent(&intent.effect) && self.reached_memory_limit(overlay)? {
                // Drop the round's remaining intents, since some follow from this one. A later pass plans them again.
                return Ok(Round::Settled);
            }
            match self.apply_intent(intent, overlay, summary) {
                Ok(Applied::RateLimited | Applied::NotStarted) => return Ok(Round::Replan),
                // Drop the round's remaining intents: triage runs in dispatch order, so planning again here keeps the
                // slots of issues that already passed.
                Ok(Applied::LeftQueue) => return Ok(Round::SlotFreed),
                Ok(Applied::Paused) => return Ok(Round::Paused),
                // The claim of an issue follows from its launch. A later pass plans the rest again.
                Ok(Applied::Overruled) => return Ok(Round::Settled),
                Ok(Applied::Done | Applied::Duplicate | Applied::Deferred) => {}
                Err(failure) => {
                    self.skip(reconciler, &scope.1, &failure)?;
                    skipped_scopes.insert(scope);
                }
            }
        }
        Ok(Round::Settled)
    }

    fn view<'v>(&'v self, overlay: &'v PassOverlay) -> WorldView<'v> {
        let ObservedPass { snapshot, diff, ledger, .. } = self.observed;
        WorldView { config: self.config, snapshot, diff, ledger, overlay }
    }

    /// Returns whether the maintainer has paused or stopped the daemon since the pass began.
    fn paused(&self) -> Result<bool> {
        Ok(self.deps.ledger.daemon_polling_state()?.stands_by())
    }

    /// Returns whether agents reached their shared memory limit since `overlay` last recorded it, and records it there.
    fn reached_memory_limit(&self, overlay: &mut PassOverlay) -> Result<bool> {
        if overlay.memory_limit_since.is_some() {
            return Ok(false);
        }
        overlay.hold_at_memory_limit(self.deps.runtime_state.memory_limit_since()?);
        Ok(overlay.memory_limit_since.is_some())
    }

    fn skip(&self, reconciler: &str, repo: &RepoId, failure: &Failure) -> Result<()> {
        let Failure { call, error } = failure;
        self.deps.log.record(&DaemonEvent::ReconcilerSkipped { reconciler, repo: Some(repo), call, error })
    }

    /// Returns whether the operator chose something since the pass began that forbids `intent`.
    fn is_overruled(&self, intent: &Intent, overlay: &PassOverlay) -> Outcome<bool> {
        let chosen_now = attempt("read issue choices", self.deps.ledger.chosen_issues())?;
        let changes_now = attempt("read changes of pull requests", self.deps.ledger.pull_request_changes())?;
        Ok(is_overruled(&self.view(overlay), &chosen_now, &changes_now, intent))
    }

    fn apply_intent(&self, intent: &Intent, overlay: &mut PassOverlay, summary: &mut PassSummary) -> Outcome<Applied> {
        if let Some(key) = &intent.key
            && attempt("read applied effects", self.deps.ledger.is_effect_applied(key))?
        {
            return Ok(Applied::Duplicate);
        }
        if self.is_overruled(intent, overlay)? {
            return Ok(Applied::Overruled);
        }
        let snapshot = &self.observed.snapshot;
        let applied = match &intent.effect {
            Effect::RemoveWorktree { worktree, reason, terminals } => {
                self.remove_worktree(&intent.repo, worktree, *reason, terminals, overlay, summary)?
            }
            Effect::PostLintHold { pr_number, head_sha, description, report } => {
                let hold = LintHold {
                    repo: intent.repo.clone(),
                    pr_number: *pr_number,
                    url: self.project(&intent.repo)?.forge.pull_request_url(*pr_number),
                    head_sha: head_sha.clone(),
                    description: description.clone(),
                    report: report.clone(),
                };
                self.post_lint_hold(&hold)?
            }
            Effect::MailLetter { owned, letter } => self.mail_letter(&intent.repo, &owned.archon, letter)?,
            Effect::PostMentionNotice(notice) => self.post_mention_notice(notice)?,
            Effect::RecordPause { failed_run_url } => {
                self.log(&DaemonEvent::ProjectPaused { repo: &intent.repo, failed_run_url })?;
                Applied::Done
            }
            Effect::LaunchAgent(launch) => self.launch_agent(intent, launch, snapshot, overlay, summary)?,
            Effect::MessageAgent { terminal, purpose } => self.message_agent(terminal, purpose, overlay, summary)?,
            Effect::MailArchon { owned, purpose } => self.mail_archon(owned, purpose, overlay, summary)?,
            Effect::ClaimIssue { issue_id } => self.claim_issue(&intent.repo, issue_id, overlay)?,
            Effect::RemoveIssueLabels { issue_id, labels } => {
                self.release_issue(&intent.repo, issue_id, labels, summary)?
            }
            Effect::StopAgent(report) => self.stop_agent(report, overlay, summary)?,
            Effect::AskAboutStall { stalled, question } => {
                self.ask_about_stall(stalled, question, snapshot, overlay)?
            }
            Effect::EndStall(stalled) => self.withdraw_stall(stalled, snapshot, overlay)?,
            Effect::SendBackStalled { stalled, issue_id, note } => {
                self.send_back_stalled(stalled, issue_id, note, snapshot, overlay)?
            }
            Effect::MoveIssueStage(moved) => self.move_issue_stage(&intent.repo, moved, overlay, summary)?,
            Effect::OfferIssue { issue_id } => self.offer_issue(&intent.repo, issue_id)?,
            Effect::TriageIssue { issue_id } => self.triage_issue(&intent.repo, issue_id, overlay)?,
            Effect::RecheckIssueQuestion { issue_id, thread } => {
                self.recheck_issue_question(&intent.repo, issue_id, thread, overlay)?
            }
            Effect::WithdrawIssueQuestion { thread } => {
                self.withdraw_issue_question(thread, "The issue no longer waits for issue triage.", overlay)?
            }
            Effect::DispatchTriage { pr_number, head_sha } => {
                self.dispatch_triage(&intent.repo, *pr_number, head_sha)?
            }
            Effect::JudgeReview { pr_number, head_sha, cause } => {
                self.judge_review(&intent.repo, *pr_number, head_sha, *cause)?
            }
            Effect::PostReviewVerdict { pr_number, head_sha, verdict } => {
                self.post_review_verdict(&intent.repo, *pr_number, head_sha, verdict)?
            }
            Effect::AdvanceReview(moved) => self.advance_review(moved, snapshot, overlay)?,
            Effect::CloseStrayReviewer { terminal } => {
                self.close_reviewer_terminal(terminal, overlay)?;
                Applied::Done
            }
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
            Effect::SendSpecToOperator { issue_id } => self.send_spec_to_operator(&intent.repo, issue_id)?,
            Effect::WithdrawSpec { thread, cause } => self.withdraw_spec(&intent.repo, thread, cause)?,
            Effect::HoldMessage(held) => self.hold_message(&intent.repo, held, summary)?,
            Effect::MergePullRequest { pr_number, head_sha, method, basis } => {
                self.merge_pull_request(&intent.repo, *pr_number, head_sha, *method, *basis, summary)?
            }
            Effect::UpdatePullRequestBranch { pr_number, head_sha, default_tip, prior_approval } => {
                self.update_branch(&intent.repo, *pr_number, head_sha, default_tip, *prior_approval, summary)?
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

    fn project(&self, repo: &RepoId) -> Outcome<&ProjectHandle<'_>> {
        let unknown = || Error::Config(format!("{repo} is not a project this pass polls"));
        attempt("find project", self.projects.iter().find(|project| &project.repo == repo).ok_or_else(unknown))
    }

    /// Returns the directory through which agents in `project` share compiled dependencies. Logs a directory that cannot
    /// be created, and the agent then compiles its own.
    fn shared_target_dir(&self, project: &ProjectHandle<'_>) -> Outcome<Option<PathBuf>> {
        if !project.config.worktree.shared_target_dir {
            return Ok(None);
        }
        match self.deps.worktrees.shared_target_dir(&project.path) {
            Ok(shared) => Ok(Some(shared)),
            Err(error) => {
                let call = "create shared target directory";
                self.log(&DaemonEvent::CallFailed { repo: Some(&project.repo), call, error: &error })?;
                Ok(None)
            }
        }
    }

    /// Ends the run in `terminal`, which the daemon just closed. An agent the ledger never saw has none.
    fn end_run(&self, terminal: &str, outcome: &str) -> Outcome<()> {
        match attempt("record run end", self.deps.ledger.end_run(terminal, outcome, self.now_epoch_secs))? {
            Some(change) => self.log(&DaemonEvent::Changed { change: &change }),
            None => Ok(()),
        }
    }

    fn log(&self, event: &DaemonEvent<'_>) -> Outcome<()> {
        attempt("write daemon log", self.deps.log.record(event))
    }
}

/// Returns whether `effect` starts an agent or messages one.
const fn reaches_an_agent(effect: &Effect) -> bool {
    matches!(effect, Effect::LaunchAgent(_) | Effect::MessageAgent { .. })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use egregore_factory_rules::daemon::comment_handover::{AgentMarker, CommentSignature};
    use egregore_factory_rules::daemon::repair_fingerprint::RepairFingerprint;
    use egregore_factory_rules::daemon::{CiRepairCandidate, FailedCheck, RepairCause};
    use egregore_factory_rules::fingerprint::Fingerprint;
    use egregore_factory_rules::ports::{IssueId, JobLog, RepoId};

    use crate::prompts::assemble_ci_repair_prompt;

    fn signature() -> CommentSignature {
        CommentSignature::new("By {{model}}", Some("opus"), AgentMarker::for_issue(&IssueId::GitHub(12)))
    }

    #[test]
    fn the_ci_repair_prompt_shows_the_signature_of_the_launched_model_and_the_agents_marker() {
        // Execute
        let prompt = assemble_ci_repair_prompt(&candidate(), Path::new("/wt"), &signature(), &[]);

        // Assert
        assert!(
            prompt.contains("with this text:\n\n```\nBy opus\n\n<!-- egregore:agent issue-12 -->\n```\n"),
            "{prompt}"
        );
    }

    fn candidate() -> CiRepairCandidate {
        CiRepairCandidate {
            repo: RepoId::parse("acme/app").expect("repo"),
            pr_number: 42,
            title: "Fix".to_owned(),
            head_sha: "abc123".to_owned(),
            head_ref: "egregore/issue-12".to_owned(),
            attempt: 1,
            fingerprint: RepairFingerprint::Stored(Fingerprint::parse("fx-abc123").expect("fingerprint")),
            issue: None,
            cause: RepairCause::Check(FailedCheck {
                workflow_name: "CI".to_owned(),
                run_url: "https://ci.example/1".to_owned(),
                run_id: None,
                failed_at_epoch_secs: 1_700_000_000,
                failing_since_epoch_secs: 1_700_000_000,
                lints: None,
            }),
        }
    }

    #[test]
    fn repair_prompts_tell_the_agent_to_keep_the_fingerprint_marker_in_the_pull_request_body() {
        let signature = signature();
        let ci = assemble_ci_repair_prompt(&candidate(), Path::new("/wt"), &signature, &[]);

        assert!(
            ci.contains(
                "When the pull request body has an `egregore:fingerprint` marker, keep it whenever you edit the body"
            ),
            "{ci}"
        );
    }

    #[test]
    fn ci_repair_prompt_reserves_egregore_ask_for_functional_questions() {
        let candidate = candidate();

        let prompt = assemble_ci_repair_prompt(&candidate, Path::new("/wt/issue-12"), &signature(), &[]);
        let decide = prompt
            .find("Make implementation, tooling, and verification choices yourself")
            .expect("agent decides by default");
        let ask = prompt.find("To ask a question, run `egregore divine ask").expect("ask syntax");
        assert!(decide < ask, "deciding comes before asking: {prompt}");
        assert!(prompt.contains("note non-obvious ones in the pull request description"), "{prompt}");
        assert!(prompt.contains("genuine product or behavioral ambiguity"), "{prompt}");
        assert!(prompt.contains("would be surprised by what the software does"), "{prompt}");
        assert!(prompt.contains("so review triage holds it for the maintainer"), "{prompt}");
        assert!(prompt.contains("Finish any unrelated part of the work, then end your turn."), "{prompt}");
        assert!(!prompt.contains("ask about every decision"), "{prompt}");
        assert!(!prompt.contains("the moment a new decision comes up"), "{prompt}");
        assert!(!prompt.contains("{{"), "{prompt}");
    }

    #[test]
    fn ci_repair_prompt_treats_review_size_limits_as_hold_reasons_never_targets() {
        let prompt = assemble_ci_repair_prompt(&candidate(), Path::new("/wt/issue-12"), &signature(), &[]);

        assert!(prompt.contains("hold reasons for the maintainer, not targets"), "{prompt}");
        assert!(prompt.contains("Never split, trim, compress, restack, or revert in-scope work"), "{prompt}");
    }

    #[test]
    fn ci_repair_prompt_renders_failed_job_logs_with_safe_fences_and_omits_section_when_empty() {
        // Setup
        let signature = signature();
        let candidate = candidate();
        let logs = [
            JobLog { job_name: "test".to_owned(), tail: "```rs\npanic!(\"{{decisions}}\")\n```".to_owned() },
            JobLog { job_name: "clippy".to_owned(), tail: "error: unused variable".to_owned() },
        ];

        // Execute
        let with_logs = assemble_ci_repair_prompt(&candidate, Path::new("/wt"), &signature, &logs);
        let without_logs = assemble_ci_repair_prompt(&candidate, Path::new("/wt"), &signature, &[]);

        // Assert
        assert!(with_logs.contains("Failed run: https://ci.example/1\n\n## Failed job logs"), "{with_logs}");
        assert!(with_logs.contains("### test\n\n````text\n```rs\npanic!(\"{{decisions}}\")\n```\n````"), "{with_logs}");
        assert!(with_logs.contains("### clippy\n\n```text\nerror: unused variable\n```"), "{with_logs}");
        assert!(!without_logs.contains("Failed job logs"), "{without_logs}");
        assert!(!without_logs.contains("{{"), "{without_logs}");
        assert!(
            without_logs.contains("Failed run: https://ci.example/1\n\nInspect the workflow failure"),
            "{without_logs}"
        );
    }
}
