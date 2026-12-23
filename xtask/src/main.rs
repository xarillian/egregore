#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! `cargo xtask`: the commands for developing egregore itself.

use std::env;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};

mod checks;
mod mutants;
mod pillar_dag;
mod runner;
mod setup;

use checks::Check;
use runner::{Invocation, Result, Runner, SystemRunner, run};

/// Development commands for the egregore workspace. Without a command, runs every check.
#[derive(Debug, Parser)]
#[command(name = "xtask", bin_name = "cargo xtask")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    #[command(flatten)]
    Check(Check),
    /// Regenerate the committed config schemas and the config reference in the wiki
    Schemas,
    /// Run and score the mutation tests for this branch's diff
    ///
    /// The diff runs from the merge base with `--base` to the working tree. It leaves out untracked files until `git
    /// add -N` lists them. `--base` is not fetched first.
    Mutants {
        /// Ref the branch is compared with
        #[arg(long, default_value = "origin/main")]
        base: String,
    },
    /// Run the mutation tests of one pillar's packages, for the weekly workflow
    MutantsPillar {
        /// Top-level directory of the pillar, such as `foundation`
        pillar: String,
    },
    /// Score the mutation results of every pillar, for the weekly workflow
    MutantsScore {
        /// Directory that holds the downloaded results
        results_dir: PathBuf,
    },
    /// Install the `egregore` binary from this checkout
    Install {
        /// Directory whose `bin/` receives the binary [default: cargo's install root]
        #[arg(long)]
        root: Option<PathBuf>,
    },
    /// Turn on the git hooks and report missing development tools
    Setup,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match workspace_root().and_then(|root| dispatch(cli.command, &SystemRunner::new(root))) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            drop(writeln!(io::stderr().lock(), "{message}"));
            ExitCode::FAILURE
        }
    }
}

fn dispatch(command: Option<Command>, runner: &dyn Runner) -> Result<()> {
    let Some(command) = command else {
        return checks::run_checks(runner, &mut io::stderr());
    };
    match command {
        Command::Check(check) => check.run(runner),
        Command::Schemas => run(runner, &schemas_invocation()),
        Command::Mutants { base } => mutants::run_diff(runner, &base, step_summary().as_deref(), &mut io::stdout()),
        Command::MutantsPillar { pillar } => mutants::run_pillar(runner, &pillar),
        Command::MutantsScore { results_dir } => {
            mutants::score_weekly(runner, &absolute(&results_dir)?, step_summary().as_deref())
        }
        Command::Install { root } => {
            run(runner, &install_invocation(root.as_deref().map(absolute).transpose()?.as_deref()))
        }
        Command::Setup => setup::run_setup(runner, &mut io::stdout()),
    }
}

/// Returns the root of the checkout whose `cargo xtask` is running.
///
/// Cargo sets the variable at run time. `env!` would name the checkout that compiled the binary, which can be another
/// worktree when worktrees share a target directory.
fn workspace_root() -> Result<PathBuf> {
    let manifest_dir = env::var_os("CARGO_MANIFEST_DIR").ok_or("CARGO_MANIFEST_DIR is unset. Run `cargo xtask`.")?;
    Path::new(&manifest_dir)
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "CARGO_MANIFEST_DIR has no parent directory".to_owned())
}

/// Resolves `path` against the caller's directory, since every command runs from the workspace root.
fn absolute(path: &Path) -> Result<PathBuf> {
    std::path::absolute(path).map_err(|err| format!("cannot resolve {}: {err}", path.display()))
}

/// Returns the file GitHub Actions shows as the job summary, when a workflow runs this command.
fn step_summary() -> Option<PathBuf> {
    env::var_os("GITHUB_STEP_SUMMARY").filter(|path| !path.is_empty()).map(PathBuf::from)
}

fn schemas_invocation() -> Invocation {
    Invocation::new("cargo", ["run", "--locked", "--package", "egregore-config", "--example", "generate_schemas"])
        .args(["--", "."])
}

fn install_invocation(root: Option<&Path>) -> Invocation {
    let install = Invocation::new("cargo", ["install", "--locked", "--path", "apps/egregore"]);
    match root {
        Some(root) => install.arg("--root").arg(root),
        None => install,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use clap::{CommandFactory as _, Parser as _};

    use super::{Cli, dispatch, install_invocation};
    use crate::checks::Check;
    use crate::runner::fake::FakeRunner;

    #[test]
    fn help_describes_every_command_in_one_line() {
        // Setup
        let mut cli = Cli::command();

        // Execute
        cli.clone().debug_assert();
        cli.build();
        let abouts: Vec<(String, String)> = cli
            .get_subcommands()
            .map(|command| {
                (command.get_name().to_owned(), command.get_about().map(ToString::to_string).unwrap_or_default())
            })
            .collect();

        // Assert
        assert!(abouts.len() > Check::ALL.len(), "{abouts:?}");
        for (name, about) in &abouts {
            assert!(!about.is_empty() && !about.contains('\n'), "{name}: {about:?}");
        }
        for check in Check::ALL {
            assert!(abouts.iter().any(|(name, _)| name == check.name()), "{} in {abouts:?}", check.name());
        }
    }

    #[test]
    fn each_command_line_runs_its_own_command() {
        // Setup
        let expected = [
            ("schemas", "cargo run --locked --package egregore-config --example generate_schemas -- ."),
            ("clippy", "cargo clippy --workspace --all-targets --locked -- -D warnings"),
            ("install", "cargo install --locked --path apps/egregore"),
            ("install --root /opt/tools", "cargo install --locked --path apps/egregore --root /opt/tools"),
        ];

        for (line, command) in expected {
            // Execute
            let runner = FakeRunner::default();
            let cli = Cli::parse_from(std::iter::once("xtask").chain(line.split(' ')));
            dispatch(cli.command, &runner).expect("command passes");

            // Assert
            assert_eq!(runner.lines(), [command]);
        }
    }

    #[test]
    fn install_resolves_a_relative_root_against_the_callers_directory() {
        // Setup
        let runner = FakeRunner::default();
        let here = std::env::current_dir().expect("current directory");

        // Execute
        dispatch(Cli::parse_from(["xtask", "install", "--root", "tools"]).command, &runner).expect("install passes");

        // Assert
        assert_eq!(runner.lines(), [install_invocation(Some(&here.join("tools"))).to_string()]);
    }

    #[test]
    fn no_command_runs_every_check_and_reports_a_failure() {
        // Setup
        let runner = FakeRunner::default().answer("cargo fmt", 1, "");

        // Execute
        let outcome = dispatch(Cli::parse_from(["xtask"]).command, &runner);

        // Assert
        assert!(outcome.expect_err("fmt fails").contains("fmt"));
        assert_eq!(runner.lines().len(), Check::ALL.len());
    }

    #[test]
    fn the_workspace_root_holds_this_crate() {
        // Execute
        let root = super::workspace_root().expect("workspace root");

        // Assert
        assert!(root.join(Path::new("xtask/Cargo.toml")).is_file(), "{}", root.display());
    }
}
