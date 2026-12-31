//! Issue readiness triage orchestration across GitHub Issues and Linear.

use std::path::Path;

use egregore_factory_rules::config::{IssueResult, ProjectConfig, ThresholdResult};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{
    ClassificationRequest, ClassifierBackend, FeedbackVerdict, IssueAnswer, IssueId, IssueReadiness,
    IssueReadinessState, IssueTracker, RepoId, SentBackBy, TrackerIssue, TriageVerdict, TriageVerdictRecord,
};
pub use egregore_factory_rules::triage::IssueTriageOutcome;
use egregore_factory_rules::triage::blocker_note::{PASSED, blocker_note};
use egregore_factory_rules::triage::classifiers::{
    IssueRefusal, issue_choice_questions, load_issue_classifiers, score_issue_answers,
};
use egregore_factory_rules::triage::issue_rules::check_issue;

use super::operator_questions::TriageStores;
use super::{judged_issue, record_verdict};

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
/// Returns what [`run_issue_triage`] returns, or [`Error::Io`](egregore_factory_rules::error::Error::Io) if the log line cannot be written.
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

/// Evaluates `issue_id` against fixed rules and `.agents/classifiers/issues/*.yml`. An issue outside the triage stage is
/// not judged, and nothing is written about it.
///
/// Updates issue readiness state via `tracker`. With `stores`, records the verdict, and asks the operator on the board
/// where a rule's thresholds say so.
///
/// # Errors
///
/// Returns an error if classifiers, tracker calls, classifier backends, or `stores` fail.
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

impl Judgement {
    /// Returns a `ruling` that no classifier took part in.
    const fn without_classifiers(issue: TrackerIssue, ruling: Ruling, reasons: Vec<String>) -> Self {
        Self { issue, ruling, reasons, held_classifiers: Vec::new() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Ruling {
    Judged(IssueResult),
    SentBackByOperator,
    /// An earlier triage asked the operator about the same text, on this board thread, and has no answer.
    AlreadyAsked(String),
    /// The tracker reports the issue outside the triage stage, as this describes.
    OutsideTriageStage(String),
}

impl Ruling {
    /// Returns the ruling that keeps triage from judging `issue`, or `None` when it is in the triage stage.
    fn outside_triage_stage(issue: &TrackerIssue) -> Option<Self> {
        match &issue.readiness_state {
            IssueReadinessState::ReadyForTriage => None,
            IssueReadinessState::OutsideTriageStage(description) => Some(Self::OutsideTriageStage(description.clone())),
        }
    }
}

/// Judges `issue_id` against fixed rules and `.agents/classifiers/issues/*.yml` without marking it. The operator's answer
/// about the same text replaces the classifiers. An issue that is outside the triage stage, or that leaves it while the
/// classifiers judge it, gets no verdict.
///
/// # Errors
///
/// Returns what [`run_issue_triage`] returns.
pub(crate) fn judge_issue(
    tracker: &dyn IssueTracker,
    classifier: Option<&dyn ClassifierBackend>,
    repo: &RepoId,
    issue_id: &IssueId,
    project: TriagedProject<'_>,
    stores: Option<TriageStores<'_>>,
) -> Result<Judgement> {
    let issue = tracker.get_issue(issue_id)?;
    if let Some((ruling, reasons)) = settled_ruling(repo, &issue, stores)? {
        return Ok(Judgement::without_classifiers(issue, ruling, reasons));
    }
    let Some(backend) = classifier else {
        return Ok(Judgement::without_classifiers(issue, Ruling::Judged(IssueResult::Pass), Vec::new()));
    };
    let refusals = ask_classifiers(backend, &issue, project)?;
    // Read the stage again, since the maintainer can move the issue while the decision model answers.
    if let Some(outside) = Ruling::outside_triage_stage(&tracker.get_issue(issue_id)?) {
        return Ok(Judgement::without_classifiers(issue, outside, Vec::new()));
    }
    let ruling = Ruling::Judged(IssueResult::strictest(refusals.iter().map(|refusal| refusal.result)));
    let (held_classifiers, reasons) =
        refusals.into_iter().map(|IssueRefusal { classifier, reason, .. }| (classifier, reason)).unzip();
    Ok(Judgement { issue, ruling, reasons, held_classifiers })
}

/// Returns the ruling that the issue's stage, the fixed rules, or the operator's answer give with its reasons, or `None`
/// when the classifiers decide.
fn settled_ruling(
    repo: &RepoId,
    issue: &TrackerIssue,
    stores: Option<TriageStores<'_>>,
) -> Result<Option<(Ruling, Vec<String>)>> {
    if let Some(outside) = Ruling::outside_triage_stage(issue) {
        return Ok(Some((outside, Vec::new())));
    }
    let reasons = check_issue(issue);
    if !reasons.is_empty() {
        return Ok(Some((Ruling::Judged(IssueResult::Fail), reasons)));
    }
    let Some(stores) = stores else { return Ok(None) };
    Ok(stores.answer_about(repo, issue)?.and_then(|(thread, answer)| ruling_from(thread, answer)))
}

/// Returns the ruling that the operator's `answer` on `thread` gives with its reasons, or `None` when the question was
/// withdrawn.
fn ruling_from(thread: String, answer: IssueAnswer) -> Option<(Ruling, Vec<String>)> {
    match answer {
        IssueAnswer::Unanswered => Some((Ruling::AlreadyAsked(thread), Vec::new())),
        IssueAnswer::Start => Some((Ruling::Judged(IssueResult::Pass), Vec::new())),
        IssueAnswer::SendBack { note } => {
            let said = if note.trim().is_empty() { ".".to_owned() } else { format!(": {}", note.trim()) };
            Some((Ruling::SentBackByOperator, vec![format!("The operator sent it back{said}")]))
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
    let state = serde_json::json!({ "issue": judged_issue(issue) });
    let response = backend.evaluate(&ClassificationRequest { state, questions })?;
    let defaults = &project.config.triage.thresholds;
    Ok(score_issue_answers(&classifiers, &response.answers, defaults, backend.label()))
}

/// Marks the judged issue ready, sends it back on `tracker`, or asks the operator about it, and records a final verdict.
///
/// Writes nothing about an issue outside the triage stage.
///
/// An issue is sent back instead of asked about where nothing would act on an answer: without `stores`, as in CI, and
/// on a tracker whose issues the daemon does not triage in the queue.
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
    let (result, not_ready) = match ruling {
        Ruling::AlreadyAsked(thread) => return Ok(IssueTriageOutcome::Asked { thread: thread.clone(), reasons }),
        Ruling::OutsideTriageStage(description) => {
            return Ok(IssueTriageOutcome::OutsideTriageStage(description.clone()));
        }
        Ruling::Judged(result) => (*result, IssueReadiness::NotReady),
        Ruling::SentBackByOperator => (IssueResult::Fail, IssueReadiness::SentBackByOperator),
    };
    if let Some(stores) = stores {
        stores.withdraw_questions_about(repo, &issue.id)?;
    }
    if result == IssueResult::Ask {
        if let Some(stores) = stores.filter(|_| config.tracker.kind.triages_queued_issues()) {
            let thread = stores.ask_about(repo, issue, &reasons)?;
            return Ok(IssueTriageOutcome::Asked { thread, reasons });
        }
        reasons.push("The operator has to decide whether to start it, and this triage cannot ask them.".to_owned());
    }

    let on_fail = config.triage.on_fail;
    let (readiness, outcome) = if result == IssueResult::Pass {
        tracker.mark_ready(&issue.id, passing_note(tracker, issue)?.as_deref())?;
        (IssueReadiness::Ready, IssueTriageOutcome::Ready)
    } else {
        tracker.mark_not_ready(&issue.id, SentBackBy::IssueTriage, &reasons, on_fail)?;
        // An issue left untouched is triaged on every pass, so its answer has to stand.
        if let Some(stores) = stores.filter(|_| !on_fail.is_silent()) {
            stores.forget_answer_about(repo, issue)?;
        }
        (not_ready, IssueTriageOutcome::NotReady(reasons.clone()))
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

/// Returns the feedback for an `issue` that passed. One without open blockers gets it only after feedback that sent it
/// back, which would otherwise stay the last word on the issue.
fn passing_note(tracker: &dyn IssueTracker, issue: &TrackerIssue) -> Result<Option<String>> {
    let note = blocker_note(&issue.open_blockers);
    if note.is_some() {
        return Ok(note);
    }
    let last = tracker.triage_feedback(&issue.id)?.map(|feedback| feedback.verdict);
    Ok(matches!(last, Some(FeedbackVerdict::SentBack { .. })).then(|| PASSED.to_owned()))
}
