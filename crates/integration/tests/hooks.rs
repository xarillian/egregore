mod support;

use std::path::Path;

use egregore_domain::hooks::HookVerdict;
use egregore_engine::hooks::{run_commit_msg, run_pre_edit, run_pre_pr, run_stop};
use support::{ClassifierSet, TempRepo, create_executable_script, write_standard_classifiers};

#[test]
fn pre_edit_refuses_guardrail_paths_and_allows_regular_source_files() {
    let repo = TempRepo::new("hook-pre-edit").expect("temp repo");
    write_standard_classifiers(&repo, ClassifierSet::IssuesOnly).expect("classifiers");
    repo.write("src/lib.rs", "pub fn ok() {}\n").expect("write src");

    let refused = run_pre_edit(&repo.path, Path::new(".agents/classifiers/issues/scope.yml")).expect("run pre_edit");
    assert!(matches!(refused, HookVerdict::Refuse(msg) if msg.contains("guardrail file")));

    let allowed = run_pre_edit(&repo.path, Path::new("src/lib.rs")).expect("run pre_edit");
    assert_eq!(allowed, HookVerdict::Allow);
}

#[test]
fn commit_msg_and_pre_pr_enforce_conventions_and_humanize_rules() {
    let repo = TempRepo::new("hook-pre-pr").expect("temp repo");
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
    assert_eq!(run_pre_pr(&repo.path, valid_pr, "egregore/19-commit-hook").expect("pre_pr"), HookVerdict::Allow);

    let ai_slop_pr = valid_pr.replace("Add", "Delve into and leverage");
    assert!(matches!(
        run_pre_pr(&repo.path, &ai_slop_pr, "egregore/19-commit-hook").expect("pre_pr"),
        HookVerdict::Refuse(msg) if msg.contains("delve") && msg.contains("leverage")
    ));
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
    assert_eq!(run_stop(&repo.path).expect("first stop"), HookVerdict::Allow);
    assert_eq!(std::fs::read_to_string(&count_file).expect("count").trim(), "1");

    // Second stop with identical files skips verify.sh.
    assert_eq!(run_stop(&repo.path).expect("second stop"), HookVerdict::Allow);
    assert_eq!(std::fs::read_to_string(&count_file).expect("count").trim(), "1");

    // Modifying a file invalidates the cached tree hash and runs verify.sh again.
    repo.write("src/lib.rs", "pub fn x() -> u8 { 2 }\n").expect("second change");
    assert_eq!(run_stop(&repo.path).expect("third stop"), HookVerdict::Allow);
    assert_eq!(std::fs::read_to_string(&count_file).expect("count").trim(), "2");
}
