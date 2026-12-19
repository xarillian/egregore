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
    issue_choice_questions, load_issue_classifiers, score_issue_answers,
};
use egregore_factory_rules::triage::issue_rules::check_issue;

use super::{VerdictRecord, record_verdict};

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
    let outcome = run_issue_triage(tracker, classifier, &repo.to_string(), issue_id, repo_path, ledger)?;
    let on_fail = ProjectConfig::load_from_repo(repo_path)?.triage.on_fail;
    log.record(&DaemonEvent::IssueTriaged { repo, issue_id, outcome: &outcome, on_fail })?;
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
pub struct Judgement {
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
pub fn judge_issue(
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

        let state = serde_json::json!({
            "issue": {
                "identifier": issue.id.to_string(),
                "title": issue.title,
                "description": issue.body.as_deref().unwrap_or(""),
                "comments": comments,
            }
        });

        let response = backend.evaluate(&ClassificationRequest { state, questions })?;
        let refusals =
            score_issue_answers(&classifiers, &response.answers, config.review.min_probability, backend.label());
        for refusal in &refusals {
            if let Some((name, _)) = refusal.split_once(':') {
                held_classifiers.push(name.to_owned());
            }
        }
        reasons.extend(refusals);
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
pub fn publish_judgement(
    tracker: &dyn IssueTracker,
    judgement: &Judgement,
    repo_label: &str,
    ledger: Option<&dyn LedgerStore>,
) -> Result<IssueTriageOutcome> {
    let Judgement { issue_id, reasons, held_classifiers, blocker_note, on_fail } = judgement;
    let target_number = issue_id.telemetry_number();
    if reasons.is_empty() {
        tracker.mark_ready(issue_id, blocker_note.as_deref())?;
        record_verdict(
            ledger,
            &VerdictRecord {
                kind: "issue",
                repo: repo_label,
                target_number,
                head_sha: None,
                verdict: "ready",
                reasons: &[],
                classifiers: &[],
            },
        )?;
        Ok(IssueTriageOutcome::Ready)
    } else {
        tracker.mark_not_ready(issue_id, SentBackBy::IssueTriage, reasons, *on_fail)?;
        record_verdict(
            ledger,
            &VerdictRecord {
                kind: "issue",
                repo: repo_label,
                target_number,
                head_sha: None,
                verdict: "not_ready",
                reasons,
                classifiers: held_classifiers,
            },
        )?;
        Ok(IssueTriageOutcome::NotReady(reasons.clone()))
    }
}
