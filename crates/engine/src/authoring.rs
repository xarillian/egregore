//! Issue and pull request authoring workflows enforcing Egregore templates and quality gates.

use egregore_domain::config::TrackerConfig;
use egregore_domain::error::{Error, Result};
use egregore_domain::hooks::{HookVerdict, validate_pr_body};
use egregore_domain::ports::{CodeForge, CreatedPullRequest, IssueDraft, IssueId, IssueTracker, PullRequestDraft};

/// Creates a new issue in `tracker`.
///
/// # Errors
///
/// Returns [`Error::Validation`] if title is empty or tracker creation fails.
pub fn create_issue(tracker: &dyn IssueTracker, draft: &IssueDraft) -> Result<IssueId> {
    if draft.title.trim().is_empty() {
        return Err(Error::Validation("issue title must not be empty".to_owned()));
    }
    tracker.create_issue(draft)
}

/// Validates a pull request body with `pre-pr` rules and opens the pull request via `forge`.
///
/// # Errors
///
/// Returns [`Error::Validation`] if `pr-authoring` or `humanize` checks fail, or forge errors.
pub fn create_pr(
    forge: &dyn CodeForge,
    tracker_config: &TrackerConfig,
    draft: &PullRequestDraft,
) -> Result<CreatedPullRequest> {
    if draft.title.trim().is_empty() {
        return Err(Error::Validation("pull request title must not be empty".to_owned()));
    }
    if let HookVerdict::Refuse(reason) = validate_pr_body(&draft.body, &draft.head_branch, tracker_config) {
        return Err(Error::Validation(reason));
    }
    forge.create_pull_request(draft)
}
