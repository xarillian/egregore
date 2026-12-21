//! Issue readiness triage orchestration across GitHub Issues and Linear.

use std::path::Path;

use egregore_factory_rules::config::{ProjectConfig, TriageOnFail};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    ClassificationRequest, ClassifierBackend, CommentAuthorKind, IssueId, IssueReadinessState, IssueTracker,
    LedgerStore, RepoId, SentBackBy,
};
pub use egregore_factory_rules::triage::IssueTriageOutcome;
use egregore_factory_rules::triage::blocker_note::blocker_note;
use egregore_factory_rules::triage::classifiers::{
    IssueRefusal, issue_choice_questions, load_issue_classifiers, score_issue_answers,
};
use egregore_factory_rules::triage::issue_rules::check_issue;

use super::{VerdictRecord, classified_issue, record_verdict};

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
    repo_path: &Path,
    ledger: Option<&dyn LedgerStore>,
) -> Result<IssueTriageOutcome> {
    let judgement = judge_issue(tracker, classifier, issue_id, repo_path)?;
    let outcome = publish_judgement(tracker, &judgement, &repo.to_string(), ledger)?;
    log.record(&DaemonEvent::IssueTriaged { repo, issue_id, outcome: &outcome, on_fail: judgement.on_fail })?;
    Ok(outcome)
}

/// Evaluates `issue_id` against fixed rules and `.agents/classifiers/issues/*.yml`.
///
/// Updates issue readiness state via `tracker` and optionally records the verdict in `ledger`.
///
/// # Errors
///
/// Returns an error if config, classifiers, tracker queries, or classifier backends fail, or
/// [`Error::Validation`] when the tracker reports the issue outside the triage stage. Nothing is written then.
pub fn run_issue_triage(
    tracker: &dyn IssueTracker,
    classifier: Option<&dyn ClassifierBackend>,
    repo_label: &str,
    issue_id: &IssueId,
    repo_path: &Path,
    ledger: Option<&dyn LedgerStore>,
) -> Result<IssueTriageOutcome> {
    let judgement = judge_issue(tracker, classifier, issue_id, repo_path)?;
    publish_judgement(tracker, &judgement, repo_label, ledger)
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
    repo_path: &Path,
) -> Result<Judgement> {
    let config = ProjectConfig::load_from_repo(repo_path)?;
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
        let classifiers = load_issue_classifiers(repo_path)?;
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
    repo_label: &str,
    ledger: Option<&dyn LedgerStore>,
) -> Result<IssueTriageOutcome> {
    let Judgement { issue_id, reasons, held_classifiers, blocker_note, on_fail } = judgement;
    // A classifier holds an issue only through a reason, so a ready issue records no reasons and no classifiers.
    let (verdict, outcome) = if reasons.is_empty() {
        tracker.mark_ready(issue_id, blocker_note.as_deref())?;
        ("ready", IssueTriageOutcome::Ready)
    } else {
        tracker.mark_not_ready(issue_id, SentBackBy::IssueTriage, reasons, *on_fail)?;
        ("not_ready", IssueTriageOutcome::NotReady(reasons.clone()))
    };
    record_verdict(
        ledger,
        &VerdictRecord {
            kind: "issue",
            repo: repo_label,
            target_number: issue_id.telemetry_number(),
            head_sha: None,
            verdict,
            reasons,
            classifiers: held_classifiers,
        },
    )?;
    Ok(outcome)
}
