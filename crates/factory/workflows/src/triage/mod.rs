//! Issue and pull request triage workflows.

use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::labels::EgregoreLabel;
use egregore_factory_rules::ports::{
    CiRun, CodeForge, IssueEvent, LedgerStore, PullRequest, PullRequestOrigin, TrackerIssue, TriageVerdictRecord,
};
use egregore_factory_rules::triage::review_rules::labelled_after_push;

pub mod issue;
pub mod lints;
pub mod review;

/// What the triggering event points at.
pub(super) enum Triggering<'a> {
    PullRequest(u64),
    /// A `workflow_run` commit that is no longer the head of an open pull request.
    Stale {
        head_sha: &'a str,
    },
}

/// Returns the pull request the triggering event names.
///
/// # Errors
///
/// Returns an error when the event lacks the commit or number it needs, or the forge cannot look the commit up.
pub(super) fn triggering_pull_request<'a>(
    forge: &dyn CodeForge,
    event_name: &str,
    head_sha: Option<&'a str>,
    pr_number: Option<u64>,
) -> Result<Triggering<'a>> {
    if event_name == "workflow_run" {
        let head_sha =
            head_sha.ok_or_else(|| Error::Validation("head_sha is required when event is workflow_run".to_owned()))?;
        let number = forge.find_open_pr_for_commit(head_sha)?;
        return Ok(number.map_or(Triggering::Stale { head_sha }, Triggering::PullRequest));
    }
    pr_number
        .map(Triggering::PullRequest)
        .ok_or_else(|| Error::Validation("pr_number is required for non-workflow_run events".to_owned()))
}

/// Returns whether a fork pull request still waits for the maintainer to add the `egregore:review` label after its
/// latest push.
pub(super) fn awaits_fork_label(
    maintainer: &str,
    pr: &PullRequest,
    ci_run: Option<&CiRun>,
    events: &[IssueEvent],
) -> bool {
    let ci_created_at = ci_run.map(|run| run.created_at.as_str());
    pr.origin == PullRequestOrigin::Fork
        && !labelled_after_push(EgregoreLabel::Review.name(), maintainer, &pr.labels, events, ci_created_at)
}

/// Returns the `issue` object both triages hand the classifiers, the fields their questions may name.
pub(super) fn classified_issue(issue: &TrackerIssue) -> serde_json::Value {
    serde_json::json!({
        "identifier": issue.id.to_string(),
        "title": issue.title,
        "description": issue.body.as_deref().unwrap_or(""),
    })
}

/// Records `record` in `ledger`, when there is one.
pub(super) fn record_verdict(ledger: Option<&dyn LedgerStore>, record: &TriageVerdictRecord) -> Result<()> {
    ledger.map_or(Ok(()), |ledger| ledger.record_triage_verdict(record))
}
