//! Effects written to the forge, the tracker, and the ledger: merges, branch updates, stage moves, comments, and triage.

use egregore_factory_rules::config::MergeMethod;
use egregore_factory_rules::daemon::comment_handover::{CommentBatch, SkipReason, comment_key};
use egregore_factory_rules::daemon::effect::{EffectKey, PullRequestEvent, StageMove};
use egregore_factory_rules::daemon::mentions::{MentionNotice, Unheard};
use egregore_factory_rules::daemon::reconciler::{VerdictNotice, letter_key};
use egregore_factory_rules::daemon::work_state::WaitsOn;
use egregore_factory_rules::daemon::world::PassOverlay;
use egregore_factory_rules::daemon::{CiRepairCandidate, FailedCheck, OperatorSendBack, RepairCause};
use egregore_factory_rules::daemon_log::{DaemonEvent, QueueStep};
use egregore_factory_rules::ports::{
    Approval, BranchUpdate, ForgeComment, HeadGuarded, HeldMessage, HoldPost, IssueId, LintHold, MergeBasis, RepoId,
    Stage, WaitObservation,
};

use super::{Applied, DaemonDeps, Executor, Outcome, PassSummary, attempt};
use crate::triage::issue::{IssueTriageOutcome, TriagedProject, judge_issue, publish_judgement};
use crate::triage::operator_questions::TriageStores;

impl Executor<'_> {
    pub(super) fn merge_pull_request(
        &self,
        repo: &RepoId,
        pr_number: u64,
        head_sha: &str,
        method: MergeMethod,
        basis: MergeBasis,
        summary: &mut PassSummary,
    ) -> Outcome<Applied> {
        let project = self.project(repo)?;
        match attempt("merge pull request", project.forge.merge_pull_request(pr_number, head_sha, method))? {
            HeadGuarded::Applied => {
                let default_branch = &project.config.default_branch;
                self.log(&DaemonEvent::PullRequestMerged { repo, pr_number, head_sha, method, basis, default_branch })?;
                Ok(Applied::Done)
            }
            HeadGuarded::HeadMoved => self.defer(repo, pr_number, head_sha, QueueStep::Merge, summary),
        }
    }

    /// Records the update before the forge's asynchronous merge lands, so a later pass can tell the agent once the new
    /// head shows.
    pub(super) fn update_branch(
        &self,
        repo: &RepoId,
        pr_number: u64,
        head_sha: &str,
        default_tip: &str,
        prior_approval: Approval,
        summary: &mut PassSummary,
    ) -> Outcome<Applied> {
        let project = self.project(repo)?;
        match attempt("update pull request branch", project.forge.update_pull_request_branch(pr_number, head_sha))? {
            HeadGuarded::Applied => {
                let update = BranchUpdate {
                    pr_number,
                    old_head_sha: head_sha.to_owned(),
                    default_tip_sha: default_tip.to_owned(),
                    updated_at: self.now_epoch_secs,
                    prior_approval,
                };
                attempt("record branch update", self.deps.ledger.record_branch_update(repo, &update))?;
                let default_branch = &project.config.default_branch;
                self.log(&DaemonEvent::BranchUpdated { repo, pr_number, head_sha, default_branch, default_tip })?;
                Ok(Applied::Done)
            }
            HeadGuarded::HeadMoved => self.defer(repo, pr_number, head_sha, QueueStep::BranchUpdate, summary),
        }
    }

    pub(super) fn notify_reapproval_needed(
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

    pub(super) fn revert_ready_stage(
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

    pub(super) fn defer(
        &self,
        repo: &RepoId,
        pr_number: u64,
        head_sha: &str,
        step: QueueStep,
        summary: &mut PassSummary,
    ) -> Outcome<Applied> {
        let reason = format!("its branch moved past {head_sha} before the {}", step.describe());
        summary.other_waits.push((repo.clone(), egregore_wait(format!("PR {pr_number}"), "branch_moved", reason)));
        Ok(Applied::Deferred)
    }

    pub(super) fn change_base(
        &self,
        repo: &RepoId,
        pr_number: u64,
        underneath: u64,
        from: &str,
        to: &str,
    ) -> Outcome<Applied> {
        let project = self.project(repo)?;
        attempt("change pull request base", project.forge.change_pull_request_base(pr_number, to))?;
        self.log(&DaemonEvent::PullRequestBaseChanged { repo, pr_number, underneath, from, to })?;
        Ok(Applied::Done)
    }

    /// Records each comment of `batch` as handed over, so neither a later reconciler nor a restarted daemon hands it
    /// over again.
    pub(super) fn record_comments(&self, batch: &CommentBatch, overlay: &mut PassOverlay) -> Outcome<()> {
        let keys: Vec<EffectKey> = batch.keys().collect();
        for key in &keys {
            attempt("record effect", self.deps.ledger.record_effect(key, self.now_epoch_secs))?;
        }
        overlay.handle_comments(keys);
        Ok(())
    }

    pub(super) fn skip_comment(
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
    pub(super) fn hold_message(
        &self,
        repo: &RepoId,
        held: &HeldMessage,
        summary: &mut PassSummary,
    ) -> Outcome<Applied> {
        let entry = (repo.clone(), held.clone());
        if !summary.held_messages.contains(&entry) {
            let wait = egregore_wait(held.about.clone(), "message_held", held.reason.clone());
            summary.other_waits.push((repo.clone(), wait));
            summary.held_messages.push(entry);
        }
        Ok(Applied::Done)
    }

    /// Records `notice`'s verdict as the last one handed over on its head, so neither a later pass nor a restarted daemon
    /// hands it over again.
    pub(super) fn record_handed_over_verdict(&self, notice: &VerdictNotice) -> Outcome<()> {
        let VerdictNotice { repo, pr_number, head_sha, status } = notice;
        let recorded = self.deps.ledger.record_handed_over_verdict(repo, *pr_number, head_sha, &status.verdict);
        attempt("record handed-over verdict", recorded)
    }

    /// Records that an agent has `candidate`. The effect's key counts a change that review triage or the operator sent back,
    /// and the verdict on it replaces the last one handed over, so an earlier verdict that returns on the same head is news again.
    pub(super) fn record_repair_attempt(&self, candidate: &CiRepairCandidate) -> Outcome<()> {
        let CiRepairCandidate { repo, pr_number, head_sha, cause, .. } = candidate;
        let ledger = self.deps.ledger;
        match cause {
            RepairCause::Check(FailedCheck { workflow_name, failed_at_epoch_secs, .. }) => {
                let recorded =
                    ledger.record_ci_repair_attempt(repo, *pr_number, head_sha, workflow_name, *failed_at_epoch_secs);
                attempt("record CI repair attempt", recorded).map(drop)
            }
            RepairCause::SentBack(verdict)
            | RepairCause::SentBackByOperator(OperatorSendBack { verdict: Some(verdict), .. }) => {
                let recorded = ledger.record_handed_over_verdict(repo, *pr_number, head_sha, verdict);
                attempt("record handed-over verdict", recorded)
            }
            RepairCause::SentBackByOperator(OperatorSendBack { verdict: None, .. }) => Ok(()),
        }
    }

    pub(super) fn post_lint_hold(&self, hold: &LintHold) -> Outcome<Applied> {
        let posted = attempt("put lint hold on the board", self.deps.board.post_lint_hold(hold, self.now_epoch_secs))?;
        if posted == HoldPost::Posted {
            let LintHold { repo, pr_number, description, .. } = hold;
            self.log(&DaemonEvent::LintHoldPosted { repo, pr_number: *pr_number, description })?;
        }
        Ok(Applied::Done)
    }

    /// Records a mention of closed work as heard too, so that no agent hears it after the work reopens.
    pub(super) fn post_mention_notice(&self, notice: &MentionNotice) -> Outcome<Applied> {
        let MentionNotice { thread, message, .. } = notice;
        let posted = self.deps.board.post_mention_notice(thread, message, &notice.text(), self.now_epoch_secs);
        attempt("answer mention on the board", posted)?;
        if notice.unheard == Unheard::Closed {
            let heard = letter_key(&notice.work.subject(), &notice.letter);
            attempt("record board news", self.deps.ledger.record_effect(&heard, self.now_epoch_secs))?;
        }
        self.log(&DaemonEvent::MentionNoticePosted { notice })?;
        Ok(Applied::Done)
    }

    pub(super) fn claim_issue(&self, repo: &RepoId, issue_id: &IssueId, overlay: &mut PassOverlay) -> Outcome<Applied> {
        let project = self.project(repo)?;
        let transition = attempt("claim issue", project.tracker.claim_issue(issue_id))?;
        self.log(&DaemonEvent::IssueClaimed { repo, issue_id, transition: &transition })?;
        overlay.claim_issue(repo, issue_id);
        attempt("record claim", self.deps.ledger.take_start(repo, issue_id))?;
        Ok(Applied::Done)
    }

    pub(super) fn release_issue(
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

    /// Moves an issue that the operator added or started to the triage stage, where issue triage judges it.
    pub(super) fn offer_issue(&self, repo: &RepoId, issue_id: &IssueId) -> Outcome<Applied> {
        let project = self.project(repo)?;
        let transition = attempt("move issue stage", project.tracker.set_stage(issue_id, Stage::Triage))?;
        self.log(&DaemonEvent::IssueOffered { repo, issue_id, transition: &transition })?;
        Ok(Applied::Done)
    }

    /// Claims a reclaimed issue in the overlay too, so dispatch launches no agent on it in the same pass.
    pub(super) fn move_issue_stage(
        &self,
        repo: &RepoId,
        moved: &StageMove,
        overlay: &mut PassOverlay,
        summary: &mut PassSummary,
    ) -> Outcome<Applied> {
        let StageMove { issue_id, pr_number, cause, to } = moved;
        let project = self.project(repo)?;
        let applied = match cause {
            PullRequestEvent::ClosedUnmerged => project.tracker.return_to_backlog(issue_id),
            PullRequestEvent::Reopened | PullRequestEvent::AwaitsReview => project.tracker.set_stage(issue_id, *to),
        };
        let transition = attempt("move issue stage", applied)?;
        let event =
            DaemonEvent::IssueMoved { repo, issue_id, pr_number: *pr_number, cause: *cause, transition: &transition };
        self.log(&event)?;
        if *cause == PullRequestEvent::Reopened {
            overlay.claim_issue(repo, issue_id);
        }
        summary.moved_issues.push((repo.clone(), issue_id.clone()));
        Ok(Applied::Done)
    }

    /// Asks the forge to run review triage for a pull request head whose CI concluded.
    pub(super) fn dispatch_triage(&self, repo: &RepoId, pr_number: u64, head_sha: &str) -> Outcome<Applied> {
        let project = self.project(repo)?;
        let dispatched = project.forge.dispatch_review_triage(pr_number, head_sha, &project.config.default_branch);
        attempt("dispatch review triage", dispatched)?;
        Ok(Applied::Done)
    }

    /// Records the verdict in the overlay: dispatch claims a passing issue in this pass, and any other
    /// leaves the queue and frees the slot planned for it.
    pub(super) fn triage_issue(
        &self,
        repo: &RepoId,
        issue_id: &IssueId,
        overlay: &mut PassOverlay,
    ) -> Outcome<Applied> {
        let project = self.project(repo)?;
        let backend = attempt("triage issue", (self.deps.decision_model)(&project.config))?;
        let triaged = TriagedProject { config: &project.config, path: &project.path };
        let stores = Some(self.triage_stores());
        let judged = judge_issue(project.tracker, backend.as_deref(), repo, issue_id, triaged, stores);
        let judgement = attempt("triage issue", judged)?;
        // A pause drops the verdict unposted. The classifier's cost is spent, and the next pass judges the issue again.
        if attempt("read daemon polling state", self.paused())? {
            return Ok(Applied::Paused);
        }
        // The model can take longer than the operator takes to remove the issue or to start it without triage.
        let chosen_now = attempt("read issue choices", self.deps.ledger.chosen_issues())?;
        let key = (repo.clone(), issue_id.clone());
        if chosen_now.get(&key) != self.observed.ledger.issue_choices.get(&key) {
            return Ok(Applied::Overruled);
        }
        let published = publish_judgement(project.tracker, &judgement, repo, &project.config, stores);
        let outcome = attempt("triage issue", published)?;
        let applied = match &outcome {
            IssueTriageOutcome::Ready => {
                overlay.pass_triage(repo, issue_id);
                Applied::Done
            }
            IssueTriageOutcome::NotReady(_) => {
                overlay.send_back(repo, issue_id);
                Applied::LeftQueue
            }
            IssueTriageOutcome::Asked { thread, .. } => {
                overlay.ask_about_issue(repo, issue_id, thread.clone());
                Applied::LeftQueue
            }
            IssueTriageOutcome::OutsideTriageStage(_) => {
                overlay.leave_triage_stage(repo, issue_id);
                Applied::LeftQueue
            }
        };
        self.log(&DaemonEvent::IssueTriaged {
            repo,
            issue_id,
            outcome: &outcome,
            on_fail: project.config.triage.on_fail,
        })?;
        Ok(applied)
    }

    fn triage_stores(&self) -> TriageStores<'_> {
        let DaemonDeps { ledger, board, .. } = *self.deps;
        TriageStores { ledger, board, now_epoch_secs: self.now_epoch_secs }
    }

    /// Withdraws the question in `thread` when `issue_id` no longer has the text the question was asked about.
    pub(super) fn recheck_issue_question(
        &self,
        repo: &RepoId,
        issue_id: &IssueId,
        thread: &str,
        overlay: &mut PassOverlay,
    ) -> Outcome<Applied> {
        let issue = attempt("read issue", self.project(repo)?.tracker.get_issue(issue_id))?;
        let about_this_text = attempt("read issue question", self.triage_stores().thread_about(repo, &issue))?;
        if about_this_text.as_deref() == Some(thread) {
            return Ok(Applied::Done);
        }
        self.withdraw_issue_question(thread, "The issue changed after issue triage asked.", overlay)
    }

    pub(super) fn withdraw_issue_question(
        &self,
        thread: &str,
        why: &str,
        overlay: &mut PassOverlay,
    ) -> Outcome<Applied> {
        let withdrawn = self.deps.board.withdraw_question(thread, why, self.now_epoch_secs);
        attempt("withdraw issue question", withdrawn)?;
        overlay.withdraw_question(thread);
        Ok(Applied::Done)
    }
}

/// Returns the wait of `work` that egregore ends by itself.
fn egregore_wait(work: String, condition: &str, reason: String) -> WaitObservation {
    WaitObservation { work, condition: condition.to_owned(), waits_on: WaitsOn::Egregore, reason, until: None }
}
