//! Issue readiness triage orchestration across GitHub Issues and Linear.

use std::path::Path;

use egregore_factory_rules::config::{IssueResult, ProjectConfig};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    ClassificationRequest, ClassifierBackend, CommentAuthorKind, IssueAnswer, IssueId, IssueReadiness,
    IssueReadinessState, IssueTracker, RepoId, SentBackBy, TrackerIssue, TriageVerdict, TriageVerdictRecord,
};
pub use egregore_factory_rules::triage::IssueTriageOutcome;
use egregore_factory_rules::triage::blocker_note::blocker_note;
use egregore_factory_rules::triage::classifiers::{
    IssueRefusal, issue_choice_questions, load_issue_classifiers, score_issue_answers, strictest_issue_result,
};
use egregore_factory_rules::triage::issue_rules::check_issue;

use super::operator_questions::TriageStores;
use super::{classified_issue, record_verdict};

/// The project an issue is triaged in: the config in force for it, and the checkout that holds its
/// `.agents/classifiers/issues/`.
#[derive(Debug, Clone, Copy)]
pub struct TriagedProject<'a> {
    pub config: &'a ProjectConfig,
    pub path: &'a Path,
}

/// Runs [`run_issue_triage`] and writes the verdict to the daemon log, the line the daemon writes for the same verdict.
///
/// # Errors
///
/// Returns what [`run_issue_triage`] returns, or [`Error::Io`] if the log line cannot be written.
pub fn run_logged_issue_triage(
    log: &dyn DaemonLog,
    tracker: &dyn IssueTracker,
    classifier: Option<&dyn ClassifierBackend>,
    repo: &RepoId,
    issue_id: &IssueId,
    project: TriagedProject<'_>,
    stores: Option<TriageStores<'_>>,
) -> Result<IssueTriageOutcome> {
    let judgement = judge_issue(tracker, classifier, repo, issue_id, project, stores)?;
    let outcome = publish_judgement(tracker, &judgement, repo, project.config, stores)?;
    log.record(&DaemonEvent::IssueTriaged {
        repo,
        issue_id,
        outcome: &outcome,
        on_fail: project.config.triage.on_fail,
    })?;
    Ok(outcome)
}

/// Evaluates `issue_id` against fixed rules and `.agents/classifiers/issues/*.yml`.
///
/// Updates issue readiness state via `tracker`. With `stores`, records the verdict, and asks the operator on the board
/// where a rule's thresholds say so.
///
/// # Errors
///
/// Returns an error if classifiers, tracker queries, or classifier backends fail, or
/// [`Error::Validation`] when the tracker reports the issue outside the triage stage. Nothing is written then.
pub fn run_issue_triage(
    tracker: &dyn IssueTracker,
    classifier: Option<&dyn ClassifierBackend>,
    repo: &RepoId,
    issue_id: &IssueId,
    project: TriagedProject<'_>,
    stores: Option<TriageStores<'_>>,
) -> Result<IssueTriageOutcome> {
    let judgement = judge_issue(tracker, classifier, repo, issue_id, project, stores)?;
    publish_judgement(tracker, &judgement, repo, project.config, stores)
}

/// What issue triage found about one issue, before the tracker or the ledger hears it.
#[derive(Debug)]
pub(crate) struct Judgement {
    issue: TrackerIssue,
    ruling: Ruling,
    reasons: Vec<String>,
    held_classifiers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Ruling {
    Judged(IssueResult),
    /// An earlier triage asked the operator about the same text, on this board thread, and has no answer.
    AlreadyAsked(String),
}

/// Judges `issue_id` against fixed rules and `.agents/classifiers/issues/*.yml` without marking it. The operator's answer
/// about the same text replaces the classifiers.
///
/// # Errors
///
/// Returns what [`run_issue_triage`] returns. The tracker hears only that an issue outside the triage stage was not
/// judged.
pub(crate) fn judge_issue(
    tracker: &dyn IssueTracker,
    classifier: Option<&dyn ClassifierBackend>,
    repo: &RepoId,
    issue_id: &IssueId,
    project: TriagedProject<'_>,
    stores: Option<TriageStores<'_>>,
) -> Result<Judgement> {
    let issue = tracker.get_issue(issue_id)?;
    if let IssueReadinessState::OutsideTriageStage(description) = &issue.readiness_state {
        tracker.comment_on_issue(
            issue_id,
            &format!("Issue triage did not judge this issue because it {description}. Its status was left as it is."),
        )?;
        return Err(Error::Validation(format!(
            "{issue_id} {description}; triage only judges an issue in the triage stage, so it was not judged and its status was left as it is"
        )));
    }

    let reasons = check_issue(&issue);
    if !reasons.is_empty() {
        let ruling = Ruling::Judged(IssueResult::Fail);
        return Ok(Judgement { issue, ruling, reasons, held_classifiers: Vec::new() });
    }
    let asked = stores.map(|stores| stores.answer_about(repo, &issue)).transpose()?.flatten();
    if let Some((ruling, reasons)) = asked.and_then(|(thread, answer)| ruling_from(thread, answer)) {
        return Ok(Judgement { issue, ruling, reasons, held_classifiers: Vec::new() });
    }
    let refusals = classifier.map(|backend| ask_classifiers(backend, &issue, project)).transpose()?.unwrap_or_default();
    let ruling = Ruling::Judged(strictest_issue_result(&refusals));
    let (held_classifiers, reasons) =
        refusals.into_iter().map(|IssueRefusal { classifier, reason, .. }| (classifier, reason)).unzip();
    Ok(Judgement { issue, ruling, reasons, held_classifiers })
}

/// Returns the ruling that the operator's `answer` on `thread` gives with its reasons, or `None` when the question was
/// withdrawn.
fn ruling_from(thread: String, answer: IssueAnswer) -> Option<(Ruling, Vec<String>)> {
    match answer {
        IssueAnswer::Unanswered => Some((Ruling::AlreadyAsked(thread), Vec::new())),
        IssueAnswer::Start => Some((Ruling::Judged(IssueResult::Pass), Vec::new())),
        IssueAnswer::SendBack { note } => {
            let said = if note.trim().is_empty() { ".".to_owned() } else { format!(": {}", note.trim()) };
            Some((Ruling::Judged(IssueResult::Fail), vec![format!("The operator sent it back{said}")]))
        }
        IssueAnswer::Withdrawn => None,
    }
}

/// Asks `backend` about `issue` and returns one refusal for each classifier that does not pass it.
fn ask_classifiers(
    backend: &dyn ClassifierBackend,
    issue: &TrackerIssue,
    project: TriagedProject<'_>,
) -> Result<Vec<IssueRefusal>> {
    let classifiers = load_issue_classifiers(project.path)?;
    let questions = issue_choice_questions(&classifiers);
    let comments: Vec<serde_json::Value> = issue
        .comments
        .iter()
        .filter(|c| c.author_kind == CommentAuthorKind::Human)
        .map(|c| serde_json::json!({ "author": c.author, "body": c.body }))
        .collect();
    let mut issue_state = classified_issue(issue);
    issue_state["comments"] = comments.into();
    let state = serde_json::json!({ "issue": issue_state });
    let response = backend.evaluate(&ClassificationRequest { state, questions })?;
    let defaults = &project.config.triage.thresholds;
    Ok(score_issue_answers(&classifiers, &response.answers, defaults, backend.label()))
}

/// Marks the judged issue ready, sends it back on `tracker`, or asks the operator about it, and records a final verdict.
///
/// An issue is sent back instead of asked about where nothing would act on an answer: without `stores`, as in CI, and
/// on a tracker whose issues the daemon does not triage at pickup.
///
/// # Errors
///
/// Returns tracker, ledger, or board errors.
pub(crate) fn publish_judgement(
    tracker: &dyn IssueTracker,
    judgement: &Judgement,
    repo: &RepoId,
    config: &ProjectConfig,
    stores: Option<TriageStores<'_>>,
) -> Result<IssueTriageOutcome> {
    let Judgement { issue, ruling, reasons, held_classifiers } = judgement;
    let mut reasons = reasons.clone();
    let result = match ruling {
        Ruling::AlreadyAsked(thread) => return Ok(IssueTriageOutcome::Asked { thread: thread.clone(), reasons }),
        Ruling::Judged(result) => *result,
    };
    if result == IssueResult::Ask {
        if let Some(stores) = stores.filter(|_| config.tracker.kind.triages_at_pickup()) {
            let thread = stores.ask_about(repo, issue, &reasons)?;
            return Ok(IssueTriageOutcome::Asked { thread, reasons });
        }
        reasons.push("The operator has to decide whether to start it, and this triage cannot ask them.".to_owned());
    }
    if let Some(stores) = stores {
        stores.withdraw_questions_about(repo, &issue.id)?;
    }

    let on_fail = config.triage.on_fail;
    let (readiness, outcome) = if result == IssueResult::Pass {
        tracker.mark_ready(&issue.id, blocker_note(&issue.open_blockers).as_deref())?;
        (IssueReadiness::Ready, IssueTriageOutcome::Ready)
    } else {
        tracker.mark_not_ready(&issue.id, SentBackBy::IssueTriage, &reasons, on_fail)?;
        // An issue left untouched is triaged on every pass, so its answer has to stand.
        if let Some(stores) = stores.filter(|_| !on_fail.is_silent()) {
            stores.forget_answer_about(repo, issue)?;
        }
        (IssueReadiness::NotReady, IssueTriageOutcome::NotReady(reasons.clone()))
    };
    record_verdict(
        stores.map(|stores| stores.ledger),
        &TriageVerdictRecord {
            repo: repo.clone(),
            verdict: TriageVerdict::Issue { number: issue.id.telemetry_number(), readiness },
            reasons,
            classifiers: held_classifiers.clone(),
        },
    )?;
    Ok(outcome)
}
