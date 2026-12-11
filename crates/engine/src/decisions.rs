//! Agent-to-maintainer decision queue: asking, listing, and answering decisions.

use egregore_domain::daemon::stall::format_duration;
use egregore_domain::daemon_log::DaemonEvent;
use egregore_domain::decision_scheme::DecisionScheme;
use egregore_domain::demiurge::is_demiurge_terminal;
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{
    DaemonLog, DecisionLinks, DecisionNotification, DecisionNotificationRecord, DecisionRecord, DeliveryStatus,
    HarnessLauncher, IssueId, LedgerStore, NewDecision, Notifier, RepoId, RequestedFile,
};

use crate::time::epoch_secs_to_iso;

/// Input to [`ask_decision`], recorded when an agent hits an open decision during implementation or repair, or needs
/// approval to change files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskRequest<'a> {
    pub repo: &'a RepoId,
    pub issue: &'a IssueId,
    pub terminal: Option<&'a str>,
    pub question: &'a str,
    pub why: &'a str,
    pub options: &'a [String],
    pub recommendation: &'a str,
    pub context: &'a str,
    /// Files an approval request names, each already checked to name one file. Empty for a decision.
    pub files: &'a [RequestedFile],
    pub links: &'a DecisionLinks,
    pub now_epoch_secs: u64,
}

/// Maintainer's reply to a pending decision or approval request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply<'a> {
    /// Free-text answer to a decision.
    Text(&'a str),
    /// Verdict on an approval request, with an optional note.
    Verdict { approve: bool, note: &'a str },
}

/// Reads a reply written in a chat channel. On an approval request, a reply that opens with "approve" or "refuse"
/// (any case, past tense too) is that verdict, with the rest as its note; any other reply stays text, which
/// [`answer_text`] refuses for an approval.
#[must_use]
pub fn channel_reply<'a>(decision: &DecisionRecord, text: &'a str) -> Reply<'a> {
    let text = text.trim();
    if !decision.is_approval() {
        return Reply::Text(text);
    }
    let (word, note) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    match word.trim_end_matches(['.', ',', ':', '!']).to_lowercase().as_str() {
        "approve" | "approved" => Reply::Verdict { approve: true, note: note.trim() },
        "refuse" | "refused" => Reply::Verdict { approve: false, note: note.trim() },
        _ => Reply::Text(text),
    }
}

/// Options every approval request offers.
const APPROVAL_OPTIONS: [&str; 2] = ["Approve", "Refuse"];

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

/// Records a pending decision, or an approval request when `req.files` is not empty, in `ledger` and returns its ID.
///
/// # Errors
///
/// Returns [`Error::Validation`] when `req.terminal` is missing or blank (must run inside an `hc` terminal). For a
/// decision, also when `req.question`, `req.why`, or `req.recommendation` is blank, or when fewer than two non-empty
/// options are given; for an approval request, when a file's reason is blank. Returns ledger errors if persistence
/// fails.
pub fn ask_decision(ledger: &dyn LedgerStore, req: &AskRequest<'_>) -> Result<u64> {
    let terminal = req.terminal.map(str::trim).filter(|t| !t.is_empty()).ok_or_else(|| {
        Error::Validation("egregore decision ask must run inside an hc terminal (HC_TERMINAL_ID is not set)".to_owned())
    })?;
    let new = if req.files.is_empty() { new_decision(req, terminal)? } else { new_approval(req, terminal)? };
    ledger.record_decision(&new)
}

fn new_decision(req: &AskRequest<'_>, terminal: &str) -> Result<NewDecision> {
    let question = req.question.trim();
    if question.is_empty() {
        return Err(Error::Validation("--question must not be empty".to_owned()));
    }
    if req.options.len() < 2 {
        return Err(Error::Validation("egregore decision ask requires at least two --option values".to_owned()));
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
    let why = req.why.trim();
    if why.is_empty() {
        return Err(Error::Validation("--why must say what forced the question now".to_owned()));
    }
    Ok(NewDecision {
        question: question.to_owned(),
        why: why.to_owned(),
        options,
        recommendation: recommendation.to_owned(),
        ..base_decision(req, terminal)
    })
}

fn new_approval(req: &AskRequest<'_>, terminal: &str) -> Result<NewDecision> {
    let files = req
        .files
        .iter()
        .map(|file| {
            let reason = file.reason.trim();
            if reason.is_empty() {
                return Err(Error::Validation(format!("--file {} needs a reason", file.path)));
            }
            Ok(RequestedFile { path: file.path.trim().to_owned(), reason: reason.to_owned() })
        })
        .collect::<Result<Vec<_>>>()?;
    let count = files.len();
    let noun = if count == 1 { "file" } else { "files" };
    Ok(NewDecision {
        question: format!("Approve changes to {count} {noun}?"),
        options: APPROVAL_OPTIONS.map(str::to_owned).to_vec(),
        files,
        ..base_decision(req, terminal)
    })
}

/// Returns the parts every record shares, with an empty question, why, options, recommendation, and files.
fn base_decision(req: &AskRequest<'_>, terminal: &str) -> NewDecision {
    NewDecision {
        repo: req.repo.clone(),
        issue: req.issue.clone(),
        terminal: terminal.to_owned(),
        question: String::new(),
        why: String::new(),
        options: Vec::new(),
        recommendation: String::new(),
        context: req.context.trim().to_owned(),
        files: Vec::new(),
        links: req.links.clone(),
        asked_at_epoch_secs: req.now_epoch_secs,
    }
}

/// Records a decision via [`ask_decision`], notifies a live demiurge if one exists, and sends notifications through
/// each configured [`Notifier`]. Notification failures are logged and returned in `notification_errors` without
/// failing `ask`.
///
/// # Errors
///
/// Returns [`Error::Validation`] or ledger errors from [`ask_decision`] or from recording a notification receipt.
pub fn ask_decision_and_notify(
    ledger: &dyn LedgerStore,
    launcher: Option<&dyn HarnessLauncher>,
    notifiers: &[&dyn Notifier],
    log: Option<&dyn DaemonLog>,
    req: &AskRequest<'_>,
) -> Result<AskOutcome> {
    let id = ask_decision(ledger, req)?;
    let recorded =
        ledger.get_decision(id)?.ok_or_else(|| Error::Database(format!("decision #{id} disappeared after insert")))?;
    let notified_demiurge = notify_live_demiurge(launcher, log, &recorded);
    let mut notification_errors = Vec::new();
    let payload = DecisionNotification {
        decision_id: id,
        repo: recorded.repo,
        issue: recorded.issue,
        question: recorded.question,
        why: recorded.why,
        options: recorded.options,
        recommendation: recorded.recommendation,
        context: recorded.context,
        files: recorded.files,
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
    decision: &DecisionRecord,
) -> bool {
    let Some(launcher) = launcher else {
        return false;
    };
    let terminals = match launcher.list_terminals() {
        Ok(list) => list,
        Err(err) => {
            if let Some(log) = log {
                drop(log.record(&DaemonEvent::CallFailed {
                    repo: Some(&decision.repo),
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
    let question = collapse_whitespace(&decision.question);
    let note = DECISION_RAISED_NOTE
        .replace("{{id}}", &decision.id.to_string())
        .replace("{{repo}}", &decision.repo.to_string())
        .replace("{{issue}}", &decision.issue.to_string())
        .replace("{{question}}", &question);
    match launcher.send(&demiurge.address, &note) {
        Ok(()) => true,
        Err(err) => {
            if let Some(log) = log {
                drop(log.record(&DaemonEvent::CallFailed {
                    repo: Some(&decision.repo),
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
        why: String::new(),
        options: Vec::new(),
        recommendation: String::new(),
        context: req.context.trim().to_owned(),
        files: Vec::new(),
        links: DecisionLinks::default(),
        asked_at_epoch_secs: req.now_epoch_secs,
    })?;
    ledger.record_decision_answer(id, answer, req.now_epoch_secs, DeliveryStatus::Delivered)?;
    ledger.get_decision(id)?.ok_or_else(|| Error::Database(format!("decision #{id} disappeared after insert")))
}

/// Formats the message sent to the asking agent's terminal when a decision is answered.
#[must_use]
pub fn format_answer_message(decision: &DecisionRecord, answer: &str) -> String {
    DECISION_ANSWER_MESSAGE
        .replace("{{id}}", &decision.id.to_string())
        .replace("{{repo}}", &decision.repo.to_string())
        .replace("{{issue}}", &decision.issue.to_string())
        .replace("{{question}}", &decision.question)
        .replace("{{answer}}", answer)
}

const DECISION_ANSWER_MESSAGE: &str = include_str!("prompts/decision_answer_message.md").trim_ascii_end();
const DECISION_RAISED_NOTE: &str = include_str!("prompts/decision_raised_note.md").trim_ascii_end();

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

/// Returns the answer text `reply` records on `decision`: free text for a decision, and `Approved.` or `Refused.`
/// followed by any note for an approval request.
///
/// # Errors
///
/// Returns [`Error::Validation`] for a blank text answer, a verdict on a decision, or free text on an approval request.
pub fn answer_text(decision: &DecisionRecord, reply: Reply<'_>) -> Result<String> {
    match (decision.is_approval(), reply) {
        (false, Reply::Text(text)) if !text.trim().is_empty() => Ok(text.trim().to_owned()),
        (false, Reply::Text(_)) => Err(Error::Validation("answer text must not be empty".to_owned())),
        (false, Reply::Verdict { .. }) => Err(Error::Validation(format!(
            "decision #{} is a question, not an approval request; answer it with text",
            decision.id
        ))),
        (true, Reply::Verdict { approve, note }) => {
            let verdict = if approve { "Approved." } else { "Refused." };
            let note = note.trim();
            Ok(if note.is_empty() { verdict.to_owned() } else { format!("{verdict} {note}") })
        }
        (true, Reply::Text(_)) => Err(Error::Validation(format!(
            "decision #{} asks approval to change files; answer it with --verdict approve or --verdict refuse",
            decision.id
        ))),
    }
}

/// Records the maintainer's `reply` on decision `id` and sends the answer to the asking terminal.
///
/// # Errors
///
/// Returns [`Error::Validation`] if `reply` does not fit the decision (see [`answer_text`]), `id` does not exist, or
/// `id` was already answered. Returns ledger or launcher errors, except [`Error::TerminalGone`], which keeps the
/// answer marked [`DeliveryStatus::Undelivered`].
pub fn answer_decision(
    ledger: &dyn LedgerStore,
    launcher: &dyn HarnessLauncher,
    id: u64,
    reply: Reply<'_>,
    now_epoch_secs: u64,
) -> Result<AnswerOutcome> {
    let decision =
        ledger.get_decision(id)?.ok_or_else(|| Error::Validation(format!("decision #{id} was not found")))?;
    ensure_pending(&decision)?;
    let text = answer_text(&decision, reply)?;

    ledger.record_decision_answer(id, &text, now_epoch_secs, DeliveryStatus::Undelivered)?;

    let message = format_answer_message(&decision, &text);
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

/// Keeps the decisions asked or answered at or after `since_epoch_secs`, in their order.
#[must_use]
pub fn decisions_since(decisions: Vec<DecisionRecord>, since_epoch_secs: u64) -> Vec<DecisionRecord> {
    decisions
        .into_iter()
        .filter(|d| {
            d.asked_at_epoch_secs >= since_epoch_secs
                || d.answer.as_ref().is_some_and(|ans| ans.answered_at_epoch_secs >= since_epoch_secs)
        })
        .collect()
}

/// Lists answered decisions newest answer first, keeping only those `find` matches when given: its number (`12` or
/// `#12`), or every word of it appearing, in any case, in the question or the answer.
#[must_use]
pub fn decision_history(decisions: Vec<DecisionRecord>, find: Option<&str>) -> Vec<DecisionRecord> {
    let query = find.map(str::trim).filter(|q| !q.is_empty());
    let mut answered: Vec<DecisionRecord> = decisions
        .into_iter()
        .filter(|d| d.answer.is_some())
        .filter(|d| query.is_none_or(|q| history_matches(d, q)))
        .collect();
    answered.sort_by_key(|d| std::cmp::Reverse((d.answer.as_ref().map(|a| a.answered_at_epoch_secs), d.id)));
    answered
}

fn history_matches(decision: &DecisionRecord, query: &str) -> bool {
    if query.trim_start_matches('#').parse::<u64>().is_ok_and(|number| decision.id == number) {
        return true;
    }
    let answer = decision.answer.as_ref().map_or("", |a| a.text.as_str());
    let haystack = format!("{} {answer}", decision.question).to_lowercase();
    query.to_lowercase().split_whitespace().all(|word| haystack.contains(word))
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

    let kind = if decision.is_approval() { "Approval request" } else { "Decision" };
    let mut lines = vec![
        format!("{kind} #{} ({status})", decision.id),
        format!("Terminal: {}", decision.terminal),
        format!("Asked: {asked_iso} ({age} ago)"),
    ];
    let issue = format!("{} {}", decision.repo, decision.issue);
    lines.extend(scheme_of(decision, &issue).lines());
    lines.extend(decision.files.iter().map(|file| format!("File: {} ({})", file.path, file.reason)));
    if let Some(ans) = &decision.answer {
        let answered_iso = epoch_secs_to_iso(ans.answered_at_epoch_secs);
        lines.push(format!("Answer: {}", ans.text));
        lines.push(format!("Answered: {answered_iso}"));
        lines.push(format!("Delivery: {}", ans.delivery.as_str()));
    }
    lines.join("\n")
}

/// Returns `decision` in the decision scheme, with `issue` as its display form.
#[must_use]
pub fn scheme_of<'a>(decision: &'a DecisionRecord, issue: &'a str) -> DecisionScheme<'a> {
    DecisionScheme {
        question: &decision.question,
        issue,
        why: &decision.why,
        options: &decision.options,
        recommendation: &decision.recommendation,
        background: &decision.context,
    }
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use egregore_domain::config::TrackerKind;
    use egregore_domain::daemon::effect::{AppliedEffect, EffectKey, RecordedEffect};
    use egregore_domain::demiurge::{DEMIURGE_ROLE_LABEL, DEMIURGE_ROLE_VALUE, DEMIURGE_TERMINAL_NAME};
    use egregore_domain::error::{Error, Result};
    use egregore_domain::fingerprint::Fingerprint;
    use egregore_domain::ports::{
        ActivityMark, AgentLaunchSpec, BranchUpdate, ClassifierOverrideStat, DecisionAnswer, DecisionFilter,
        DecisionLinks, DecisionNotification, DecisionNotificationRecord, DecisionRecord, DeliveryStatus,
        DemiurgeLaunchSpec, DigestSnapshot, HarnessLauncher, HeldMessage, IssueId, LaunchOutcome, LedgerStore,
        NamedTab, NewDecision, NotificationReceipt, Notifier, OverrideRecord, ProjectMirrorState, RepoId,
        RequestedFile, Resolution, RunRecord, SnagInput, SnagRecord, SpecReviewOutcome, SpecSubmission, StackedBase,
        StatusVerdict, TerminalActivity, TerminalInfo, TriageVerdictRecord,
    };

    use super::{
        AskRequest, RecordDecisionRequest, Reply, answer_decision, ask_decision, ask_decision_and_notify,
        channel_reply, decision_history, decisions_since, format_decision_detail, format_decision_list,
        record_answered_decision,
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
        fn record_fingerprint(&self, _repo: &RepoId, _issue: &IssueId, _fp: &Fingerprint) -> Result<Fingerprint> {
            Self::unused()
        }
        fn fingerprints(&self, _repo: &RepoId, _tracker: TrackerKind) -> Result<Vec<(IssueId, Fingerprint)>> {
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
        fn effects_of_kind(&self, _kind: &str) -> Result<Vec<RecordedEffect>> {
            Self::unused()
        }
        fn open_pull_request_on_branch(&self, _repo: &RepoId, _branch: &str) -> Result<Option<u64>> {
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
                why: decision.why.clone(),
                context: decision.context.clone(),
                files: decision.files.clone(),
                links: decision.links.clone(),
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
        let ledger = FakeLedger::open_in_memory().expect("ledger");
        let repo = repo();
        let opts = options();

        let outside_hc = ask_decision(
            &ledger,
            &AskRequest {
                repo: &repo,
                issue: &IssueId::GitHub(12),
                terminal: None,
                question: "Where?",
                why: "The schema blocks the next step.",
                options: &opts,
                recommendation: "Use SQLite",
                context: "",
                files: &[],
                links: &DecisionLinks::default(),
                now_epoch_secs: 100,
            },
        );
        assert!(outside_hc.expect_err("outside hc").to_string().contains("HC_TERMINAL_ID"));

        let one_opt = vec!["Only one".to_owned()];
        let too_few = ask_decision(
            &ledger,
            &AskRequest {
                repo: &repo,
                issue: &IssueId::GitHub(12),
                terminal: Some("t111"),
                question: "Where?",
                why: "The schema blocks the next step.",
                options: &one_opt,
                recommendation: "Only one",
                context: "",
                files: &[],
                links: &DecisionLinks::default(),
                now_epoch_secs: 100,
            },
        );
        assert!(too_few.expect_err("one option").to_string().contains("at least two"));
    }

    #[test]
    fn each_answer_reaches_the_terminal_that_asked() {
        let ledger = FakeLedger::open_in_memory().expect("ledger");
        let launcher = FakeLauncher::default();
        let repo = repo();
        let issue = IssueId::GitHub(12);
        let opts = options();

        let d1 = ask_decision(
            &ledger,
            &AskRequest {
                repo: &repo,
                issue: &issue,
                terminal: Some("t111"),
                question: "First?",
                why: "The schema blocks the next step.",
                options: &opts,
                recommendation: "Use SQLite",
                context: "Need persistence",
                files: &[],
                links: &DecisionLinks::default(),
                now_epoch_secs: 100,
            },
        )
        .expect("ask 1");
        let d2 = ask_decision(
            &ledger,
            &AskRequest {
                repo: &repo,
                issue: &issue,
                terminal: Some("t111"),
                question: "Second?",
                why: "The schema blocks the next step.",
                options: &opts,
                recommendation: "Use JSON",
                context: "",
                files: &[],
                links: &DecisionLinks::default(),
                now_epoch_secs: 200,
            },
        )
        .expect("ask 2");

        let out1 = answer_decision(&ledger, &launcher, d1, Reply::Text("Use SQLite"), 300).expect("answer 1");
        assert_eq!(out1.delivery, DeliveryStatus::Delivered);

        let out2 = answer_decision(&ledger, &launcher, d2, Reply::Text("Use JSON"), 400).expect("answer 2");
        assert_eq!(out2.delivery, DeliveryStatus::Delivered);

        let sent = launcher.sent.lock().expect("lock");
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].0, "t111");
        assert!(sent[0].1.contains(&format!("Decision #{d1}")));
        assert!(sent[0].1.contains("First?"));
        assert!(sent[0].1.contains("Use SQLite"));
    }

    #[test]
    fn answer_on_gone_terminal_marks_undelivered_and_second_answer_fails() {
        let ledger = FakeLedger::open_in_memory().expect("ledger");
        let launcher = FakeLauncher { gone: true, ..FakeLauncher::default() };
        let repo = repo();
        let opts = options();

        let id = ask_decision(
            &ledger,
            &AskRequest {
                repo: &repo,
                issue: &IssueId::GitHub(9),
                terminal: Some("t999"),
                question: "Port?",
                why: "The schema blocks the next step.",
                options: &opts,
                recommendation: "Use SQLite",
                context: "Context",
                files: &[],
                links: &DecisionLinks::default(),
                now_epoch_secs: 1_700_000_000,
            },
        )
        .expect("ask");

        let outcome =
            answer_decision(&ledger, &launcher, id, Reply::Text("Use SQLite"), 1_700_000_120).expect("answer");
        assert_eq!(outcome.delivery, DeliveryStatus::Undelivered);
        assert!(outcome.delivery_note.is_some());

        let second = answer_decision(&ledger, &launcher, id, Reply::Text("Use JSON"), 1_700_000_200);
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

    fn ask(ledger: &FakeLedger, question: &str, why: &str, files: &[RequestedFile], now: u64) -> Result<u64> {
        let opts = if files.is_empty() { options() } else { Vec::new() };
        ask_decision(
            ledger,
            &AskRequest {
                repo: &repo(),
                issue: &IssueId::GitHub(12),
                terminal: Some("t111"),
                question,
                why,
                options: &opts,
                recommendation: if files.is_empty() { "Use SQLite" } else { "" },
                context: "",
                files,
                links: &DecisionLinks::default(),
                now_epoch_secs: now,
            },
        )
    }

    fn guardrails_file() -> Vec<RequestedFile> {
        vec![RequestedFile { path: ".agents/guardrails".to_owned(), reason: "Protect the pane mod".to_owned() }]
    }

    #[test]
    fn a_decision_without_why_is_refused_and_nothing_is_recorded() {
        let ledger = FakeLedger::open_in_memory().expect("ledger");

        let refused = ask(&ledger, "Where?", "  ", &[], 100);

        assert!(refused.expect_err("no why").to_string().contains("--why"));
        assert!(ledger.list_decisions(DecisionFilter::All).expect("list").is_empty());
    }

    #[test]
    fn an_approval_request_names_its_files_and_offers_approve_or_refuse() {
        let ledger = FakeLedger::open_in_memory().expect("ledger");

        let id = ask(&ledger, "", "", &guardrails_file(), 100).expect("ask");

        let record = ledger.get_decision(id).expect("get").expect("stored");
        assert_eq!(record.question, "Approve changes to 1 file?");
        assert_eq!(record.options, ["Approve", "Refuse"]);
        assert_eq!(record.files, guardrails_file());
    }

    #[test]
    fn approving_with_a_note_sends_the_verdict_and_note_to_the_asking_terminal() {
        let ledger = FakeLedger::open_in_memory().expect("ledger");
        let launcher = FakeLauncher::default();
        let id = ask(&ledger, "", "", &guardrails_file(), 100).expect("ask");

        answer_decision(&ledger, &launcher, id, Reply::Verdict { approve: true, note: "only the pickup table" }, 200)
            .expect("answer");

        let answer = ledger.get_decision(id).expect("get").and_then(|d| d.answer).expect("answered");
        assert_eq!(answer.text, "Approved. only the pickup table");
        let sent = launcher.sent.lock().expect("lock");
        assert_eq!(sent[0].0, "t111");
        assert!(sent[0].1.contains("Approved. only the pickup table"), "{}", sent[0].1);
    }

    #[test]
    fn an_approval_takes_a_verdict_and_a_decision_takes_text() {
        let ledger = FakeLedger::open_in_memory().expect("ledger");
        let launcher = FakeLauncher::default();
        let approval = ask(&ledger, "", "", &guardrails_file(), 100).expect("approval");
        let decision = ask(&ledger, "Where?", "The schema blocks the next step.", &[], 100).expect("decision");

        let text_on_approval = answer_decision(&ledger, &launcher, approval, Reply::Text("sure"), 200);
        let verdict_on_decision =
            answer_decision(&ledger, &launcher, decision, Reply::Verdict { approve: false, note: "" }, 200);

        assert!(text_on_approval.expect_err("text").to_string().contains("approval"));
        assert!(verdict_on_decision.expect_err("verdict").to_string().contains("answer it with text"));
        assert!(ledger.list_decisions(DecisionFilter::All).expect("list").iter().all(|d| d.answer.is_none()));
    }

    fn answered(id: u64, question: &str, asked: u64, answer: &str, answered_at: u64) -> DecisionRecord {
        DecisionRecord {
            id,
            repo: repo(),
            issue: IssueId::GitHub(12),
            terminal: "t111".to_owned(),
            question: question.to_owned(),
            why: String::new(),
            options: options(),
            recommendation: String::new(),
            context: String::new(),
            files: Vec::new(),
            links: DecisionLinks::default(),
            asked_at_epoch_secs: asked,
            answer: Some(DecisionAnswer {
                text: answer.to_owned(),
                answered_at_epoch_secs: answered_at,
                delivery: DeliveryStatus::Delivered,
            }),
        }
    }

    fn pending(id: u64, question: &str, asked: u64) -> DecisionRecord {
        DecisionRecord { answer: None, ..answered(id, question, asked, "", 0) }
    }

    #[test]
    fn decisions_since_a_watch_are_those_asked_or_answered_after_it() {
        let decisions = vec![
            answered(1, "Old and settled?", 10, "Yes", 20),
            answered(2, "Old, answered late?", 10, "No", 150),
            pending(3, "New?", 120),
            pending(4, "Old and waiting?", 50),
        ];

        let since = decisions_since(decisions, 100);

        assert_eq!(since.iter().map(|d| d.id).collect::<Vec<_>>(), [2, 3]);
    }

    #[test]
    fn a_channel_reply_to_an_approval_opening_with_a_verdict_is_that_verdict() {
        let mut approval = pending(5, "Approve changes to 1 file?", 10);
        approval.files = vec![RequestedFile { path: ".agents/guardrails".to_owned(), reason: "Guard mods".to_owned() }];
        let question = pending(6, "Which port?", 20);

        assert_eq!(
            channel_reply(&approval, "Approve. only the pickup table"),
            Reply::Verdict { approve: true, note: "only the pickup table" }
        );
        assert_eq!(channel_reply(&approval, "refused"), Reply::Verdict { approve: false, note: "" });
        assert_eq!(channel_reply(&approval, "maybe later"), Reply::Text("maybe later"));
        assert_eq!(channel_reply(&question, "approve"), Reply::Text("approve"));
    }

    #[test]
    fn history_lists_answered_decisions_newest_answer_first() {
        let decisions = vec![
            answered(1, "Which store?", 10, "SQLite", 300),
            pending(2, "Which port?", 20),
            answered(3, "One pane mod or three?", 30, "One mod", 500),
            answered(4, "Keep the badge?", 40, "Drop it", 400),
        ];

        let history = decision_history(decisions, None);

        assert_eq!(history.iter().map(|d| d.id).collect::<Vec<_>>(), [3, 4, 1]);
    }

    #[test]
    fn history_finds_a_decision_by_number_or_by_words_in_question_or_answer() {
        let decisions = || {
            vec![
                answered(1, "Which store?", 10, "SQLite in the data dir", 300),
                answered(12, "One pane mod or three?", 30, "One mod", 500),
                answered(13, "Keep the badge?", 40, "Drop it", 400),
                answered(14, "What does a missing pane return?", 50, "A 404 page", 200),
            ]
        };
        let ids = |find: &str| decision_history(decisions(), Some(find)).iter().map(|d| d.id).collect::<Vec<_>>();

        assert_eq!(ids("#12"), [12]);
        assert_eq!(ids("13"), [13]);
        assert_eq!(ids("404"), [14]);
        assert_eq!(ids("PANE three"), [12]);
        assert_eq!(ids("sqlite data"), [1]);
        assert_eq!(ids("pane sqlite"), Vec::<u64>::new());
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
            &ledger,
            Some(&launcher),
            &[&ok_notifier, &bad_notifier],
            None,
            &AskRequest {
                repo: &repo,
                issue: &IssueId::GitHub(12),
                terminal: Some("t111"),
                question: "Which store?",
                why: "The schema blocks the next step.",
                options: &opts,
                recommendation: "Use SQLite",
                context: "",
                files: &[],
                links: &DecisionLinks::default(),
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
