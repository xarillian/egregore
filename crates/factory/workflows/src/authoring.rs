//! Issue and pull request authoring workflows enforcing Egregore templates and quality gates.

use std::path::Path;

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::fingerprint::{Fingerprint, with_marker};
use egregore_factory_rules::hooks::{BodyRules, HookVerdict};
use egregore_factory_rules::ports::{
    CodeForge, CreatedPullRequest, IssueDraft, IssueId, IssueTracker, PullRequestDraft,
};

use crate::hooks::run_preflight;
use crate::lint::LintDeps;

/// Creates a new issue in `tracker`.
///
/// # Errors
///
/// Returns [`Error::Validation`] if the title is empty, or the tracker's error if it cannot create the issue.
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

/// What [`create_pr`] adds to a body after preflight, so that no body check reads it.
#[derive(Debug, Clone, Copy, Default)]
pub struct PullRequestMarks<'a> {
    /// The fingerprint of the checkout, whose marker ends the body.
    pub fingerprint: Option<&'a Fingerprint>,
    /// The archon that opens the pull request, which a line of the body names.
    pub archon: Option<&'a str>,
    /// The section on the reviews of the change, which follows the agent's own text.
    pub adversarial_review: Option<&'a str>,
}

/// Opens the pull request via `forge` once the `preflight` checks on the checkout at `repo_path` pass. The body
/// carries the model attribution marker only when `rules` allow attribution, and then what `marks` holds.
///
/// # Errors
///
/// Returns [`Error::Validation`] if the body breaks `rules` or a `humanize` check, or a forge error. Lints never refuse.
pub fn create_pr(
    forge: &dyn CodeForge,
    repo_path: &Path,
    config: &ProjectConfig,
    draft: &PullRequestDraft,
    lints: &LintDeps<'_>,
    marks: PullRequestMarks<'_>,
    rules: &BodyRules,
) -> Result<OpenedPullRequest> {
    if draft.title.trim().is_empty() {
        return Err(Error::Validation("pull request title must not be empty".to_owned()));
    }
    let preflight =
        run_preflight(repo_path, config, &draft.body, &draft.head_branch, Some(&draft.base_branch), rules, lints);
    let notice = match preflight {
        HookVerdict::Refuse(reason) => return Err(Error::Validation(reason)),
        HookVerdict::AllowWithNotice(notice) => Some(notice),
        HookVerdict::Allow => None,
    };
    let reviewed = match marks.adversarial_review {
        Some(section) => format!("{}\n\n{section}\n", draft.body.trim_end()),
        None => draft.body.clone(),
    };
    let named = match marks.archon {
        Some(archon) => format!("{}\n\nOpened by the archon `{archon}`.\n", reviewed.trim_end()),
        None => reviewed,
    };
    let marked = rules.attribution.mark_body(&named);
    let body = match marks.fingerprint {
        Some(fingerprint) => with_marker(&marked, fingerprint),
        None => marked,
    };
    let pull_request = forge.create_pull_request(&PullRequestDraft { body, ..draft.clone() })?;
    Ok(OpenedPullRequest { pull_request, notice })
}
