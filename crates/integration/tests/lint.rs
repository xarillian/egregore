//! Runs decision-model lints against real git checkouts.

mod support;

use egregore_adapters::git::LocalGit;
use egregore_domain::config::ProjectConfig;
use egregore_domain::error::Result;
use egregore_domain::ports::ClassifierBackend;
use egregore_engine::lint::{LintDeps, LintOutcome, run_lints};
use support::{FixedModel, TempRepo, linted_repo_with_change, no_fallback};

fn lint(repo: &TempRepo, model: &FixedModel, base: Option<&str>) -> Result<LintOutcome> {
    let connect =
        |_: &ProjectConfig| -> Result<Option<Box<dyn ClassifierBackend>>> { Ok(Some(Box::new(model.clone()))) };
    let config = ProjectConfig::load_from_repo(&repo.path)?;
    run_lints(
        &LintDeps { git: &LocalGit::default(), connect: &connect, fallback: &no_fallback },
        &config,
        &repo.path,
        base,
    )
}

#[test]
fn lint_judges_committed_and_uncommitted_changes_since_the_merge_base() {
    let repo = linted_repo_with_change("lint-worktree").expect("linted repo");
    let model = FixedModel::answering("comments", "clean", 0.9, "restates");

    let outcome = lint(&repo, &model, None).expect("lint run");

    assert!(outcome.passed());
    let diffs = model.diffs_seen();
    assert_eq!(diffs.len(), 1);
    assert!(diffs[0].contains("+pub fn committed() {}"), "{}", diffs[0]);
    assert!(diffs[0].contains("+// uncommitted edit"), "{}", diffs[0]);
    assert!(!diffs[0].contains("comments.yml"), "the base itself is not part of the change: {}", diffs[0]);
}

#[test]
fn lint_leaves_out_untracked_files() {
    let repo = linted_repo_with_change("lint-untracked").expect("linted repo");
    repo.write("scratch.txt", "never added\n").expect("untracked file");
    let model = FixedModel::answering("comments", "clean", 0.9, "restates");

    lint(&repo, &model, None).expect("lint run");

    assert!(!model.diffs_seen()[0].contains("never added"));
}

#[test]
fn checkout_matching_its_base_has_nothing_to_judge() {
    let repo = linted_repo_with_change("lint-clean").expect("linted repo");
    repo.git(&["checkout", "--quiet", "--", "src/lib.rs"]).expect("drop the uncommitted edit");
    let model = FixedModel::answering("comments", "clean", 0.9, "restates");

    let outcome = lint(&repo, &model, Some("HEAD")).expect("lint run");

    assert!(matches!(outcome, LintOutcome::EmptyDiff { ref base } if base == "HEAD"), "{outcome:?}");
    assert!(model.diffs_seen().is_empty());
}

#[test]
fn unknown_base_is_an_error() {
    let repo = linted_repo_with_change("lint-bad-base").expect("linted repo");

    let result = lint(&repo, &FixedModel::default(), Some("no-such-branch"));

    assert!(result.is_err());
}
