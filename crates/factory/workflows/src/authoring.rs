//! Issue and pull request authoring workflows enforcing Egregore templates and quality gates.

use std::path::Path;

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::fingerprint::{Fingerprint, with_marker};
use egregore_factory_rules::hooks::HookVerdict;
use egregore_factory_rules::model_attribution::ModelAttribution;
use egregore_factory_rules::ports::{
    CodeForge, CreatedPullRequest, IssueDraft, IssueId, IssueTracker, PullRequestDraft,
};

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

/// Pull request [`create_pr`] opened, with the advisory notice `preflight` raised on the way, such as the lint results.
#[derive(Debug)]
pub struct OpenedPullRequest {
    pub pull_request: CreatedPullRequest,
    pub notice: Option<String>,
}

/// Opens the pull request via `forge` once the `preflight` checks on the checkout at `repo_path` pass. The body
/// carries the model attribution marker only when `attribution` allows attribution. When the checkout carries a
/// `fingerprint`, the body ends with its marker. Both markers are added after preflight, so no body check reads them.
///
/// # Errors
///
/// Returns [`Error::Validation`] if `pr-authoring` or `humanize` checks fail, or a forge error. Lints never refuse.
pub fn create_pr(
    forge: &dyn CodeForge,
    repo_path: &Path,
    config: &ProjectConfig,
    draft: &PullRequestDraft,
    lints: &LintDeps<'_>,
    fingerprint: Option<&Fingerprint>,
    attribution: ModelAttribution,
) -> Result<OpenedPullRequest> {
    if draft.title.trim().is_empty() {
        return Err(Error::Validation("pull request title must not be empty".to_owned()));
    }
    let preflight =
        run_preflight(repo_path, config, &draft.body, &draft.head_branch, Some(&draft.base_branch), attribution, lints);
    let notice = match preflight {
        HookVerdict::Refuse(reason) => return Err(Error::Validation(reason)),
        HookVerdict::AllowWithNotice(notice) => Some(notice),
        HookVerdict::Allow => None,
    };
    let marked = attribution.mark_body(&draft.body);
    let body = match fingerprint {
        Some(fingerprint) => with_marker(&marked, fingerprint),
        None => marked,
    };
    let pull_request = forge.create_pull_request(&PullRequestDraft { body, ..draft.clone() })?;
    Ok(OpenedPullRequest { pull_request, notice })
}
