use std::path::Path;

use crate::support::{
    ClassifierSet, FixedModel, TempRepo, create_executable_script, lint_deps_without_model, linted_repo_with_change,
    no_fallback, shipped_body_rules, write_standard_classifiers,
};
use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::hooks::{HookVerdict, validate_commit_message};
use egregore_factory_rules::model_attribution::ModelAttribution;
use egregore_factory_rules::ports::ClassifierBackend;
use egregore_factory_workflows::hooks::run_preflight;
use egregore_factory_workflows::lint::LintDeps;
use egregore_harness_env::guardrails::{run_guard, run_stop};
use egregore_swarm_runtime::git::LocalGit;

#[test]
fn guard_refuses_guardrail_paths_and_allows_regular_source_files() {
    let repo = TempRepo::new("hook-guard").expect("temp repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesOnly).expect("classifiers");
    repo.write("src/lib.rs", "pub fn ok() {}\n").expect("write src");

    let refused = run_guard(&repo.path, Path::new(".agents/classifiers/issues/scope.yml"), None).expect("run guard");
    assert!(matches!(refused, HookVerdict::Refuse(msg) if msg.contains("guardrail file")));

    let allowed = run_guard(&repo.path, Path::new("src/lib.rs"), None).expect("run guard");
    assert_eq!(allowed, HookVerdict::Allow);
}

#[test]
fn commit_msg_and_pre_pr_enforce_conventions_and_humanize_rules() {
    let repo = TempRepo::new("hook-preflight").expect("temp repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesOnly).expect("classifiers");

    assert_eq!(
        validate_commit_message("feat(hooks): enforce humanize checks", ModelAttribution::Refused),
        HookVerdict::Allow
    );
    assert!(matches!(validate_commit_message("bad commit message", ModelAttribution::Refused), HookVerdict::Refuse(_)));

    let valid_pr = "\
Closes #19

# Description
Add commit message validation to the hooks command.

## Divergences
None.

# Testing
## Suite
Ran.
## Benchmarks
Not applicable.

# Reversion
Revert the merge commit.

# Detail Log
# Detail
More.
# Changelog
- A file.
";
    let git = LocalGit::default();
    let lints = lint_deps_without_model(&git);
    let config = ProjectConfig::load_or_default(&repo.path).expect("manifest");
    assert_eq!(
        run_preflight(
            &repo.path,
            &config,
            valid_pr,
            "egregore/19-commit-hook",
            None,
            &shipped_body_rules(ModelAttribution::Refused),
            &lints
        ),
        HookVerdict::Allow
    );

    let ai_slop_pr = valid_pr.replace("Add", "Delve into and leverage");
    assert!(matches!(
        run_preflight(&repo.path, &config, &ai_slop_pr, "egregore/19-commit-hook", None, &shipped_body_rules(ModelAttribution::Refused), &lints),
        HookVerdict::Refuse(msg) if msg.contains("delve") && msg.contains("leverage")
    ));
}

const VALID_PR: &str = "Closes #9\n\n# Description\nAdd a feature.\n\n## Divergences\nNone.\n\n# Testing\n## Suite\nRan.\n## Benchmarks\nNot applicable.\n\n# Reversion\nRevert the merge commit.\n\n# Detail Log\n# Detail\nMore.\n# Changelog\n- A file.\n";

/// Runs `preflight` on `body` in `repo` with `model` judging its lints.
fn preflight_judged_by(repo: &TempRepo, model: &FixedModel, body: &str) -> Result<HookVerdict> {
    let connect =
        |_: &ProjectConfig| -> Result<Option<Box<dyn ClassifierBackend>>> { Ok(Some(Box::new(model.clone()))) };
    let lints = LintDeps { git: &LocalGit::default(), connect: &connect, fallback: &no_fallback };
    let config = ProjectConfig::load_or_default(&repo.path)?;
    Ok(run_preflight(
        &repo.path,
        &config,
        body,
        "egregore/9-feature",
        None,
        &shipped_body_rules(ModelAttribution::Refused),
        &lints,
    ))
}

#[test]
fn preflight_allows_a_failing_lint_with_an_advisory_naming_it_and_its_probability() {
    let repo = linted_repo_with_change("preflight-lint-fail").expect("linted repo");
    let model = FixedModel::answering("comments", "restates", 0.9, "clean");

    let verdict = preflight_judged_by(&repo, &model, VALID_PR).expect("preflight");

    let HookVerdict::AllowWithNotice(notice) = verdict else {
        panic!("a failing lint must only advise, got {verdict:?}")
    };
    assert!(notice.starts_with("Lints failed. Lints are advisory here"), "{notice}");
    assert!(
        notice.contains(
            "A failing lint fails the `Lints` status in CI, and an agent repairs it. `egregore lint --base origin/main` judges them again"
        ),
        "{notice}"
    );
    assert!(notice.contains("[FAIL] comments             restates; passing choices 0.10, needs 0.80"), "{notice}");
}

#[test]
fn preflight_still_refuses_a_bad_body_before_judging_lints() {
    let repo = linted_repo_with_change("preflight-bad-body").expect("linted repo");
    let model = FixedModel::answering("comments", "restates", 0.9, "clean");

    let verdict =
        preflight_judged_by(&repo, &model, &VALID_PR.replace("# Reversion", "# Rollback")).expect("preflight");

    let HookVerdict::Refuse(reason) = verdict else { panic!("a bad body must refuse, got {verdict:?}") };
    assert!(reason.contains("missing the heading `Reversion` of the template that egregore ships"), "{reason}");
    assert!(model.diffs_seen().is_empty());
}

#[test]
fn preflight_allows_a_change_every_lint_passes() {
    let repo = linted_repo_with_change("preflight-lint-pass").expect("linted repo");
    let model = FixedModel::answering("comments", "clean", 0.95, "restates");

    let verdict = preflight_judged_by(&repo, &model, VALID_PR).expect("preflight");

    let HookVerdict::AllowWithNotice(notice) = verdict else { panic!("passing lints must allow, got {verdict:?}") };
    assert!(notice.starts_with("Lints passed."), "{notice}");
}

#[test]
fn preflight_without_lints_never_reaches_a_decision_model() {
    let repo = linted_repo_with_change("preflight-no-lints").expect("repo");
    std::fs::remove_dir_all(repo.path.join(".agents/lints")).expect("remove lints");
    let config = ProjectConfig::load_or_default(&repo.path).expect("manifest");

    let verdict = run_preflight(
        &repo.path,
        &config,
        VALID_PR,
        "egregore/9-feature",
        None,
        &shipped_body_rules(ModelAttribution::Refused),
        &lint_deps_without_model(&LocalGit::default()),
    );

    assert_eq!(verdict, HookVerdict::Allow);
}

#[test]
fn preflight_allows_when_its_lints_cannot_run_saying_why() {
    let repo = linted_repo_with_change("preflight-lint-error").expect("linted repo");
    let config = ProjectConfig::load_or_default(&repo.path).expect("manifest");

    let verdict = run_preflight(
        &repo.path,
        &config,
        VALID_PR,
        "egregore/9-feature",
        None,
        &shipped_body_rules(ModelAttribution::Refused),
        &lint_deps_without_model(&LocalGit::default()),
    );

    let HookVerdict::AllowWithNotice(notice) = verdict else { panic!("lints that cannot run must only advise") };
    assert!(
        notice.starts_with("Lints could not run: Configuration error: this test has no decision model"),
        "{notice}"
    );
    assert!(notice.contains("The lints run in the `Lints` job"), "{notice}");
}

#[test]
fn stop_hook_caches_passing_worktree_state_and_skips_redundant_checks() {
    let repo = TempRepo::new("hook-stop").expect("temp repo");
    let log_dir = TempRepo::new("hook-stop-log").expect("log dir");
    write_standard_classifiers(&repo, ClassifierSet::IssuesOnly).expect("classifiers");
    let count_file = log_dir.path.join("verify_runs.txt");
    let verify_script = format!(
        "#!/usr/bin/env sh\n\
c=$(cat \"{0}\" 2>/dev/null || echo 0)\n\
echo $((c + 1)) > \"{0}\"\n\
exit 0\n",
        count_file.display()
    );
    create_executable_script(&repo.path, "verify.sh", &verify_script).expect("write verify");
    repo.write(".agents/egregore.toml", "default_branch = \"main\"\nverify_cmd = [\"./verify.sh\"]\n")
        .expect("write config");
    repo.init_git_with_base("main").expect("init git");

    let verify = ["./verify.sh".to_owned()];

    // First dirty edit triggers verify.sh once.
    repo.write("src/lib.rs", "pub fn x() -> u8 { 1 }\n").expect("dirty change");
    assert_eq!(run_stop(&repo.path, &verify, "main").expect("first stop"), HookVerdict::Allow);
    assert_eq!(std::fs::read_to_string(&count_file).expect("count").trim(), "1");

    // Second stop with identical files skips verify.sh.
    assert_eq!(run_stop(&repo.path, &verify, "main").expect("second stop"), HookVerdict::Allow);
    assert_eq!(std::fs::read_to_string(&count_file).expect("count").trim(), "1");

    // Modifying a file invalidates the cached tree hash and runs verify.sh again.
    repo.write("src/lib.rs", "pub fn x() -> u8 { 2 }\n").expect("second change");
    assert_eq!(run_stop(&repo.path, &verify, "main").expect("third stop"), HookVerdict::Allow);
    assert_eq!(std::fs::read_to_string(&count_file).expect("count").trim(), "2");
}
