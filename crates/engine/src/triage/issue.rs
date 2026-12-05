//! Issue readiness triage orchestration across GitHub Issues and Linear.

use std::collections::BTreeMap;
use std::path::Path;

use egregore_domain::config::{ClassifierBackendKind, ProjectConfig};
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{
    ClassificationRequest, ClassifierBackend, ClassifierQuestion, CommentAuthorKind, IssueId, IssueTracker,
    LedgerStore, TriageVerdictRecord,
};
use egregore_domain::triage::classifiers::{load_issue_classifiers, score_issue_answers};
use egregore_domain::triage::issue_rules::check_issue;

/// Outcome of evaluating an issue against fixed readiness rules and classifiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssueTriageOutcome {
    Ready,
    NotReady(Vec<String>),
}

/// Evaluates `issue_id` against fixed rules and `.agents/classifiers/issues/*.yml`.
///
/// Updates issue readiness state via `tracker` and optionally records the verdict in `ledger`.
///
/// # Errors
///
/// Returns an error if config, classifiers, tracker queries, or classifier backends fail.
pub fn run_issue_triage(
    tracker: &dyn IssueTracker,
    classifier: Option<&dyn ClassifierBackend>,
    repo_label: &str,
    issue_id: &IssueId,
    repo_path: &Path,
    ledger: Option<&dyn LedgerStore>,
) -> Result<IssueTriageOutcome> {
    let config = ProjectConfig::load_from_repo(repo_path)?;
    let issue = tracker.get_issue(issue_id)?;

    let mut reasons = check_issue(&issue);
    let mut held_classifiers = Vec::new();

    if reasons.is_empty()
        && let Some(backend) = classifier
        && config.classifier.backend != ClassifierBackendKind::None
    {
        let classifiers = load_issue_classifiers(repo_path)?;
        let questions: BTreeMap<String, ClassifierQuestion> = classifiers
            .iter()
            .map(|(name, c)| {
                (
                    name.clone(),
                    ClassifierQuestion {
                        kind: "choice",
                        instructions: c.instructions.clone(),
                        criteria: c.criteria.clone(),
                    },
                )
            })
            .collect();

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

        let response =
            backend.evaluate(&ClassificationRequest { model: config.classifier.model.clone(), state, questions })?;
        let backend_label = match config.classifier.backend {
            ClassifierBackendKind::Jev => "Jev",
            ClassifierBackendKind::Harness => "Harness",
            ClassifierBackendKind::None => "Classifier",
        };
        let refusals =
            score_issue_answers(&classifiers, &response.answers, config.review.min_probability, backend_label);
        for refusal in &refusals {
            if let Some((name, _)) = refusal.split_once(':') {
                held_classifiers.push(name.to_owned());
            }
        }
        reasons.extend(refusals);
    }

    let target_number = issue_id.telemetry_number();
    if reasons.is_empty() {
        tracker.mark_ready(issue_id)?;
        record_verdict(ledger, "issue", repo_label, target_number, None, "ready", &[], &[])?;
        Ok(IssueTriageOutcome::Ready)
    } else {
        tracker.mark_not_ready(issue_id, &reasons)?;
        record_verdict(ledger, "issue", repo_label, target_number, None, "not_ready", &reasons, &held_classifiers)?;
        Ok(IssueTriageOutcome::NotReady(reasons))
    }
}

#[expect(clippy::too_many_arguments, reason = "maps directly onto the triage_verdicts schema columns")]
fn record_verdict(
    ledger: Option<&dyn LedgerStore>,
    kind: &str,
    repo: &str,
    target_number: u64,
    head_sha: Option<&str>,
    verdict: &str,
    reasons: &[String],
    classifiers: &[String],
) -> Result<()> {
    let Some(ledger) = ledger else {
        return Ok(());
    };
    let reasons_json = serde_json::to_string(reasons).map_err(|err| Error::Database(format!("JSON error: {err}")))?;
    let classifiers_json =
        serde_json::to_string(classifiers).map_err(|err| Error::Database(format!("JSON error: {err}")))?;

    ledger.record_triage_verdict(&TriageVerdictRecord {
        kind: kind.to_owned(),
        repo: repo.to_owned(),
        target_number,
        head_sha: head_sha.map(str::to_owned),
        verdict: verdict.to_owned(),
        reasons_json,
        classifiers_json,
    })
}
