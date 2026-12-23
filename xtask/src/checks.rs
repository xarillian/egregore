//! The checks a change must pass, run together by `cargo xtask` or alone by name.

use std::io::Write;

use clap::Subcommand;

use crate::pillar_dag;
use crate::runner::{Invocation, Result, Runner, run};

/// One check. The variants are also the subcommands that run a check alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Subcommand)]
pub(crate) enum Check {
    /// Check that the code is formatted
    Fmt,
    /// Lint every target with clippy, and fail on warnings
    Clippy,
    /// Build the rustdoc, and fail on warnings
    Doc,
    /// Check that every crate respects the pillar dependency DAG
    PillarDag,
    /// Run the workspace tests
    Test,
    /// Run the mutation scorer's Python tests
    Scorer,
}

impl Check {
    /// Every check, in the order `cargo xtask` runs them.
    pub(crate) const ALL: [Self; 6] = [Self::Fmt, Self::Clippy, Self::Doc, Self::PillarDag, Self::Test, Self::Scorer];

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Fmt => "fmt",
            Self::Clippy => "clippy",
            Self::Doc => "doc",
            Self::PillarDag => "pillar-dag",
            Self::Test => "test",
            Self::Scorer => "scorer",
        }
    }

    pub(crate) fn run(self, runner: &dyn Runner) -> Result<()> {
        let invocation = match self {
            Self::PillarDag => return pillar_dag::check(runner),
            Self::Fmt => Invocation::new("cargo", ["fmt", "--all", "--", "--check"]),
            Self::Clippy => {
                Invocation::new("cargo", ["clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings"])
            }
            Self::Doc => Invocation::new("cargo", ["doc", "--workspace", "--no-deps", "--locked"])
                .env("RUSTDOCFLAGS", "-D warnings"),
            Self::Test => Invocation::new("cargo", ["test", "--workspace", "--all-targets", "--locked"]),
            Self::Scorer => Invocation::new(
                "python3",
                ["-m", "unittest", "discover", "-s", ".github/scripts", "-p", "test_*.py", "-v"],
            ),
        };
        run(runner, &invocation)
    }
}

/// Runs every check, past failures, and names the failed ones in the error.
///
/// The error is the last thing the caller prints, because the `stop` hook cuts the middle out of long output.
pub(crate) fn run_checks(runner: &dyn Runner, progress: &mut dyn Write) -> Result<()> {
    let mut failed = Vec::new();
    for check in Check::ALL {
        report(progress, &format!("==> {}", check.name()))?;
        if let Err(message) = check.run(runner) {
            report(progress, &message)?;
            failed.push(check.name());
        }
    }
    if failed.is_empty() {
        return Ok(());
    }
    Err(format!("Failed: {}. Rerun one with `cargo xtask <name>`.", failed.join(", ")))
}

fn report(progress: &mut dyn Write, line: &str) -> Result<()> {
    writeln!(progress, "{line}").map_err(|err| format!("cannot print progress: {err}"))
}

#[cfg(test)]
mod tests {
    use super::{Check, run_checks};
    use crate::runner::fake::FakeRunner;

    const METADATA: &str = r#"{"workspace_root":"/repo","packages":[]}"#;
    const COMMANDS: [&str; 6] = [
        "cargo fmt --all -- --check",
        "cargo clippy --workspace --all-targets --locked -- -D warnings",
        "RUSTDOCFLAGS=\"-D warnings\" cargo doc --workspace --no-deps --locked",
        "cargo metadata --format-version 1 --no-deps --locked",
        "cargo test --workspace --all-targets --locked",
        "python3 -m unittest discover -s .github/scripts -p test_*.py -v",
    ];

    fn passing() -> FakeRunner {
        FakeRunner::default().answer("cargo metadata", 0, METADATA)
    }

    #[test]
    fn each_check_runs_its_one_command() {
        for (check, command) in Check::ALL.into_iter().zip(COMMANDS) {
            // Setup
            let runner = passing();

            // Execute
            check.run(&runner).expect("check passes");

            // Assert
            assert_eq!(runner.lines(), [command]);
        }
    }

    #[test]
    fn every_check_runs_past_failures_and_the_error_names_the_failed_ones() {
        // Setup
        let runner = passing().answer("cargo clippy", 101, "").answer("cargo test", 101, "");
        let mut progress = Vec::new();

        // Execute
        let outcome = run_checks(&runner, &mut progress);

        // Assert
        assert_eq!(runner.lines(), COMMANDS);
        assert_eq!(outcome, Err("Failed: clippy, test. Rerun one with `cargo xtask <name>`.".to_owned()));
        let progress = String::from_utf8(progress).expect("utf-8");
        let headings: Vec<&str> = progress.lines().filter_map(|line| line.strip_prefix("==> ")).collect();
        assert_eq!(headings, Check::ALL.map(Check::name));
    }

    #[test]
    fn all_checks_passing_succeeds() {
        // Setup
        let runner = passing();

        // Execute
        let outcome = run_checks(&runner, &mut Vec::new());

        // Assert
        assert_eq!(outcome, Ok(()));
    }

    #[test]
    fn a_check_that_cannot_start_fails_by_name_and_later_checks_still_run() {
        // Setup
        let runner = passing().missing("RUSTDOCFLAGS");
        let mut progress = Vec::new();

        // Execute
        let outcome = run_checks(&runner, &mut progress);

        // Assert
        assert_eq!(runner.lines(), COMMANDS);
        assert!(outcome.expect_err("doc fails").starts_with("Failed: doc."));
        assert!(String::from_utf8(progress).expect("utf-8").contains("cannot start"));
    }
}
