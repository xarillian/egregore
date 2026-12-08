mod support;

use std::path::Path;

use egregore_adapters::git::LocalGit;
use egregore_adapters::github::GitHubAdapter;
use egregore_domain::config::ProjectConfig;
use egregore_domain::error::{Error, Result};
use egregore_domain::hooks::HookVerdict;
use egregore_domain::ports::ClassifierBackend;
use egregore_domain::ports::RepoId;
use egregore_engine::hooks::{Outbox, run_commit_msg, run_guard, run_preflight, run_stop};
use egregore_engine::lint::LintDeps;
use support::{
    ClassifierSet, FixedModel, MockServer, TempRepo, create_executable_script, lint_deps_without_model,
    linted_repo_with_change, no_fallback, write_standard_classifiers,
};

#[test]
fn guard_refuses_guardrail_paths_and_allows_regular_source_files() {
    let repo = TempRepo::new("hook-guard").expect("temp repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesOnly).expect("classifiers");
    repo.write("src/lib.rs", "pub fn ok() {}\n").expect("write src");

    let refused = run_guard(&repo.path, Path::new(".agents/classifiers/issues/scope.yml")).expect("run guard");
    assert!(matches!(refused, HookVerdict::Refuse(msg) if msg.contains("guardrail file")));

    let allowed = run_guard(&repo.path, Path::new("src/lib.rs")).expect("run guard");
    assert_eq!(allowed, HookVerdict::Allow);
}

#[test]
fn commit_msg_and_pre_pr_enforce_conventions_and_humanize_rules() {
    let repo = TempRepo::new("hook-preflight").expect("temp repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesOnly).expect("classifiers");

    assert_eq!(run_commit_msg("feat(hooks): enforce humanize checks"), HookVerdict::Allow);
    assert!(matches!(run_commit_msg("bad commit message"), HookVerdict::Refuse(_)));

    let valid_pr = "\
Closes #19

# Description
Add commit message validation to the hooks command.

## Differences from the issue
None.

# Reversion
Revert the merge commit.
";
    let git = LocalGit::default();
    let lints = lint_deps_without_model(&git);
    assert_eq!(
        run_preflight(&repo.path, valid_pr, "egregore/19-commit-hook", None, &lints).expect("preflight"),
        HookVerdict::Allow
    );

    let ai_slop_pr = valid_pr.replace("Add", "Delve into and leverage");
    assert!(matches!(
        run_preflight(&repo.path, &ai_slop_pr, "egregore/19-commit-hook", None, &lints).expect("preflight"),
        HookVerdict::Refuse(msg) if msg.contains("delve") && msg.contains("leverage")
    ));
}

const VALID_PR: &str = "Closes #9\n\n# Description\nAdd a feature.\n\n## Differences from the issue\nNone.\n\n# Reversion\nRevert the merge commit.\n";

/// Runs `preflight` on `body` in `repo` with `model` judging its lints.
fn preflight_judged_by(repo: &TempRepo, model: &FixedModel, body: &str) -> Result<HookVerdict> {
    let connect =
        |_: &ProjectConfig| -> Result<Option<Box<dyn ClassifierBackend>>> { Ok(Some(Box::new(model.clone()))) };
    let lints = LintDeps { git: &LocalGit::default(), connect: &connect, fallback: &no_fallback };
    run_preflight(&repo.path, body, "egregore/9-feature", None, &lints)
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
            "review triage holds the pull request while a lint fails. `egregore lint --base origin/main` judges them again"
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
    assert!(reason.contains("missing required `reversion` section heading"), "{reason}");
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

    let verdict =
        run_preflight(&repo.path, VALID_PR, "egregore/9-feature", None, &lint_deps_without_model(&LocalGit::default()));

    assert_eq!(verdict.expect("preflight"), HookVerdict::Allow);
}

#[test]
fn preflight_allows_when_its_lints_cannot_run_saying_why() {
    let repo = linted_repo_with_change("preflight-lint-error").expect("linted repo");

    let verdict =
        run_preflight(&repo.path, VALID_PR, "egregore/9-feature", None, &lint_deps_without_model(&LocalGit::default()));

    let HookVerdict::AllowWithNotice(notice) = verdict.expect("preflight") else {
        panic!("lints that cannot run must only advise")
    };
    assert!(
        notice.starts_with("Lints could not run: Configuration error: this test has no decision model"),
        "{notice}"
    );
    assert!(notice.contains("Review triage in CI will judge the lints"), "{notice}");
}

/// Connects the `stop` hook to nothing, for repositories whose runs must never reach a forge.
fn no_outbox(_: &ProjectConfig) -> Result<Outbox> {
    Err(Error::Validation("this run must not reach the forge".to_owned()))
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

    // First dirty edit triggers verify.sh once.
    repo.write("src/lib.rs", "pub fn x() -> u8 { 1 }\n").expect("dirty change");
    assert_eq!(run_stop(&repo.path, &no_outbox).expect("first stop"), HookVerdict::Allow);
    assert_eq!(std::fs::read_to_string(&count_file).expect("count").trim(), "1");

    // Second stop with identical files skips verify.sh.
    assert_eq!(run_stop(&repo.path, &no_outbox).expect("second stop"), HookVerdict::Allow);
    assert_eq!(std::fs::read_to_string(&count_file).expect("count").trim(), "1");

    // Modifying a file invalidates the cached tree hash and runs verify.sh again.
    repo.write("src/lib.rs", "pub fn x() -> u8 { 2 }\n").expect("second change");
    assert_eq!(run_stop(&repo.path, &no_outbox).expect("third stop"), HookVerdict::Allow);
    assert_eq!(std::fs::read_to_string(&count_file).expect("count").trim(), "2");
}

/// Returns a repository on `egregore/issue-12` with one commit beyond `origin/main`.
fn issue_branch_with_a_commit(name: &str) -> Result<TempRepo> {
    let repo = TempRepo::new(name)?;
    repo.write(".agents/egregore.toml", "default_branch = \"main\"\n")?;
    repo.init_git_with_base("main")?;
    repo.git(&["update-ref", "refs/remotes/origin/main", "HEAD"])?;
    repo.write("src/lib.rs", "pub fn flag() {}\n")?;
    repo.commit_branch("egregore/issue-12", "feat: add a flag")?;
    Ok(repo)
}

/// Starts a GitHub whose `acme/widgets` answers `pulls` for any branch and labels issue #12 with `labels`.
fn github_with(pulls: serde_json::Value, labels: &'static [&'static str]) -> Result<MockServer> {
    let server = MockServer::start(move |req| {
        if req.path.starts_with("/repos/acme/widgets/pulls?") {
            return (200, pulls.to_string());
        }
        if req.path != "/graphql" {
            return (404, "{}".to_owned());
        }
        let label_nodes: Vec<_> = labels.iter().map(|name| serde_json::json!({ "name": name })).collect();
        let issue = serde_json::json!({
            "number": 12,
            "title": "Add a flag",
            "body": "",
            "issueType": null,
            "labels": { "nodes": label_nodes },
            "blockedBy": { "nodes": [] },
            "comments": { "nodes": [] }
        });
        (200, serde_json::json!({ "data": { "repository": { "issue": issue } } }).to_string())
    })?;
    Ok(server)
}

/// Runs the `stop` hook in `repo` against `github` as the forge and the tracker.
fn stop_against(repo: &TempRepo, github: &MockServer) -> Result<HookVerdict> {
    let adapter = || -> Result<GitHubAdapter> {
        let repo_id = RepoId::parse("acme/widgets")?;
        Ok(GitHubAdapter::with_urls(repo_id, &github.base_url, format!("{}/graphql", github.base_url), "tok"))
    };
    let connect = |_: &ProjectConfig| -> Result<Outbox> {
        Ok(Outbox { forge: Box::new(adapter()?), tracker: Box::new(adapter()?) })
    };
    run_stop(&repo.path, &connect)
}

#[test]
fn stop_hook_refuses_commits_with_no_pull_request_and_no_awaiting_decision_label() {
    let repo = issue_branch_with_a_commit("stop-unreported").expect("repo");
    let github = github_with(serde_json::json!([]), &["egregore:in-progress"]).expect("github");

    let verdict = stop_against(&repo, &github).expect("stop");

    let HookVerdict::Refuse(reason) = verdict else { panic!("an unreported run must be refused, got {verdict:?}") };
    assert!(reason.contains("Branch `egregore/issue-12` has commits beyond `origin/main`"), "{reason}");
    assert!(reason.contains("add the `egregore:awaiting-decision` label to #12"), "{reason}");
}

#[test]
fn stop_hook_allows_commits_with_an_open_pull_request() {
    let repo = issue_branch_with_a_commit("stop-open-pr").expect("repo");
    let github = github_with(serde_json::json!([{ "state": "open", "merged_at": null }]), &[]).expect("github");

    assert_eq!(stop_against(&repo, &github).expect("stop"), HookVerdict::Allow);
}

#[test]
fn stop_hook_allows_commits_whose_pull_request_merged() {
    let repo = issue_branch_with_a_commit("stop-merged-pr").expect("repo");
    let github = github_with(serde_json::json!([{ "state": "closed", "merged_at": "2026-12-07T00:00:00Z" }]), &[])
        .expect("github");

    assert_eq!(stop_against(&repo, &github).expect("stop"), HookVerdict::Allow);
}

#[test]
fn stop_hook_refuses_commits_whose_pull_request_closed_unmerged() {
    let repo = issue_branch_with_a_commit("stop-closed-pr").expect("repo");
    let github = github_with(serde_json::json!([{ "state": "closed", "merged_at": null }]), &[]).expect("github");

    assert!(matches!(stop_against(&repo, &github).expect("stop"), HookVerdict::Refuse(_)));
}

#[test]
fn stop_hook_allows_commits_on_an_issue_awaiting_a_decision() {
    let repo = issue_branch_with_a_commit("stop-awaiting-decision").expect("repo");
    let github =
        github_with(serde_json::json!([]), &["egregore:in-progress", "egregore:awaiting-decision"]).expect("github");

    assert_eq!(stop_against(&repo, &github).expect("stop"), HookVerdict::Allow);
}

#[test]
fn stop_hook_never_asks_the_forge_about_an_issue_branch_without_new_commits() {
    let repo = issue_branch_with_a_commit("stop-no-commits").expect("repo");
    repo.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]).expect("origin/main catches up");

    assert_eq!(run_stop(&repo.path, &no_outbox).expect("stop"), HookVerdict::Allow);
}
