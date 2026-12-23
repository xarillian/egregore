//! Checks that CI repeats every code quality hook, so a change made without the hooks meets the same checks.

use std::fs;
use std::path::Path;

use egregore_contracts::CiCheck;
use egregore_contracts::error::{Error, Result};
use serde_yaml_ng::Value;

use crate::diagnose::DoctorFinding;

const GIT_HOOKS_DIR: &str = ".githooks";
const CI_WORKFLOW: &str = ".github/workflows/ci.yml";
/// The job whose check the default branch requires. A step outside the jobs it needs can fail without blocking a merge.
const REQUIRED_JOB: &str = "CI";
const TRIAGE_WORKFLOW: &str = ".github/workflows/egregore.yml";

/// Returns the names of the git hooks in `.githooks/`, sorted, or none when the directory is absent.
///
/// # Errors
///
/// Returns [`Error::Io`] if the directory cannot be read.
pub fn git_hooks(repo_path: &Path) -> Result<Vec<String>> {
    let dir = repo_path.join(GIT_HOOKS_DIR);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut names = fs::read_dir(dir)?
        .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
        .collect::<Result<Vec<String>>>()?;
    names.sort();
    Ok(names)
}

/// Returns whether `repo_path` holds the egregore workspace, the only one this self-hosting check describes.
fn is_egregore_workspace(repo_path: &Path) -> bool {
    repo_path.join("Cargo.toml").is_file() && repo_path.join("crates/foundation").is_dir()
}

/// Checks that the egregore workspace's CI repeats each of `required` and runs the manifest's `guard_cmd`. Returns
/// `None` for any other repository, whose CI egregore does not know.
#[must_use]
pub fn check_ci_parity(repo_path: &Path, required: &[CiCheck], guard_cmd: Option<&[String]>) -> Option<DoctorFinding> {
    if !is_egregore_workspace(repo_path) {
        return None;
    }
    Some(match missing_from_ci(repo_path, required, guard_cmd) {
        Ok(missing) if missing.is_empty() => DoctorFinding::pass("ci-parity", "CI repeats every code quality hook"),
        Ok(missing) => DoctorFinding::fail("ci-parity", missing.join("; ")),
        Err(err) => DoctorFinding::fail("ci-parity", err.to_string()),
    })
}

fn missing_from_ci(repo_path: &Path, required: &[CiCheck], guard_cmd: Option<&[String]>) -> Result<Vec<String>> {
    let ci = read_workflow(repo_path, CI_WORKFLOW)?;
    let triage = read_workflow(repo_path, TRIAGE_WORKFLOW)?;
    let commands = required_commands(&ci);
    let ci_runs = |wanted: &str| commands.contains(&wanted);
    let mut missing = Vec::new();
    if !runs_on_every_pull_request(&ci) {
        missing.push(format!("{CI_WORKFLOW} does not run on every pull request"));
    }
    for check in required {
        match check {
            CiCheck::GitHook => {
                let scripts = git_hooks(repo_path)?.into_iter().map(|name| format!("{GIT_HOOKS_DIR}/{name}"));
                missing.extend(
                    scripts
                        .filter(|script| !ci_runs(script))
                        .map(|script| format!("no required step in {CI_WORKFLOW} runs `{script}`")),
                );
            }
            CiCheck::Verify => {
                if !commands.iter().any(|command| command.ends_with(" -- verify")) {
                    missing.push(format!("no required step in {CI_WORKFLOW} runs `egregore verify`"));
                }
            }
            CiCheck::Guardrails => {
                if !jobs(&triage).filter_map(|job| text(job, "uses")).any(|used| used.contains("/review-triage.yml@")) {
                    missing.push(format!("{TRIAGE_WORKFLOW} does not call review triage, which holds guardrail edits"));
                }
                if let Some(command) = guard_cmd.map(|words| words.join(" ")).filter(|command| !ci_runs(command)) {
                    missing.push(format!("no required step in {CI_WORKFLOW} runs the `guard_cmd` `{command}`"));
                }
            }
        }
    }
    Ok(missing)
}

fn read_workflow(repo_path: &Path, relative: &str) -> Result<Value> {
    let raw = fs::read_to_string(repo_path.join(relative))
        .map_err(|err| Error::Validation(format!("cannot read {relative}: {err}")))?;
    serde_yaml_ng::from_str(&raw).map_err(|err| Error::Validation(format!("cannot parse {relative}: {err}")))
}

/// Returns whether `workflow` runs on pull requests with no branch, path, or type filter.
fn runs_on_every_pull_request(workflow: &Value) -> bool {
    workflow.get("on").and_then(|on| on.get("pull_request")).is_some_and(Value::is_null)
}

/// Returns each command that must succeed before [`REQUIRED_JOB`] does.
fn required_commands(workflow: &Value) -> Vec<&str> {
    let required = jobs(workflow).find(|job| text(job, "name") == Some(REQUIRED_JOB));
    required
        .into_iter()
        .flat_map(|job| items(job, "needs"))
        .filter_map(|name| workflow.get("jobs")?.get(name))
        .filter(|job| must_succeed(job))
        .flat_map(|job| items(job, "steps"))
        .filter(|step| must_succeed(step))
        .filter_map(|step| text(step, "run"))
        .collect()
}

/// Returns whether `node`, a job or a step, always runs and fails the workflow when it fails.
fn must_succeed(node: &Value) -> bool {
    node.get("if").is_none() && node.get("continue-on-error").is_none_or(|value| value.as_bool() == Some(false))
}

fn jobs(workflow: &Value) -> impl Iterator<Item = &Value> {
    workflow.get("jobs").and_then(Value::as_mapping).into_iter().flat_map(|jobs| jobs.values())
}

fn items<'a>(node: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> + use<'a> {
    node.get(key).and_then(Value::as_sequence).into_iter().flatten()
}

fn text<'a>(node: &'a Value, key: &str) -> Option<&'a str> {
    node.get(key).and_then(Value::as_str).map(str::trim)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use egregore_contracts::CiCheck;

    use super::{check_ci_parity, git_hooks};
    use crate::diagnose::{CheckStatus, DoctorFinding};

    const EVERY_CHECK: &[CiCheck] = &[CiCheck::GitHook, CiCheck::Verify, CiCheck::Guardrails];
    const CI: &str = r"
on:
  pull_request:
jobs:
  lint:
    steps:
      - run: .githooks/pre-commit
  test:
    steps:
      - name: Tests
        run: cargo run -- verify
  ci:
    name: CI
    if: always()
    needs: [lint, test]
";
    const TRIAGE: &str = "jobs:\n  triage:\n    uses: acme/factory/.github/workflows/review-triage.yml@main\n";

    static NEXT: AtomicU64 = AtomicU64::new(0);

    /// An egregore workspace with a `pre-commit` hook, removed when the test ends.
    struct Workspace(PathBuf);

    impl Workspace {
        fn with_workflows(ci: &str, triage: &str) -> Self {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!("egregore-ci-parity-{}-{id}", std::process::id()));
            for dir in ["crates/foundation", ".githooks", ".github/workflows"] {
                fs::create_dir_all(root.join(dir)).expect("directory");
            }
            let workspace = Self(root);
            workspace.write("Cargo.toml", "");
            workspace.write(".githooks/pre-commit", "#!/bin/sh\n");
            workspace.write(".github/workflows/ci.yml", ci);
            workspace.write(".github/workflows/egregore.yml", triage);
            workspace
        }

        fn write(&self, relative: &str, text: &str) {
            fs::write(self.0.join(relative), text).expect("write");
        }

        fn check(&self, guard_cmd: Option<&[String]>) -> DoctorFinding {
            check_ci_parity(&self.0, EVERY_CHECK, guard_cmd).expect("an egregore workspace")
        }
    }

    impl Drop for Workspace {
        fn drop(&mut self) {
            drop(fs::remove_dir_all(&self.0));
        }
    }

    #[test]
    fn ci_that_repeats_every_quality_hook_passes() {
        // Setup
        let workspace = Workspace::with_workflows(CI, TRIAGE);

        // Execute
        let finding = workspace.check(None);

        // Assert
        assert_eq!(finding.status, CheckStatus::Pass, "{finding}");
    }

    #[test]
    fn each_quality_hook_ci_does_not_repeat_fails_by_name() {
        // Setup
        let workspace = Workspace::with_workflows("on:\n  pull_request:\njobs: {}\n", "jobs: {}\n");

        // Execute
        let finding = workspace.check(None);

        // Assert
        assert_eq!(finding.status, CheckStatus::Fail);
        for hook in ["`.githooks/pre-commit`", "`egregore verify`", "review triage"] {
            assert!(finding.detail.contains(hook), "{hook} in {finding}");
        }
    }

    #[test]
    fn a_step_that_cannot_block_a_merge_does_not_count() {
        // Setup
        let hook = "      - run: .githooks/pre-commit\n";
        let excused = [
            CI.replace(hook, "      - run: .githooks/pre-commit\n        if: github.actor == 'octocat'\n"),
            CI.replace(hook, "      - run: .githooks/pre-commit\n        continue-on-error: true\n"),
            CI.replace("  lint:\n", "  lint:\n    if: false\n"),
            CI.replace("needs: [lint, test]", "needs: [test]"),
        ];

        for ci in excused {
            // Execute
            let finding = Workspace::with_workflows(&ci, TRIAGE).check(None);

            // Assert
            assert_eq!(
                finding.detail, "no required step in .github/workflows/ci.yml runs `.githooks/pre-commit`",
                "{ci}"
            );
        }
    }

    #[test]
    fn a_workflow_that_skips_some_pull_requests_fails() {
        // Setup
        let filtered = CI.replace("  pull_request:\n", "  pull_request:\n    paths: [src]\n");

        // Execute
        let finding = Workspace::with_workflows(&filtered, TRIAGE).check(None);

        // Assert
        assert_eq!(finding.detail, ".github/workflows/ci.yml does not run on every pull request");
    }

    #[test]
    fn a_git_hook_added_without_a_ci_step_fails() {
        // Setup
        let workspace = Workspace::with_workflows(CI, TRIAGE);
        workspace.write(".githooks/pre-push", "#!/bin/sh\n");

        // Execute
        let finding = workspace.check(None);

        // Assert
        assert_eq!(git_hooks(&workspace.0).expect("hooks"), ["pre-commit", "pre-push"]);
        assert_eq!(finding.detail, "no required step in .github/workflows/ci.yml runs `.githooks/pre-push`");
    }

    #[test]
    fn a_guard_command_needs_a_ci_step_of_its_own() {
        // Setup
        let guard_cmd = ["just".to_owned(), "arch".to_owned()];
        let without = Workspace::with_workflows(CI, TRIAGE);
        let with = Workspace::with_workflows(
            &CI.replace("  test:\n    steps:\n", "  test:\n    steps:\n      - run: just arch\n"),
            TRIAGE,
        );

        // Execute
        let [missing, repeated] = [&without, &with].map(|workspace| workspace.check(Some(&guard_cmd)));

        // Assert
        assert_eq!(missing.detail, "no required step in .github/workflows/ci.yml runs the `guard_cmd` `just arch`");
        assert_eq!(repeated.status, CheckStatus::Pass, "{repeated}");
    }

    #[test]
    fn a_missing_workflow_file_fails_and_is_named() {
        // Setup
        let workspace = Workspace::with_workflows(CI, TRIAGE);
        fs::remove_file(workspace.0.join(".github/workflows/ci.yml")).expect("remove");

        // Execute
        let finding = workspace.check(None);

        // Assert
        assert_eq!(finding.status, CheckStatus::Fail);
        assert!(finding.detail.contains("cannot read .github/workflows/ci.yml"), "{finding}");
    }

    #[test]
    fn another_repository_gets_no_finding_and_may_have_no_git_hooks() {
        // Setup
        let workspace = Workspace::with_workflows(CI, TRIAGE);
        fs::remove_dir(workspace.0.join("crates/foundation")).expect("remove");
        fs::remove_dir_all(workspace.0.join(".githooks")).expect("remove");

        // Execute
        let finding = check_ci_parity(&workspace.0, EVERY_CHECK, None);

        // Assert
        assert_eq!(finding, None);
        assert!(git_hooks(&workspace.0).expect("hooks").is_empty());
    }
}
