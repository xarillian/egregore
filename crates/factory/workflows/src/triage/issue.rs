//! Issue readiness triage orchestration across GitHub Issues and Linear.

use std::path::Path;

use egregore_factory_rules::config::{ProjectConfig, TriageOnFail};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    ClassificationRequest, ClassifierBackend, CommentAuthorKind, IssueId, IssueReadiness, IssueReadinessState,
    IssueTracker, LedgerStore, RepoId, SentBackBy, TriageVerdict, TriageVerdictRecord,
};
pub use egregore_factory_rules::triage::IssueTriageOutcome;
use egregore_factory_rules::triage::blocker_note::blocker_note;
use egregore_factory_rules::triage::classifiers::{
    IssueRefusal, issue_choice_questions, load_issue_classifiers, score_issue_answers,
};
use egregore_factory_rules::triage::issue_rules::check_issue;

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
    ledger: Option<&dyn LedgerStore>,
) -> Result<IssueTriageOutcome> {
    let judgement = judge_issue(tracker, classifier, issue_id, project)?;
    let outcome = publish_judgement(tracker, &judgement, repo, ledger)?;
    log.record(&DaemonEvent::IssueTriaged { repo, issue_id, outcome: &outcome, on_fail: judgement.on_fail })?;
    Ok(outcome)
}

/// Evaluates `issue_id` against fixed rules and `.agents/classifiers/issues/*.yml`.
///
/// Updates issue readiness state via `tracker` and optionally records the verdict in `ledger`.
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
    ledger: Option<&dyn LedgerStore>,
) -> Result<IssueTriageOutcome> {
    let judgement = judge_issue(tracker, classifier, issue_id, project)?;
    publish_judgement(tracker, &judgement, repo, ledger)
}

/// What issue triage found about one issue, before the tracker or the ledger hears it.
#[derive(Debug)]
pub(crate) struct Judgement {
    issue_id: IssueId,
    reasons: Vec<String>,
    held_classifiers: Vec<String>,
    blocker_note: Option<String>,
    on_fail: TriageOnFail,
}

/// Judges `issue_id` against fixed rules and `.agents/classifiers/issues/*.yml` without marking it.
///
/// # Errors
///
/// Returns what [`run_issue_triage`] returns. The tracker hears only that an issue outside the triage stage was not
/// judged.
pub(crate) fn judge_issue(
    tracker: &dyn IssueTracker,
    classifier: Option<&dyn ClassifierBackend>,
    issue_id: &IssueId,
    project: TriagedProject<'_>,
) -> Result<Judgement> {
    let TriagedProject { config, path } = project;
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

    let mut reasons = check_issue(&issue);
    let mut held_classifiers = Vec::new();

    if reasons.is_empty()
        && let Some(backend) = classifier
    {
        let classifiers = load_issue_classifiers(path)?;
        let questions = issue_choice_questions(&classifiers);

        let comments: Vec<serde_json::Value> = issue
            .comments
            .iter()
            .filter(|c| c.author_kind == CommentAuthorKind::Human)
            .map(|c| serde_json::json!({ "author": c.author, "body": c.body }))
            .collect();

        let mut issue_state = classified_issue(&issue);
        issue_state["comments"] = comments.into();
        let state = serde_json::json!({ "issue": issue_state });

        let response = backend.evaluate(&ClassificationRequest { state, questions })?;
        let refusals =
            score_issue_answers(&classifiers, &response.answers, config.review.min_probability, backend.label());
        for IssueRefusal { classifier, reason } in refusals {
            held_classifiers.push(classifier);
            reasons.push(reason);
        }
    }

    Ok(Judgement {
        issue_id: issue_id.clone(),
        reasons,
        held_classifiers,
        blocker_note: blocker_note(&issue.open_blockers),
        on_fail: config.triage.on_fail,
    })
}

/// Marks the judged issue ready or sends it back on `tracker`, and records the verdict in `ledger`.
///
/// # Errors
///
/// Returns tracker or ledger errors.
pub(crate) fn publish_judgement(
    tracker: &dyn IssueTracker,
    judgement: &Judgement,
    repo: &RepoId,
    ledger: Option<&dyn LedgerStore>,
) -> Result<IssueTriageOutcome> {
    let Judgement { issue_id, reasons, held_classifiers, blocker_note, on_fail } = judgement;
    // A classifier holds an issue only through a reason, so a ready issue records no reasons and no classifiers.
    let (readiness, outcome) = if reasons.is_empty() {
        tracker.mark_ready(issue_id, blocker_note.as_deref())?;
        (IssueReadiness::Ready, IssueTriageOutcome::Ready)
    } else {
        tracker.mark_not_ready(issue_id, SentBackBy::IssueTriage, reasons, *on_fail)?;
        (IssueReadiness::NotReady, IssueTriageOutcome::NotReady(reasons.clone()))
    };
    record_verdict(
        ledger,
        &TriageVerdictRecord {
            repo: repo.clone(),
            verdict: TriageVerdict::Issue { number: issue_id.telemetry_number(), readiness },
            reasons: reasons.clone(),
            classifiers: held_classifiers.clone(),
        },
    )?;
    Ok(outcome)
}
