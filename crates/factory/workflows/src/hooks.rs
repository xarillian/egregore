//! Pull-request preflight hook orchestration.

use std::path::Path;

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::hooks::{HookVerdict, validate_pr_body};
use egregore_factory_rules::model_attribution::ModelAttribution;

use crate::lint::{LintDeps, advise_on_lints};

/// Validates a pull request body against `pr-authoring` and mechanical `humanize` rules, then runs the lints against
/// `origin/<base_branch>` (the manifest's `default_branch` when `None`), the base a pull request's review triage diffs
/// from. Only the body can refuse, and the lints come back as an advisory notice. `attribution` says whether the body
/// may carry model attribution.
///
/// # Errors
///
/// Returns [`egregore_factory_rules::error::Error::Config`] if `.agents/egregore.toml` exists and cannot be parsed.
pub fn run_preflight(
    repo_path: &Path,
    body: &str,
    head_ref: &str,
    base_branch: Option<&str>,
    attribution: ModelAttribution,
    lints: &LintDeps<'_>,
) -> Result<HookVerdict> {
    let config = ProjectConfig::load_or_default(repo_path)?;
    let body_verdict = validate_pr_body(body, head_ref, &config.tracker, attribution);
    if body_verdict != HookVerdict::Allow {
        return Ok(body_verdict);
    }
    let base = format!("origin/{}", base_branch.unwrap_or(&config.default_branch));
    Ok(advise_on_lints(lints, &config, repo_path, &base))
}
