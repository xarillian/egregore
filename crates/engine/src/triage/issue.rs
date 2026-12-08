//! Issue readiness triage orchestration across GitHub Issues and Linear.

use std::path::Path;

use egregore_domain::config::ProjectConfig;
use egregore_domain::error::Result;
use egregore_domain::ports::{
    ClassificationRequest, ClassifierBackend, CommentAuthorKind, IssueId, IssueTracker, LedgerStore, SentBackBy,
};
use egregore_domain::triage::blocker_note::blocker_note;
use egregore_domain::triage::classifiers::{issue_choice_questions, load_issue_classifiers, score_issue_answers};
use egregore_domain::triage::issue_rules::check_issue;

use super::{VerdictRecord, record_verdict};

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

    let target_number = issue_id.telemetry_number();
    if reasons.is_empty() {
        tracker.mark_ready(issue_id, blocker_note(&issue.open_blockers).as_deref())?;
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
        tracker.mark_not_ready(issue_id, SentBackBy::IssueTriage, &reasons)?;
        record_verdict(
            ledger,
            &VerdictRecord {
                kind: "issue",
                repo: repo_label,
                target_number,
                head_sha: None,
                verdict: "not_ready",
                reasons: &reasons,
                classifiers: &held_classifiers,
            },
        )?;
        Ok(IssueTriageOutcome::NotReady(reasons))
    }
}
