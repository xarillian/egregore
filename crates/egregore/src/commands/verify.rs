//! `egregore verify`: runs the project's `verify_cmd`, the checks the `stop` hook runs when an agent finishes.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use clap::Args;

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::error::{Error, Result};
use egregore_harness_env::guardrails::WorktreeContent;

#[derive(Args)]
pub(crate) struct VerifyArgs {
    /// Checkout whose `verify_cmd` to run.
    #[arg(long, default_value = ".")]
    repo_path: PathBuf,
}

pub(crate) fn handle_verify(args: &VerifyArgs) -> Result<ExitCode> {
    verify(&args.repo_path)
}

/// Runs `verify_cmd` in `repo_path` with its output passed through, and succeeds only when the command does. A manifest
/// without one is an error, so a CI step cannot pass by checking nothing. A pass is recorded for the `stop` hook, which
/// then skips the command until the worktree changes.
fn verify(repo_path: &Path) -> Result<ExitCode> {
    let config = ProjectConfig::load_from_repo(repo_path)?;
    let Some((program, args)) = config.verify_cmd.split_first() else {
        return Err(Error::Validation(".agents/egregore.toml sets no `verify_cmd`, so nothing was checked".to_owned()));
    };
    let content = WorktreeContent::read(repo_path)?;
    let status = Command::new(program)
        .args(args)
        .current_dir(repo_path)
        .status()
        .map_err(|err| Error::RuleCommand(format!("failed to execute `{program}`: {err}")))?;
    if !status.success() {
        return Ok(ExitCode::FAILURE);
    }
    content.record_pass()?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::process::{Command, ExitCode};
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::verify;

    static NEXT: AtomicU64 = AtomicU64::new(0);

    /// A git repository with the manifest `manifest`, removed when the test ends.
    struct Project(PathBuf);

    impl Project {
        fn with_manifest(manifest: &str) -> Self {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!("egregore-verify-{}-{id}", std::process::id()));
            fs::create_dir_all(root.join(".agents")).expect("directory");
            fs::write(root.join(".agents/egregore.toml"), manifest).expect("manifest");
            let init = Command::new("git").args(["init", "--quiet"]).current_dir(&root).status().expect("git runs");
            assert!(init.success());
            Self(root)
        }
    }

    impl Drop for Project {
        fn drop(&mut self) {
            drop(fs::remove_dir_all(&self.0));
        }
    }

    #[test]
    fn verify_runs_the_command_in_the_project_and_reports_its_result() {
        // Setup
        let passing = Project::with_manifest("verify_cmd = [\"touch\", \"ran-here\"]\n");
        let failing = Project::with_manifest("verify_cmd = [\"false\"]\n");

        // Execute
        let codes = [&passing, &failing].map(|project| verify(&project.0).expect("the command starts"));

        // Assert
        assert_eq!(codes, [ExitCode::SUCCESS, ExitCode::FAILURE]);
        assert!(passing.0.join("ran-here").is_file());
    }

    #[test]
    fn a_manifest_without_a_verify_command_is_an_error() {
        // Setup
        let project = Project::with_manifest("");

        // Execute
        let refused = verify(&project.0).expect_err("nothing to run").to_string();

        // Assert
        assert!(refused.contains("verify_cmd"), "{refused}");
    }
}
