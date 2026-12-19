//! Commit-message and pull-request preflight hook orchestration.

use std::path::Path;

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::hooks::{HookVerdict, validate_commit_message, validate_pr_body};

use crate::lint::{LintDeps, advise_on_lints};

/// Validates a commit message against Conventional Commits rules.
#[must_use]
pub fn run_commit_msg(message: &str) -> HookVerdict {
    validate_commit_message(message)
}

/// Validates a pull request body against `pr-authoring` and mechanical `humanize` rules, then runs the lints against
/// `origin/<base_branch>` (the manifest's `default_branch` when `None`), the base a pull request's review triage diffs
/// from. Only the body can refuse, and the lints come back as an advisory notice.
///
/// # Errors
///
/// Returns [`egregore_factory_rules::error::Error::Config`] if `.agents/egregore.toml` exists and cannot be parsed.
pub fn run_preflight(
    repo_path: &Path,
    body: &str,
    head_ref: &str,
    base_branch: Option<&str>,
    lints: &LintDeps<'_>,
) -> Result<HookVerdict> {
    let config = ProjectConfig::load_or_default(repo_path)?;
    let body_verdict = validate_pr_body(body, head_ref, &config.tracker);
    if body_verdict != HookVerdict::Allow {
        return Ok(body_verdict);
    }
    let base = format!("origin/{}", base_branch.unwrap_or(&config.default_branch));
    Ok(advise_on_lints(lints, &config, repo_path, &base))
}
