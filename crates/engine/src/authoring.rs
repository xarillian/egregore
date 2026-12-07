//! Issue and pull request authoring workflows enforcing Egregore templates and quality gates.

use std::path::Path;

use egregore_domain::error::{Error, Result};
use egregore_domain::hooks::HookVerdict;
use egregore_domain::ports::{CodeForge, CreatedPullRequest, IssueDraft, IssueId, IssueTracker, PullRequestDraft};

use crate::hooks::run_preflight;
use crate::lint::LintDeps;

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

/// Opens the pull request via `forge` once the `preflight` checks on the checkout at `repo_path` pass.
///
/// # Errors
///
/// Returns [`Error::Validation`] if `pr-authoring` or `humanize` checks fail or a lint fails or cannot run, or a forge
/// error.
pub fn create_pr(
    forge: &dyn CodeForge,
    repo_path: &Path,
    draft: &PullRequestDraft,
    lints: &LintDeps<'_>,
) -> Result<CreatedPullRequest> {
    if draft.title.trim().is_empty() {
        return Err(Error::Validation("pull request title must not be empty".to_owned()));
    }
    let verdict = run_preflight(repo_path, &draft.body, &draft.head_branch, Some(&draft.base_branch), lints)?;
    if let HookVerdict::Refuse(reason) = verdict {
        return Err(Error::Validation(reason));
    }
    forge.create_pull_request(draft)
}
