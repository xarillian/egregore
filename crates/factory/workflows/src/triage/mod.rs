//! Issue and pull request triage workflows.

use egregore_factory_rules::diff::ChangeDiff;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::labels::EgregoreLabel;
use egregore_factory_rules::ports::{
    CiRun, CodeForge, CommentAuthorKind, GitInspector, IssueEvent, LedgerStore, PullRequest, PullRequestOrigin,
    TrackerIssue, TriageVerdictRecord,
};
use egregore_factory_rules::triage::review_rules::labelled_after_push;

pub mod issue;
pub mod lints;
pub mod operator_questions;
pub mod review;

use review::{CommitSource, ReviewGrounds};

/// Returns `pr`'s merge base and its diff from there to its head, fetching the pull request's refs first when the
/// checkout may lack them.
///
/// # Errors
///
/// Returns an error when git cannot fetch or compare the commits.
pub(super) fn pull_request_change(
    git: &dyn GitInspector,
    grounds: ReviewGrounds<'_>,
    pr: &PullRequest,
) -> Result<(String, ChangeDiff)> {
    if grounds.commit_source == CommitSource::FetchOrigin {
        git.fetch_pr_refs(grounds.repo_path, &pr.base_ref, pr.number)?;
    }
    let merge_base = git.merge_base(grounds.repo_path, &pr.base_sha, &pr.head_sha)?;
    let diff = git.diff(grounds.repo_path, &merge_base, &pr.head_sha)?;
    Ok((merge_base, diff))
}

/// Returns whether the head's latest CI run concluded with success.
pub(super) fn ci_passed(ci_run: Option<&CiRun>) -> bool {
    ci_run.and_then(|run| run.conclusion.as_deref()) == Some("success")
}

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
/// latest push, which was made by `pushed_by`.
pub(super) fn awaits_fork_label(
    maintainer: &str,
    pr: &PullRequest,
    pushed_by: Option<&str>,
    events: &[IssueEvent],
) -> bool {
    pr.origin == PullRequestOrigin::Fork
        && !labelled_after_push(EgregoreLabel::Review.name(), maintainer, &pr.labels, events, pushed_by)
}

/// Returns the `issue` object both triages hand the classifiers, the fields their questions may name.
pub(super) fn classified_issue(issue: &TrackerIssue) -> serde_json::Value {
    serde_json::json!({
        "identifier": issue.id.to_string(),
        "title": issue.title,
        "description": issue.body.as_deref().unwrap_or(""),
    })
}

/// Returns the `issue` object that issue triage judges: the classified fields and the comments people wrote.
fn judged_issue(issue: &TrackerIssue) -> serde_json::Value {
    let written = issue.comments.iter().filter(|comment| comment.author_kind == CommentAuthorKind::Human);
    let comments: Vec<serde_json::Value> =
        written.map(|comment| serde_json::json!({ "author": comment.author, "body": comment.body })).collect();
    let mut judged = classified_issue(issue);
    judged["comments"] = comments.into();
    judged
}

/// Records `record` in `ledger`, when there is one.
pub(super) fn record_verdict(ledger: Option<&dyn LedgerStore>, record: &TriageVerdictRecord) -> Result<()> {
    ledger.map_or(Ok(()), |ledger| ledger.record_triage_verdict(record))
}
