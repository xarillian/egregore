//! Agent-to-maintainer decision queue: asking, listing, and answering decisions.

use egregore_domain::daemon::stall::format_duration;
use egregore_domain::daemon_log::DaemonEvent;
use egregore_domain::demiurge::is_demiurge_terminal;
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{
    DaemonLog, DecisionNotification, DecisionNotificationRecord, DecisionRecord, DeliveryStatus, HarnessLauncher,
    IssueId, IssueTracker, LedgerStore, NewDecision, Notifier, RepoId,
};

use crate::digest::epoch_secs_to_iso;

/// Input to [`ask_decision`], recorded when an agent hits an open decision during implementation or repair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskRequest<'a> {
    pub repo: &'a RepoId,
    pub issue: &'a IssueId,
    pub terminal: Option<&'a str>,
    pub question: &'a str,
    pub options: &'a [String],
    pub recommendation: &'a str,
    pub context: &'a str,
    pub now_epoch_secs: u64,
}

/// Outcome of recording a decision and sending optional demiurge and maintainer notifications.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskOutcome {
    pub id: u64,
    pub notified_demiurge: bool,
    pub notification_errors: Vec<(String, String)>,
}

/// Input to [`record_answered_decision`] for recording a maintainer decision made in conversation outside `egregore ask`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordDecisionRequest<'a> {
    pub repo: &'a RepoId,
    pub issue: &'a IssueId,
    pub question: &'a str,
    pub answer: &'a str,
    pub context: &'a str,
    pub now_epoch_secs: u64,
}
/// Outcome of answering a pending decision via [`answer_decision`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnswerOutcome {
    pub decision: DecisionRecord,
    pub delivery: DeliveryStatus,
    pub delivery_note: Option<String>,
}

/// Records a pending decision in `ledger`, marks the issue with `egregore:awaiting-decision` if it is the first
/// pending decision on that issue, and returns the new decision ID.
///
/// # Errors
///
/// Returns [`Error::Validation`] when `req.terminal` is missing or blank (must run inside an `hc` terminal), when
/// `req.question` or `req.recommendation` is blank, or when fewer than two non-empty options are given. Returns tracker
/// or ledger errors if labelling or persistence fails.
pub fn ask_decision(tracker: &dyn IssueTracker, ledger: &dyn LedgerStore, req: &AskRequest<'_>) -> Result<u64> {
    let terminal = req.terminal.map(str::trim).filter(|t| !t.is_empty()).ok_or_else(|| {
        Error::Validation("egregore ask must run inside an hc terminal (HC_TERMINAL_ID is not set)".to_owned())
    })?;
    let question = req.question.trim();
    if question.is_empty() {
        return Err(Error::Validation("--question must not be empty".to_owned()));
    }
    if req.options.len() < 2 {
        return Err(Error::Validation("egregore ask requires at least two --option values".to_owned()));
    }
    let options: Vec<String> = req
        .options
        .iter()
        .map(|opt| {
            let trimmed = opt.trim();
            if trimmed.is_empty() {
                return Err(Error::Validation("--option values must not be empty".to_owned()));
            }
            Ok(trimmed.to_owned())
        })
        .collect::<Result<_>>()?;
    let recommendation = req.recommendation.trim();
    if recommendation.is_empty() {
        return Err(Error::Validation("--recommendation must not be empty".to_owned()));
    }

    let is_first = ledger.pending_decisions_count(req.repo, req.issue)? == 0;
    if is_first {
        tracker.mark_awaiting_decision(req.issue)?;
    }

    ledger.record_decision(&NewDecision {
        repo: req.repo.clone(),
        issue: req.issue.clone(),
        terminal: terminal.to_owned(),
        question: question.to_owned(),
        options,
        recommendation: recommendation.to_owned(),
        context: req.context.trim().to_owned(),
        asked_at_epoch_secs: req.now_epoch_secs,
    })
}

/// Records a decision via [`ask_decision`], notifies a live demiurge if one exists, and sends notifications through
/// each configured [`Notifier`]. Notification failures are logged and returned in `notification_errors` without
/// failing `ask`.
///
/// # Errors
///
/// Returns [`Error::Validation`], tracker, or ledger errors from [`ask_decision`] or from recording a notification
/// receipt.
pub fn ask_decision_and_notify(
    tracker: &dyn IssueTracker,
    ledger: &dyn LedgerStore,
    launcher: Option<&dyn HarnessLauncher>,
    notifiers: &[&dyn Notifier],
    log: Option<&dyn DaemonLog>,
    req: &AskRequest<'_>,
) -> Result<AskOutcome> {
    let id = ask_decision(tracker, ledger, req)?;
    let notified_demiurge = notify_live_demiurge(launcher, log, req, id);
    let mut notification_errors = Vec::new();
    let payload = DecisionNotification {
        decision_id: id,
        repo: req.repo.clone(),
        issue: req.issue.clone(),
        question: req.question.trim().to_owned(),
        options: req.options.iter().map(|opt| opt.trim().to_owned()).collect(),
        recommendation: req.recommendation.trim().to_owned(),
        context: req.context.trim().to_owned(),
    };
    for notifier in notifiers {
        match notifier.notify(&payload) {
            Ok(receipt) => {
                if let (Some(channel_id), Some(message_id)) = (receipt.external_channel_id, receipt.external_message_id)
                {
                    ledger.record_decision_notification(&DecisionNotificationRecord {
                        decision_id: id,
                        channel: notifier.name().to_owned(),
                        external_channel_id: channel_id.clone(),
                        external_message_id: message_id.clone(),
                    })?;
                    if ledger.notification_cursor(notifier.name(), &channel_id)?.is_none() {
                        ledger.set_notification_cursor(notifier.name(), &channel_id, &message_id)?;
                    }
                }
            }
            Err(err) => {
                if let Some(log) = log {
                    drop(log.record(&DaemonEvent::CallFailed {
                        repo: Some(req.repo),
                        call: notifier.name(),
                        error: &err,
                    }));
                }
                notification_errors.push((notifier.name().to_owned(), err.to_string()));
            }
        }
    }
    Ok(AskOutcome { id, notified_demiurge, notification_errors })
}

fn notify_live_demiurge(
    launcher: Option<&dyn HarnessLauncher>,
    log: Option<&dyn DaemonLog>,
    req: &AskRequest<'_>,
    id: u64,
) -> bool {
    let Some(launcher) = launcher else {
        return false;
    };
    let terminals = match launcher.list_terminals() {
        Ok(list) => list,
        Err(err) => {
            if let Some(log) = log {
                drop(log.record(&DaemonEvent::CallFailed {
                    repo: Some(req.repo),
                    call: "list terminals for decision notice",
                    error: &err,
                }));
            }
            return false;
        }
    };
    let Some(demiurge) = terminals.iter().find(|t| is_demiurge_terminal(t)) else {
        return false;
    };
    let question = collapse_whitespace(req.question);
    let note = format!("Decision #{id} raised for {} {}: {question}", req.repo, req.issue);
    match launcher.send(&demiurge.address, &note) {
        Ok(()) => true,
        Err(err) => {
            if let Some(log) = log {
                drop(log.record(&DaemonEvent::CallFailed {
                    repo: Some(req.repo),
                    call: "notify demiurge of decision",
                    error: &err,
                }));
            }
            false
        }
    }
}

/// Records an already-answered decision received in conversation outside `egregore ask` so later sessions and agents
/// can find it.
///
/// # Errors
///
/// Returns [`Error::Validation`] if `question` or `answer` is blank, or [`Error::Database`] on ledger failure.
pub fn record_answered_decision(ledger: &dyn LedgerStore, req: &RecordDecisionRequest<'_>) -> Result<DecisionRecord> {
    let question = req.question.trim();
    if question.is_empty() {
        return Err(Error::Validation("--question must not be empty".to_owned()));
    }
    let answer = req.answer.trim();
    if answer.is_empty() {
        return Err(Error::Validation("--answer must not be empty".to_owned()));
    }
    let id = ledger.record_decision(&NewDecision {
        repo: req.repo.clone(),
        issue: req.issue.clone(),
        terminal: "demiurge".to_owned(),
        question: question.to_owned(),
        options: Vec::new(),
        recommendation: String::new(),
        context: req.context.trim().to_owned(),
        asked_at_epoch_secs: req.now_epoch_secs,
    })?;
    ledger.record_decision_answer(id, answer, req.now_epoch_secs, DeliveryStatus::Delivered)?;
    ledger.get_decision(id)?.ok_or_else(|| Error::Database(format!("decision #{id} disappeared after insert")))
}

/// Formats the message sent to the asking agent's terminal when a decision is answered.
#[must_use]
pub fn format_answer_message(decision: &DecisionRecord, answer: &str) -> String {
    format!(
        "Decision #{} for {} {} answered.\nQuestion: {}\nAnswer: {}",
        decision.id, decision.repo, decision.issue, decision.question, answer
    )
}

/// Checks that `decision` has not been answered yet.
///
/// # Errors
///
/// Returns [`Error::Validation`] naming the existing answer's timestamp if `decision` was already answered.
pub fn ensure_pending(decision: &DecisionRecord) -> Result<()> {
    if let Some(existing) = &decision.answer {
        let when = epoch_secs_to_iso(existing.answered_at_epoch_secs);
        return Err(Error::Validation(format!("decision #{} was already answered at {when}", decision.id)));
    }
    Ok(())
}

/// Records the maintainer's `answer_text` on decision `id`, clears `egregore:awaiting-decision` when no pending
/// decisions remain on that issue, and sends the answer to the asking terminal.
///
/// # Errors
///
/// Returns [`Error::Validation`] if `answer_text` is blank, `id` does not exist, or `id` was already answered. Returns
/// ledger, tracker, or launcher errors, except [`Error::TerminalGone`], which keeps the answer marked
/// [`DeliveryStatus::Undelivered`].
pub fn answer_decision(
    tracker: &dyn IssueTracker,
    ledger: &dyn LedgerStore,
    launcher: &dyn HarnessLauncher,
    id: u64,
    answer_text: &str,
    now_epoch_secs: u64,
) -> Result<AnswerOutcome> {
    let trimmed = answer_text.trim();
    if trimmed.is_empty() {
        return Err(Error::Validation("answer text must not be empty".to_owned()));
    }
    let decision =
        ledger.get_decision(id)?.ok_or_else(|| Error::Validation(format!("decision #{id} was not found")))?;
    ensure_pending(&decision)?;

    ledger.record_decision_answer(id, trimmed, now_epoch_secs, DeliveryStatus::Undelivered)?;
    if ledger.pending_decisions_count(&decision.repo, &decision.issue)? == 0 {
        tracker.clear_awaiting_decision(&decision.issue)?;
    }

    let message = format_answer_message(&decision, trimmed);
    let (delivery, delivery_note) = match launcher.send(&decision.terminal, &message) {
        Ok(()) => {
            ledger.set_decision_delivery(id, DeliveryStatus::Delivered)?;
            (DeliveryStatus::Delivered, None)
        }
        Err(Error::TerminalGone(reason)) => (DeliveryStatus::Undelivered, Some(reason)),
        Err(err) => return Err(err),
    };

    let updated =
        ledger.get_decision(id)?.ok_or_else(|| Error::Database(format!("decision #{id} disappeared after update")))?;
    Ok(AnswerOutcome { decision: updated, delivery, delivery_note })
}

/// Formats a list of decisions as one line per decision, matching the order in `decisions`.
#[must_use]
pub fn format_decision_list(decisions: &[DecisionRecord], now_epoch_secs: u64) -> Vec<String> {
    decisions
        .iter()
        .map(|d| {
            let age = format_duration(now_epoch_secs.saturating_sub(d.asked_at_epoch_secs));
            let question = collapse_whitespace(&d.question);
            match &d.answer {
                None => format!("#{} {} {} ({age}): {question}", d.id, d.repo, d.issue),
                Some(ans) => {
                    let answer = collapse_whitespace(&ans.text);
                    let undelivered = if ans.delivery == DeliveryStatus::Undelivered { ", undelivered" } else { "" };
                    format!(
                        "#{} {} {} ({age}, answered{undelivered}): {question} Answer: {answer}",
                        d.id, d.repo, d.issue
                    )
                }
            }
        })
        .collect()
}

/// Formats one decision in full for `egregore decisions show <id>`.
#[must_use]
pub fn format_decision_detail(decision: &DecisionRecord, now_epoch_secs: u64) -> String {
    let age = format_duration(now_epoch_secs.saturating_sub(decision.asked_at_epoch_secs));
    let asked_iso = epoch_secs_to_iso(decision.asked_at_epoch_secs);
    let status = match &decision.answer {
        None => "pending",
        Some(ans) if ans.delivery == DeliveryStatus::Delivered => "answered",
        Some(_) => "answered, undelivered",
    };

    let mut lines = vec![
        format!("Decision #{} ({status})", decision.id),
        format!("Project: {}", decision.repo),
        format!("Issue: {}", decision.issue),
        format!("Terminal: {}", decision.terminal),
        format!("Asked: {asked_iso} ({age} ago)"),
        format!("Question: {}", decision.question),
    ];
    if !decision.options.is_empty() {
        lines.push("Options:".to_owned());
        for (idx, opt) in decision.options.iter().enumerate() {
            lines.push(format!("  {}. {opt}", idx + 1));
        }
    }
    if !decision.recommendation.trim().is_empty() {
        lines.push(format!("Recommendation: {}", decision.recommendation));
    }
    if !decision.context.is_empty() {
        lines.push(format!("Context: {}", decision.context));
    }
    if let Some(ans) = &decision.answer {
        let answered_iso = epoch_secs_to_iso(ans.answered_at_epoch_secs);
        lines.push(format!("Answer: {}", ans.text));
        lines.push(format!("Answered: {answered_iso}"));
        lines.push(format!("Delivery: {}", ans.delivery.as_str()));
    }
    lines.join("\n")
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use egregore_domain::config::TrackerKind;
    use egregore_domain::daemon::QueuedIssue;
    use egregore_domain::daemon::effect::{AppliedEffect, EffectKey};
    use egregore_domain::demiurge::{DEMIURGE_ROLE_LABEL, DEMIURGE_ROLE_VALUE, DEMIURGE_TERMINAL_NAME};
    use egregore_domain::error::{Error, Result};
    use egregore_domain::labels::EgregoreLabel;
    use egregore_domain::ports::{
        ActivityMark, AgentLaunchSpec, BranchUpdate, ClassifierOverrideStat, ClosedIssue, DecisionAnswer,
        DecisionFilter, DecisionNotification, DecisionNotificationRecord, DecisionRecord, DeliveryStatus,
        DemiurgeLaunchSpec, DigestSnapshot, HarnessLauncher, HeldMessage, IssueDraft, IssueId, IssueTracker,
        IssueTransition, LaunchOutcome, LedgerStore, NamedTab, NewDecision, NotificationReceipt, Notifier,
        OverrideRecord, ProjectMirrorState, RepoId, Resolution, RunRecord, SentBackBy, SnagInput, SnagRecord,
        SpecReviewOutcome, SpecSubmission, StackedBase, StatusVerdict, TerminalActivity, TerminalInfo, TrackerIssue,
        TriageVerdictRecord,
    };

    use super::{
        AskRequest, RecordDecisionRequest, answer_decision, ask_decision, ask_decision_and_notify,
        format_decision_detail, format_decision_list, record_answered_decision,
    };

    #[derive(Default)]
    struct FakeLedger {
        rows: Mutex<Vec<DecisionRecord>>,
        notifications: Mutex<Vec<DecisionNotificationRecord>>,
        cursors: Mutex<std::collections::BTreeMap<(String, String), String>>,
    }

    impl FakeLedger {
        fn open_in_memory() -> Result<Self> {
            Ok(Self::default())
        }

        fn unused<T>() -> Result<T> {
            Err(Error::Database("unused in decision test".to_owned()))
        }
    }

    impl LedgerStore for FakeLedger {
        fn record_triage_verdict(&self, _record: &TriageVerdictRecord) -> Result<()> {
            Self::unused()
        }
        fn record_override(&self, _record: &OverrideRecord) -> Result<()> {
            Self::unused()
        }
        fn held_classifiers_for_sha(&self, _repo: &str, _pr: u64, _sha: &str) -> Result<Option<String>> {
            Self::unused()
        }
        fn classifier_override_stats(&self) -> Result<Vec<ClassifierOverrideStat>> {
            Self::unused()
        }
        fn record_run_start(&self, _record: &RunRecord) -> Result<()> {
            Self::unused()
        }
        fn is_harness_in_cooldown(&self, _harness: &str, _now: u64) -> Result<bool> {
            Self::unused()
        }
        fn set_harness_cooldown(&self, _harness: &str, _until: u64, _reason: &str) -> Result<()> {
            Self::unused()
        }
        fn ci_repair_attempts(&self, _repo: &str, _pr: u64, _sha: &str) -> Result<u32> {
            Self::unused()
        }
        fn record_ci_repair_attempt(&self, _repo: &str, _pr: u64, _sha: &str, _wf: &str, _at: &str) -> Result<u32> {
            Self::unused()
        }
        fn handed_over_verdict(&self, _repo: &str, _pr: u64, _sha: &str) -> Result<Option<StatusVerdict>> {
            Self::unused()
        }
        fn record_handed_over_verdict(&self, _repo: &str, _pr: u64, _sha: &str, _v: &StatusVerdict) -> Result<()> {
            Self::unused()
        }
        fn record_spec_submission(&self, _submission: &SpecSubmission) -> Result<()> {
            Self::unused()
        }
        fn spec_submitted(&self, _repo: &RepoId, _issue: &IssueId, _episode: u64) -> Result<bool> {
            Self::unused()
        }
        fn record_resolution(&self, _resolution: &Resolution) -> Result<()> {
            Self::unused()
        }
        fn resolution_on_branch(&self, _r: &RepoId, _b: &str, _t: TrackerKind) -> Result<Option<Resolution>> {
            Self::unused()
        }
        fn is_effect_applied(&self, _key: &EffectKey) -> Result<bool> {
            Self::unused()
        }
        fn record_effect(&self, _key: &EffectKey, _applied_at: u64) -> Result<()> {
            Self::unused()
        }
        fn applied_effects(&self, _kind: &str, _subject: &str) -> Result<Vec<AppliedEffect>> {
            Self::unused()
        }
        fn load_agent_activity(&self) -> Result<Vec<ActivityMark>> {
            Self::unused()
        }
        fn save_agent_activity(&self, _marks: &[ActivityMark]) -> Result<()> {
            Self::unused()
        }
        fn count_effects(&self, _kind: &str, _subject: &str) -> Result<u64> {
            Self::unused()
        }
        fn load_project_mirror(&self, _repo: &RepoId) -> Result<ProjectMirrorState> {
            Self::unused()
        }
        fn save_project_mirror(&self, _repo: &RepoId, _state: &ProjectMirrorState) -> Result<()> {
            Self::unused()
        }
        fn record_branch_update(&self, _repo: &RepoId, _update: &BranchUpdate) -> Result<()> {
            Self::unused()
        }
        fn latest_branch_updates(&self, _repo: &RepoId) -> Result<Vec<BranchUpdate>> {
            Self::unused()
        }
        fn record_stacked_base(&self, _r: &RepoId, _pr: u64, _b: &str, _at: u64) -> Result<()> {
            Self::unused()
        }
        fn stacked_bases(&self, _repo: &RepoId) -> Result<Vec<StackedBase>> {
            Self::unused()
        }
        fn replace_held_messages(&self, _repo: &str, _held: &[HeldMessage], _at: u64) -> Result<()> {
            Self::unused()
        }
        fn held_messages(&self, _repo: &str) -> Result<Vec<(HeldMessage, u64)>> {
            Self::unused()
        }
        fn upsert_snag(&self, _fingerprint: &str, _input: &SnagInput) -> Result<SnagRecord> {
            Self::unused()
        }
        fn link_snag_issue(&self, _fingerprint: &str, _issue_number: u64) -> Result<()> {
            Self::unused()
        }
        fn list_recent_snags(&self, _limit: usize) -> Result<Vec<SnagRecord>> {
            Self::unused()
        }
        fn last_digest_cursor(&self) -> Result<Option<String>> {
            Self::unused()
        }
        fn record_digest_sent(&self, _sent_at: &str, _cursor_at: &str) -> Result<()> {
            Self::unused()
        }
        fn digest_snapshot(&self, _since_iso: Option<&str>) -> Result<DigestSnapshot> {
            Self::unused()
        }
        fn record_decision(&self, decision: &NewDecision) -> Result<u64> {
            let mut rows = self.rows.lock().map_err(|err| Error::Database(err.to_string()))?;
            let id = u64::try_from(rows.len() + 1).map_err(|err| Error::Database(err.to_string()))?;
            rows.push(DecisionRecord {
                id,
                repo: decision.repo.clone(),
                issue: decision.issue.clone(),
                terminal: decision.terminal.clone(),
                question: decision.question.clone(),
                options: decision.options.clone(),
                recommendation: decision.recommendation.clone(),
                context: decision.context.clone(),
                asked_at_epoch_secs: decision.asked_at_epoch_secs,
                answer: None,
            });
            Ok(id)
        }
        fn get_decision(&self, id: u64) -> Result<Option<DecisionRecord>> {
            let rows = self.rows.lock().map_err(|err| Error::Database(err.to_string()))?;
            Ok(rows.iter().find(|r| r.id == id).cloned())
        }
        fn list_decisions(&self, filter: DecisionFilter) -> Result<Vec<DecisionRecord>> {
            let rows = self.rows.lock().map_err(|err| Error::Database(err.to_string()))?;
            let mut list: Vec<DecisionRecord> =
                rows.iter().filter(|r| filter == DecisionFilter::All || r.is_pending()).cloned().collect();
            list.sort_by_key(|r| (r.asked_at_epoch_secs, r.id));
            Ok(list)
        }
        fn pending_decisions_count(&self, repo: &RepoId, issue: &IssueId) -> Result<u64> {
            let rows = self.rows.lock().map_err(|err| Error::Database(err.to_string()))?;
            let count = rows.iter().filter(|r| r.is_pending() && &r.repo == repo && &r.issue == issue).count();
            u64::try_from(count).map_err(|err| Error::Database(err.to_string()))
        }
        fn record_decision_answer(
            &self,
            id: u64,
            answer: &str,
            answered_at_epoch_secs: u64,
            delivery: DeliveryStatus,
        ) -> Result<()> {
            let mut rows = self.rows.lock().map_err(|err| Error::Database(err.to_string()))?;
            let row = rows.iter_mut().find(|r| r.id == id).ok_or_else(|| Error::Database("missing".to_owned()))?;
            row.answer = Some(DecisionAnswer { text: answer.to_owned(), answered_at_epoch_secs, delivery });
            Ok(())
        }
        fn set_decision_delivery(&self, id: u64, delivery: DeliveryStatus) -> Result<()> {
            let mut rows = self.rows.lock().map_err(|err| Error::Database(err.to_string()))?;
            let row = rows.iter_mut().find(|r| r.id == id).ok_or_else(|| Error::Database("missing".to_owned()))?;
            if let Some(ans) = &mut row.answer {
                ans.delivery = delivery;
            }
            Ok(())
        }
        fn is_model_in_cooldown(&self, _harness: &str, _model: &str, _now: u64) -> Result<bool> {
            Self::unused()
        }
        fn set_model_cooldown(&self, _harness: &str, _model: &str, _until: u64, _reason: &str) -> Result<()> {
            Self::unused()
        }
        fn record_spec_review(
            &self,
            _repo: &RepoId,
            _issue: &IssueId,
            _episode: u64,
            _outcome: SpecReviewOutcome,
            _at: u64,
        ) -> Result<()> {
            Self::unused()
        }
        fn spec_reviewed(&self, _repo: &RepoId, _issue: &IssueId, _episode: u64) -> Result<bool> {
            Self::unused()
        }
        fn record_decision_notification(&self, record: &DecisionNotificationRecord) -> Result<()> {
            self.notifications.lock().map_err(|err| Error::Database(err.to_string()))?.push(record.clone());
            Ok(())
        }
        fn list_decision_notifications(&self, channel: &str) -> Result<Vec<DecisionNotificationRecord>> {
            let list = self.notifications.lock().map_err(|err| Error::Database(err.to_string()))?;
            Ok(list.iter().filter(|r| r.channel == channel).cloned().collect())
        }
        fn notification_cursor(&self, channel: &str, external_channel_id: &str) -> Result<Option<String>> {
            let cursors = self.cursors.lock().map_err(|err| Error::Database(err.to_string()))?;
            Ok(cursors.get(&(channel.to_owned(), external_channel_id.to_owned())).cloned())
        }
        fn set_notification_cursor(&self, channel: &str, external_channel_id: &str, cursor: &str) -> Result<()> {
            self.cursors
                .lock()
                .map_err(|err| Error::Database(err.to_string()))?
                .insert((channel.to_owned(), external_channel_id.to_owned()), cursor.to_owned());
            Ok(())
        }
    }

    #[derive(Default)]
    struct FakeTracker {
        calls: Mutex<Vec<String>>,
    }

    impl FakeTracker {
        fn recorded(&self) -> Vec<String> {
            self.calls.lock().expect("lock").clone()
        }
    }

    impl IssueTracker for FakeTracker {
        fn get_issue(&self, _id: &IssueId) -> Result<TrackerIssue> {
            Err(Error::Tracker("unused".to_owned()))
        }
        fn list_open_issues(&self) -> Result<Vec<QueuedIssue>> {
            Ok(Vec::new())
        }
        fn list_closed_unreleased_issues(&self) -> Result<Vec<ClosedIssue>> {
            Ok(Vec::new())
        }
        fn release_issue(&self, _id: &IssueId, _labels: &[String]) -> Result<()> {
            Ok(())
        }
        fn claim_issue(&self, _id: &IssueId) -> Result<IssueTransition> {
            Err(Error::Tracker("unused".to_owned()))
        }
        fn move_issue_labels(
            &self,
            _id: &IssueId,
            _removed: &[EgregoreLabel],
            _added: &[EgregoreLabel],
        ) -> Result<IssueTransition> {
            Err(Error::Tracker("unused".to_owned()))
        }
        fn mark_ready(&self, _id: &IssueId, _note: Option<&str>) -> Result<()> {
            Ok(())
        }
        fn drop_claim(&self, _id: &IssueId, _note: &str) -> Result<()> {
            Ok(())
        }
        fn mark_not_ready(&self, _id: &IssueId, _by: SentBackBy, _reasons: &[String]) -> Result<()> {
            Ok(())
        }
        fn close_as_solved(&self, _id: &IssueId, _comment: &str) -> Result<()> {
            Ok(())
        }
        fn write_spec(&self, _id: &IssueId, _spec: &str) -> Result<()> {
            Ok(())
        }
        fn stage(&self, _id: &IssueId) -> Result<egregore_domain::ports::IssueStageState> {
            Ok(egregore_domain::ports::IssueStageState {
                stage: egregore_domain::ports::Stage::InProgress,
                actor: None,
                previous_stage: None,
            })
        }
        fn set_stage(&self, _id: &IssueId, _stage: egregore_domain::ports::Stage) -> Result<IssueTransition> {
            Ok(IssueTransition::Labels { removed: Vec::new(), added: Vec::new() })
        }
        fn revert_stage(
            &self,
            _id: &IssueId,
            _to: egregore_domain::ports::Stage,
            _note: &str,
        ) -> Result<IssueTransition> {
            Ok(IssueTransition::Labels { removed: Vec::new(), added: Vec::new() })
        }
        fn create_issue(&self, _draft: &IssueDraft) -> Result<IssueId> {
            Err(Error::Tracker("unused".to_owned()))
        }
        fn mark_awaiting_decision(&self, id: &IssueId) -> Result<()> {
            self.calls.lock().map_err(|err| Error::Tracker(err.to_string()))?.push(format!("mark:{id}"));
            Ok(())
        }
        fn clear_awaiting_decision(&self, id: &IssueId) -> Result<()> {
            self.calls.lock().map_err(|err| Error::Tracker(err.to_string()))?.push(format!("clear:{id}"));
            Ok(())
        }
    }

    #[derive(Clone, Default)]
    struct FakeLauncher {
        sent: Arc<Mutex<Vec<(String, String)>>>,
        terminals: Vec<TerminalInfo>,
        gone: bool,
    }

    impl HarnessLauncher for FakeLauncher {
        fn list_terminals(&self) -> Result<Vec<TerminalInfo>> {
            Ok(self.terminals.clone())
        }
        fn launch(&self, _spec: &AgentLaunchSpec) -> Result<LaunchOutcome> {
            Err(Error::Config("unused".to_owned()))
        }
        fn launch_demiurge(&self, _spec: &DemiurgeLaunchSpec) -> Result<LaunchOutcome> {
            Err(Error::Config("unused".to_owned()))
        }
        fn send(&self, address: &str, text: &str) -> Result<()> {
            if self.gone {
                return Err(Error::TerminalGone(format!("terminal {address} exited")));
            }
            self.sent.lock().map_err(|err| Error::Config(err.to_string()))?.push((address.to_owned(), text.to_owned()));
            Ok(())
        }
        fn kill_and_remove(&self, _address: &str) -> Result<()> {
            Ok(())
        }
        fn name_pending_tabs(&self, _terminals: &[TerminalInfo]) -> Result<Vec<NamedTab>> {
            Ok(Vec::new())
        }
    }

    fn repo() -> RepoId {
        RepoId::parse("acme/app").expect("repo")
    }

    fn options() -> Vec<String> {
        vec!["Use SQLite".to_owned(), "Use JSON".to_owned()]
    }

    #[test]
    fn ask_requires_hc_terminal_and_two_options() {
        let tracker = FakeTracker::default();
        let ledger = FakeLedger::open_in_memory().expect("ledger");
        let repo = repo();
        let opts = options();

        let outside_hc = ask_decision(
            &tracker,
            &ledger,
            &AskRequest {
                repo: &repo,
                issue: &IssueId::GitHub(12),
                terminal: None,
                question: "Where?",
                options: &opts,
                recommendation: "Use SQLite",
                context: "",
                now_epoch_secs: 100,
            },
        );
        assert!(outside_hc.expect_err("outside hc").to_string().contains("HC_TERMINAL_ID"));

        let one_opt = vec!["Only one".to_owned()];
        let too_few = ask_decision(
            &tracker,
            &ledger,
            &AskRequest {
                repo: &repo,
                issue: &IssueId::GitHub(12),
                terminal: Some("t111"),
                question: "Where?",
                options: &one_opt,
                recommendation: "Only one",
                context: "",
                now_epoch_secs: 100,
            },
        );
        assert!(too_few.expect_err("one option").to_string().contains("at least two"));
        assert!(tracker.recorded().is_empty());
    }

    #[test]
    fn first_ask_marks_awaiting_decision_and_last_answer_clears_it() {
        let tracker = FakeTracker::default();
        let ledger = FakeLedger::open_in_memory().expect("ledger");
        let launcher = FakeLauncher::default();
        let repo = repo();
        let issue = IssueId::GitHub(12);
        let opts = options();

        let d1 = ask_decision(
            &tracker,
            &ledger,
            &AskRequest {
                repo: &repo,
                issue: &issue,
                terminal: Some("t111"),
                question: "First?",
                options: &opts,
                recommendation: "Use SQLite",
                context: "Need persistence",
                now_epoch_secs: 100,
            },
        )
        .expect("ask 1");
        let d2 = ask_decision(
            &tracker,
            &ledger,
            &AskRequest {
                repo: &repo,
                issue: &issue,
                terminal: Some("t111"),
                question: "Second?",
                options: &opts,
                recommendation: "Use JSON",
                context: "",
                now_epoch_secs: 200,
            },
        )
        .expect("ask 2");

        assert_eq!(tracker.recorded(), ["mark:#12"]);

        let out1 = answer_decision(&tracker, &ledger, &launcher, d1, "Use SQLite", 300).expect("answer 1");
        assert_eq!(out1.delivery, DeliveryStatus::Delivered);
        assert_eq!(tracker.recorded(), ["mark:#12"]);

        let out2 = answer_decision(&tracker, &ledger, &launcher, d2, "Use JSON", 400).expect("answer 2");
        assert_eq!(out2.delivery, DeliveryStatus::Delivered);
        assert_eq!(tracker.recorded(), ["mark:#12", "clear:#12"]);

        let sent = launcher.sent.lock().expect("lock");
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].0, "t111");
        assert!(sent[0].1.contains(&format!("Decision #{d1}")));
        assert!(sent[0].1.contains("First?"));
        assert!(sent[0].1.contains("Use SQLite"));
    }

    #[test]
    fn answer_on_gone_terminal_marks_undelivered_and_second_answer_fails() {
        let tracker = FakeTracker::default();
        let ledger = FakeLedger::open_in_memory().expect("ledger");
        let launcher = FakeLauncher { gone: true, ..FakeLauncher::default() };
        let repo = repo();
        let opts = options();

        let id = ask_decision(
            &tracker,
            &ledger,
            &AskRequest {
                repo: &repo,
                issue: &IssueId::GitHub(9),
                terminal: Some("t999"),
                question: "Port?",
                options: &opts,
                recommendation: "Use SQLite",
                context: "Context",
                now_epoch_secs: 1_700_000_000,
            },
        )
        .expect("ask");

        let outcome = answer_decision(&tracker, &ledger, &launcher, id, "Use SQLite", 1_700_000_120).expect("answer");
        assert_eq!(outcome.delivery, DeliveryStatus::Undelivered);
        assert!(outcome.delivery_note.is_some());
        assert_eq!(tracker.recorded(), ["mark:#9", "clear:#9"]);

        let second = answer_decision(&tracker, &ledger, &launcher, id, "Use JSON", 1_700_000_200);
        let msg = second.expect_err("second answer").to_string();
        assert!(msg.contains("already answered at 2023-11-14T22:15:20Z"), "{msg}");

        let all = ledger.list_decisions(DecisionFilter::All).expect("all");
        let lines = format_decision_list(&all, 1_700_000_300);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("answered, undelivered"), "{}", lines[0]);

        let detail = format_decision_detail(&all[0], 1_700_000_300);
        assert!(detail.contains("Decision #1 (answered, undelivered)"), "{detail}");
        assert!(detail.contains("1. Use SQLite"), "{detail}");
        assert!(detail.contains("Delivery: undelivered"), "{detail}");
    }

    struct StubNotifier {
        channel: &'static str,
        fail: bool,
        sent: Arc<Mutex<Vec<u64>>>,
    }

    impl Notifier for StubNotifier {
        fn name(&self) -> &'static str {
            self.channel
        }
        fn notify(&self, notification: &DecisionNotification) -> Result<NotificationReceipt> {
            if self.fail {
                return Err(Error::Http("webhook down".to_owned()));
            }
            self.sent.lock().map_err(|err| Error::Http(err.to_string()))?.push(notification.decision_id);
            Ok(NotificationReceipt {
                external_channel_id: Some("dm-1".to_owned()),
                external_message_id: Some(format!("msg-{}", notification.decision_id)),
            })
        }
    }

    #[test]
    fn ask_notifies_demiurge_and_notifiers_and_survives_notifier_failure() {
        let tracker = FakeTracker::default();
        let ledger = FakeLedger::open_in_memory().expect("ledger");
        let launcher = FakeLauncher {
            terminals: vec![TerminalInfo {
                address: "t-demiurge".to_owned(),
                name: Some(DEMIURGE_TERMINAL_NAME.to_owned()),
                cwd: std::path::PathBuf::from("/repo"),
                status_state: "working".to_owned(),
                labels: std::collections::BTreeMap::from([(
                    DEMIURGE_ROLE_LABEL.to_owned(),
                    DEMIURGE_ROLE_VALUE.to_owned(),
                )]),
                activity: TerminalActivity::default(),
            }],
            ..FakeLauncher::default()
        };
        let repo = repo();
        let opts = options();
        let sent_ok = Arc::new(Mutex::new(Vec::new()));
        let ok_notifier = StubNotifier { channel: "discord", fail: false, sent: Arc::clone(&sent_ok) };
        let bad_notifier = StubNotifier { channel: "herdr", fail: true, sent: Arc::new(Mutex::new(Vec::new())) };

        let outcome = ask_decision_and_notify(
            &tracker,
            &ledger,
            Some(&launcher),
            &[&ok_notifier, &bad_notifier],
            None,
            &AskRequest {
                repo: &repo,
                issue: &IssueId::GitHub(12),
                terminal: Some("t111"),
                question: "Which store?",
                options: &opts,
                recommendation: "Use SQLite",
                context: "",
                now_epoch_secs: 100,
            },
        )
        .expect("ask succeeds even when one notifier fails");

        assert!(outcome.notified_demiurge);
        assert_eq!(outcome.notification_errors.len(), 1);
        assert_eq!(outcome.notification_errors[0].0, "herdr");
        assert_eq!(*sent_ok.lock().expect("lock"), [outcome.id]);
        assert_eq!(ledger.notification_cursor("discord", "dm-1").expect("cursor").as_deref(), Some("msg-1"));
        let sent = launcher.sent.lock().expect("lock");
        assert_eq!(sent[0].0, "t-demiurge");
        assert!(sent[0].1.contains("Decision #1 raised for acme/app #12"));
    }

    #[test]
    fn record_answered_decision_stores_conversational_decision_as_delivered() {
        let ledger = FakeLedger::open_in_memory().expect("ledger");
        let repo = repo();
        let rec = record_answered_decision(
            &ledger,
            &RecordDecisionRequest {
                repo: &repo,
                issue: &IssueId::GitHub(125),
                question: "DM or channel?",
                answer: "DM maintainer",
                context: "In conversation",
                now_epoch_secs: 500,
            },
        )
        .expect("record");

        assert_eq!(rec.terminal, "demiurge");
        let ans = rec.answer.expect("answered");
        assert_eq!(ans.text, "DM maintainer");
        assert_eq!(ans.delivery, DeliveryStatus::Delivered);
    }
}
