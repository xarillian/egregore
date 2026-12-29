//! Pull-request preflight hook orchestration.

use std::path::Path;

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::hooks::{HookVerdict, validate_pr_body};
use egregore_factory_rules::model_attribution::ModelAttribution;

use crate::lint::{LintDeps, advise_on_lints};

/// Validates a pull request body against `pr-authoring` and mechanical `humanize` rules, then runs the lints against
/// `origin/<base_branch>` (the manifest's `default_branch` when `None`), the base a pull request's review triage diffs
/// from. Only the body can refuse, and the lints come back as an advisory notice. `attribution` says whether the body
/// may carry model attribution.
///
/// `config` is the config in force for the checkout at `repo_path`.
#[must_use]
pub fn run_preflight(
    repo_path: &Path,
    config: &ProjectConfig,
    body: &str,
    head_ref: &str,
    base_branch: Option<&str>,
    attribution: ModelAttribution,
    lints: &LintDeps<'_>,
) -> HookVerdict {
    let body_verdict = validate_pr_body(body, head_ref, &config.tracker, attribution);
    if body_verdict != HookVerdict::Allow {
        return body_verdict;
    }
    let base = format!("origin/{}", base_branch.unwrap_or(&config.default_branch));
    advise_on_lints(lints, config, repo_path, &base)
}
