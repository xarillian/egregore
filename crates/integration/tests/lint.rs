//! Runs decision-model lints against real git checkouts.

mod support;

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::ClassifierBackend;
use egregore_factory_workflows::lint::{LintDeps, LintOutcome, run_lints};
use egregore_swarm_runtime::git::LocalGit;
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

    assert!(matches!(outcome, LintOutcome::EmptyDiff { ref base, generated: None } if base == "HEAD"), "{outcome:?}");
    assert!(model.diffs_seen().is_empty());
}

#[test]
fn changes_to_generated_files_alone_leave_nothing_to_judge() {
    let repo = linted_repo_with_change("lint-generated").expect("linted repo");
    repo.git(&["checkout", "--quiet", "--", "src/lib.rs"]).expect("drop the uncommitted edit");
    repo.write(".gitattributes", "*.pb.go gitlab-generated\n").expect("attributes");
    repo.write("api/service.pb.go", "// generated\n").expect("generated file");
    repo.git(&["add", ".gitattributes", "api/service.pb.go"]).expect("stage");
    repo.git(&["commit", "--quiet", "-m", "mark protobuf output generated"]).expect("commit");
    repo.write("api/service.pb.go", "// regenerated\n").expect("regenerate");
    let model = FixedModel::answering("comments", "clean", 0.9, "restates");

    let outcome = lint(&repo, &model, Some("HEAD")).expect("lint run");

    assert_eq!(
        outcome.lines(),
        [
            "[PASS] lints                no changes since the merge base with HEAD, apart from 1 generated file, so there is nothing to judge"
        ]
    );
    assert!(model.diffs_seen().is_empty());
}

/// Git reads an index of about 1,000 files or more on several threads.
#[test]
fn a_checkout_of_thousands_of_files_is_judged() {
    let repo = linted_repo_with_change("lint-many-files").expect("linted repo");
    let files: Vec<_> = (0..2400).map(|n| format!("vendor/{}/{n}.txt", n / 10)).collect();
    files.iter().try_for_each(|file| repo.write(file, "vendored\n")).expect("vendored files");
    repo.git(&["add", "vendor"]).expect("stage");
    repo.git(&["commit", "--quiet", "-m", "vendor a library"]).expect("commit");
    files.iter().try_for_each(|file| repo.write(file, "patched!\n")).expect("patched files");
    let model = FixedModel::answering("comments", "clean", 0.9, "restates");

    let outcome = lint(&repo, &model, Some("HEAD"));

    assert!(outcome.is_ok(), "{outcome:?}");
}

#[test]
fn unknown_base_is_an_error() {
    let repo = linted_repo_with_change("lint-bad-base").expect("linted repo");

    let result = lint(&repo, &FixedModel::default(), Some("no-such-branch"));

    assert!(result.is_err());
}
