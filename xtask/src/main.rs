#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! `cargo xtask`: the commands for developing egregore itself.

use std::env;
use std::ffi::OsString;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::builder::{PathBufValueParser, TypedValueParser};
use clap::{Parser, Subcommand, ValueEnum as _};

mod checks;
mod crate_boundaries;
mod mutants;
mod run_cap;
mod runner;
mod setup;
mod ui;

use checks::Check;
use mutants::{DiffRun, Floors, Workspace};
use run_cap::{Machine, Turn};
use runner::{Invocation, Result, Runner, SystemRunner, read, run};

/// Development commands for the egregore workspace.
#[derive(Debug, Parser)]
#[command(name = "xtask", bin_name = "cargo xtask")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run every check, past failures, and name the ones that failed
    Check,
    #[command(flatten)]
    Single(Check),
    /// Check, test, and regenerate parts of the window in `ui/`
    ///
    /// `check` leaves the window out, because its first build takes minutes.
    #[command(subcommand)]
    Ui(ui::Task),
    /// Regenerate the committed config schemas and the config reference in the wiki
    Schemas,
    /// Run and score the mutation tests for this branch's diff
    ///
    /// The diff runs from the merge base with `--base` to the working tree. It leaves out untracked files until `git
    /// add -N` lists them. `--base` is not fetched first. Outside CI, one run at a time may use up to a quarter of the
    /// machine's memory and half of its CPUs.
    Mutants {
        /// Ref the branch is compared with
        #[arg(long, default_value = "origin/main")]
        base: String,
        /// Workspace whose mutants run [default: each one in turn]
        #[arg(long)]
        workspace: Option<Workspace>,
        /// Part of the mutants to run without a score, such as `0/4`
        #[arg(long, requires = "workspace")]
        shard: Option<String>,
    },
    /// List the jobs that run the mutation tests of this branch's diff, for the pull request workflow
    MutantsPlan {
        /// Ref the branch is compared with
        #[arg(long, default_value = "origin/main")]
        base: String,
    },
    /// Run the mutation tests of one subsystem's packages, for the weekly workflow
    MutantsSubsystem {
        /// Name of the subsystem in `.cargo/mutants-policy.toml`, such as `foundation`
        subsystem: String,
        /// Part of the mutants to run, such as `0/8`
        #[arg(long)]
        shard: Option<String>,
    },
    /// Name the capped commands to run in place of `cargo mutants`, which is an alias for this one
    #[command(hide = true, disable_help_flag = true)]
    PlainMutants {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<OsString>,
    },
    /// Score the mutation results of several jobs together
    MutantsScore {
        /// Floors the score is held to
        #[arg(long, default_value = "weekly")]
        floors: Floors,
        /// Directory that holds the downloaded results
        #[arg(value_parser = absolute_path())]
        results_dir: PathBuf,
    },
    /// Fuzz one target until it fails or the time runs out
    ///
    /// Needs `cargo-fuzz` and the nightly toolchain, which `cargo xtask setup` checks for. An input that fails is
    /// saved under `fuzz/artifacts/`.
    Fuzz {
        /// Name of a target in `fuzz/fuzz_targets/`, such as `shell_command`
        target: String,
        /// Seconds to run for
        #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u32).range(1..))]
        seconds: u32,
    },
    /// Install `egregore` from this checkout, and `oneironautics` and `egregore-ui` when they are already installed
    Install {
        /// Directory whose `bin/` receives the binary [default: cargo's install root]
        #[arg(long, value_parser = absolute_path())]
        root: Option<PathBuf>,
    },
    /// Turn on the git hooks and report missing development tools
    Setup,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match workspace_root()
        .and_then(|root| dispatch(cli.command, &SystemRunner::new(root), &mut io::stdout(), &mut io::stderr()))
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            drop(writeln!(io::stderr().lock(), "{message}"));
            ExitCode::FAILURE
        }
    }
}

fn dispatch(
    command: Command,
    runner: &dyn Runner,
    stdout: &mut dyn io::Write,
    stderr: &mut dyn io::Write,
) -> Result<()> {
    match command {
        Command::Check => checks::run_checks(runner, stderr),
        Command::Single(check) => check.run(runner),
        Command::Ui(task) => task.run(runner),
        Command::Schemas => run(runner, &schemas_invocation()),
        Command::Mutants { base, workspace, shard } => {
            let machine = machine(env::var_os("GITHUB_ACTIONS"));
            let _turn = mutation_turn(machine, stderr)?;
            let summary = github_file(env::var_os("GITHUB_STEP_SUMMARY"));
            let workspaces = workspace.map_or_else(|| Workspace::value_variants().to_vec(), |one| vec![one]);
            workspaces.into_iter().try_for_each(|workspace| {
                let diff = DiffRun { workspace, base: &base, shard: shard.as_deref() };
                mutants::run_diff(runner, machine, &diff, summary.as_deref(), stdout)
            })
        }
        Command::MutantsPlan { base } => {
            mutants::plan_shards(runner, &base, github_file(env::var_os("GITHUB_OUTPUT")).as_deref())
        }
        Command::MutantsSubsystem { subsystem, shard } => {
            let machine = machine(env::var_os("GITHUB_ACTIONS"));
            let _turn = mutation_turn(machine, stderr)?;
            mutants::run_subsystem(runner, machine, &subsystem, shard.as_deref())
        }
        Command::PlainMutants { .. } => mutants::refuse_plain_mutants(),
        Command::MutantsScore { floors, results_dir } => {
            let summary = github_file(env::var_os("GITHUB_STEP_SUMMARY"));
            mutants::score(runner, floors, &results_dir, summary.as_deref())
        }
        Command::Fuzz { target, seconds } => run(runner, &fuzz_invocation(&target, seconds)),
        Command::Install { root } => install(runner, root.as_deref()),
        Command::Setup => setup::run_setup(runner, stdout),
    }
}

/// Returns the root of the checkout whose `cargo xtask` is running.
///
/// Cargo sets the variable at run time. `env!` would name the checkout that compiled the binary, which can be another
/// worktree when worktrees share a target directory.
fn workspace_root() -> Result<PathBuf> {
    let manifest_dir =
        env::var_os("CARGO_MANIFEST_DIR").ok_or("CARGO_MANIFEST_DIR is unset. Run this through `cargo xtask`.")?;
    Path::new(&manifest_dir)
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "CARGO_MANIFEST_DIR has no parent directory".to_owned())
}

/// Resolves a path argument against the caller's directory, since every command runs from the workspace root.
fn absolute_path() -> impl TypedValueParser<Value = PathBuf> {
    PathBufValueParser::new().try_map(std::path::absolute)
}

/// Returns the file that a variable of GitHub Actions names, such as `$GITHUB_STEP_SUMMARY` for the job summary.
fn github_file(variable: Option<OsString>) -> Option<PathBuf> {
    variable.filter(|path| !path.is_empty()).map(PathBuf::from)
}

/// Returns the machine that `$GITHUB_ACTIONS` describes. GitHub sets it to `true` on every runner.
fn machine(variable: Option<OsString>) -> Machine {
    if variable.is_some_and(|value| value == "true") { Machine::CiRunner } else { Machine::Shared }
}

/// Waits until no other mutation run is active on this machine. Returns `None` on a CI runner, which has only one job.
fn mutation_turn(machine: Machine, stderr: &mut dyn io::Write) -> Result<Option<Turn>> {
    if machine == Machine::CiRunner {
        return Ok(None);
    }
    let runtime_dir = env::var_os("XDG_RUNTIME_DIR").map_or_else(env::temp_dir, PathBuf::from);
    Turn::wait(&runtime_dir.join("egregore-mutants.lock"), stderr).map(Some)
}

fn schemas_invocation() -> Invocation {
    Invocation::new("cargo", ["run", "--locked", "--package", "egregore-config", "--example", "generate_schemas"])
        .args(["--", "."])
}

/// Stops an input that runs for ten seconds as a hang. libFuzzer waits twenty minutes by default.
fn fuzz_invocation(target: &str, seconds: u32) -> Invocation {
    Invocation::new("cargo", ["+nightly", "fuzz", "run", target, "--", "-timeout=10"])
        .arg(format!("-max_total_time={seconds}"))
}

/// The packages `install` updates but never adds, and the path of each.
const COMPANIONS: [(&str, &str); 2] = [("oneironautics", "oneironautics"), ("egregore-ui", "ui")];

/// Installs `egregore`, and each of [`COMPANIONS`] that cargo records as installed in the same root.
fn install(runner: &dyn Runner, root: Option<&Path>) -> Result<()> {
    // Cargo resolves its default root here the way `cargo install` does, from its environment and config.
    let installed = read(runner, &with_root(Invocation::new("cargo", ["install", "--list"]), root))?;
    run(runner, &install_invocation("crates/egregore", root))?;
    // A package line starts at the margin, and the binary names under it are indented.
    for (package, path) in COMPANIONS {
        if installed.lines().any(|line| line.starts_with(&format!("{package} v"))) {
            run(runner, &install_invocation(path, root))?;
        }
    }
    Ok(())
}

fn install_invocation(package: &str, root: Option<&Path>) -> Invocation {
    with_root(Invocation::new("cargo", ["install", "--locked", "--path", package]), root)
}

fn with_root(cargo: Invocation, root: Option<&Path>) -> Invocation {
    match root {
        Some(root) => cargo.arg("--root").arg(root),
        None => cargo,
    }
}

#[cfg(test)]
mod tests {
    use clap::error::ErrorKind;
    use clap::{CommandFactory as _, Parser as _, ValueEnum as _};

    use super::{Cli, dispatch, github_file, install_invocation, machine};
    use crate::checks::Check;
    use crate::run_cap::Machine;
    use crate::runner::Result;
    use crate::runner::fake::FakeRunner;

    fn xtask(args: &[&str], runner: &FakeRunner) -> Result<()> {
        let cli = Cli::parse_from(std::iter::once(&"xtask").chain(args));
        dispatch(cli.command, runner, &mut Vec::new(), &mut Vec::new())
    }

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
        assert!(abouts.len() > Check::value_variants().len(), "{abouts:?}");
        for (name, about) in &abouts {
            assert!(!about.is_empty() && !about.contains('\n'), "{name}: {about:?}");
        }
        for check in Check::value_variants() {
            assert!(abouts.iter().any(|(name, _)| name == check.name()), "{} in {abouts:?}", check.name());
        }
    }

    #[test]
    fn each_command_line_runs_its_own_command() {
        // Setup
        let expected = [
            ("schemas", "cargo run --locked --package egregore-config --example generate_schemas -- ."),
            ("clippy", "cargo clippy --workspace --all-targets --locked -- -D warnings"),
            (
                "ui api",
                "cargo test --manifest-path ui/Cargo.toml --locked --test api_lock update_api_baseline -- --ignored",
            ),
            ("ui notices", "bun run --cwd=ui scripts/notices.ts"),
        ];

        for (line, command) in expected {
            // Execute
            let runner = FakeRunner::default();
            xtask(&line.split(' ').collect::<Vec<_>>(), &runner).expect("command passes");

            // Assert
            assert_eq!(runner.lines(), [command]);
        }
    }

    #[test]
    fn ui_api_bless_records_the_declarations_only_when_the_version_check_passes() {
        // Setup
        let compatible = FakeRunner::default();
        let broken = FakeRunner::default().answer("bun run --cwd=ui scripts/api-version.ts", 1, "");
        let steps = [
            "cargo test --manifest-path ui/Cargo.toml --locked --test api_lock update_api_baseline -- --ignored",
            "bun install --cwd=ui --frozen-lockfile",
            "bun run --cwd=ui scripts/api-version.ts",
            "cargo test --manifest-path ui/Cargo.toml --locked --test api_lock bless_api_baseline -- --ignored",
        ];

        // Execute
        let passed = xtask(&["ui", "api", "--bless"], &compatible);
        let failed = xtask(&["ui", "api", "--bless"], &broken);

        // Assert
        assert_eq!(passed, Ok(()));
        assert!(failed.expect_err("the check fails").contains("exited with 1"));
        assert_eq!(compatible.lines(), steps);
        assert_eq!(broken.lines(), steps[..3]);
    }

    #[test]
    fn ui_check_tests_the_window_only_when_it_is_formatted() {
        // Setup
        let formatted = FakeRunner::default();
        let unformatted = FakeRunner::default().answer("cargo fmt", 1, "");

        // Execute
        let passed = xtask(&["ui", "check"], &formatted);
        let failed = xtask(&["ui", "check"], &unformatted);

        // Assert
        assert_eq!(passed, Ok(()));
        assert!(failed.expect_err("fmt fails").contains("exited with 1"));
        assert_eq!(unformatted.lines().len(), 1);
        assert_eq!(
            formatted.lines(),
            [
                "cargo fmt --manifest-path ui/Cargo.toml -p egregore-ui -p herdr-shell -p terminal -- --check",
                "cargo test --manifest-path ui/Cargo.toml --workspace --locked",
            ]
        );
    }

    #[test]
    fn install_builds_a_companion_only_when_cargo_lists_it_in_the_root() {
        // Setup
        let egregore_only = "egregore v0.1.0 (/src/crates/egregore):\n    egregore\n";
        let both = "egregore v0.1.0 (/src/crates/egregore):\n    egregore\noneironautics v0.1.0 (/src/oneironautics):\n    \
                    oneironautics\n";
        let cases = [
            ("install", egregore_only, vec!["cargo install --list", "cargo install --locked --path crates/egregore"]),
            (
                "install",
                both,
                vec![
                    "cargo install --list",
                    "cargo install --locked --path crates/egregore",
                    "cargo install --locked --path oneironautics",
                ],
            ),
            (
                "install",
                "egregore v0.1.0:\n    egregore\negregore-ui v0.1.21 (/src/ui):\n    egregore-ui\n",
                vec![
                    "cargo install --list",
                    "cargo install --locked --path crates/egregore",
                    "cargo install --locked --path ui",
                ],
            ),
            (
                "install --root /opt/tools",
                egregore_only,
                vec![
                    "cargo install --list --root /opt/tools",
                    "cargo install --locked --path crates/egregore --root /opt/tools",
                ],
            ),
            (
                "install --root /opt/tools",
                both,
                vec![
                    "cargo install --list --root /opt/tools",
                    "cargo install --locked --path crates/egregore --root /opt/tools",
                    "cargo install --locked --path oneironautics --root /opt/tools",
                ],
            ),
        ];

        for (line, listed, commands) in cases {
            let runner = FakeRunner::default().answer("cargo install --list", 0, listed);

            // Execute
            xtask(&line.split(' ').collect::<Vec<_>>(), &runner).expect("install passes");

            // Assert
            assert_eq!(runner.lines(), commands);
        }
    }

    #[test]
    fn install_stops_when_egregore_does_not_build() {
        // Setup
        let runner = FakeRunner::default()
            .answer("cargo install --list", 0, "oneironautics v0.1.0:\n    oneironautics\n")
            .answer("cargo install --locked --path crates/egregore", 101, "");

        // Execute
        let failed = xtask(&["install"], &runner).expect_err("build fails");

        // Assert
        assert!(failed.contains("crates/egregore"), "{failed}");
        assert_eq!(runner.lines().len(), 2);
    }

    #[test]
    fn install_resolves_a_relative_root_against_the_callers_directory() {
        // Setup
        let runner = FakeRunner::default();
        let here = std::env::current_dir().expect("current directory");

        // Execute
        xtask(&["install", "--root", "tools"], &runner).expect("install passes");

        // Assert
        let root = here.join("tools");
        assert_eq!(runner.lines()[1], install_invocation("crates/egregore", Some(&root)).to_string());
    }

    #[test]
    fn fuzz_runs_one_target_on_nightly_for_the_time_given_and_fails_when_it_finds_an_input() {
        // Setup
        let runner = FakeRunner::default().answer("cargo +nightly fuzz run diff", 77, "");

        // Execute
        let passed = xtask(&["fuzz", "shell_command", "--seconds", "300"], &runner);
        let failed = xtask(&["fuzz", "diff"], &runner);

        // Assert
        assert_eq!(passed, Ok(()));
        assert!(failed.expect_err("diff fails").contains("exited with 77"));
        assert_eq!(
            runner.lines(),
            [
                "cargo +nightly fuzz run shell_command -- -timeout=10 -max_total_time=300",
                "cargo +nightly fuzz run diff -- -timeout=10 -max_total_time=60",
            ]
        );
    }

    #[test]
    fn check_runs_every_check_and_reports_a_failure() {
        // Setup
        let runner = FakeRunner::default().answer("cargo fmt", 1, "");

        // Execute
        let outcome = xtask(&["check"], &runner);

        // Assert
        assert!(outcome.expect_err("fmt fails").contains("fmt"));
        // Crate boundaries runs one `cargo metadata` for each Cargo workspace.
        assert_eq!(runner.lines().len(), Check::value_variants().len() + 1);
    }

    #[test]
    fn no_command_prints_the_help_and_exits_non_zero() {
        // Setup
        let line = ["xtask"];

        // Execute
        let refused = Cli::try_parse_from(line).expect_err("a command is required");

        // Assert
        assert_eq!(refused.kind(), ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand);
        assert_ne!(refused.exit_code(), 0);
        let help = refused.to_string();
        assert!(help.contains("check") && help.contains("crate-boundaries"), "{help}");
    }

    #[test]
    fn plain_cargo_mutants_runs_nothing_and_names_the_capped_commands_whatever_its_arguments() {
        for line in ["plain-mutants", "plain-mutants --help", "plain-mutants --jobs 2 -f src/shell.rs -- --lib"] {
            // Setup
            let runner = FakeRunner::default();

            // Execute
            let refused = xtask(&line.split(' ').collect::<Vec<_>>(), &runner).expect_err("refused");

            // Assert
            assert!(refused.contains("cargo xtask mutants") && refused.contains("mutants-subsystem"), "{refused}");
            assert!(runner.lines().is_empty(), "{line}");
        }
    }

    #[test]
    fn only_github_actions_runs_mutants_without_a_cap() {
        // Setup
        let variables = [None, Some("".into()), Some("false".into()), Some("true".into())];

        // Execute
        let machines = variables.map(machine);

        // Assert
        assert_eq!(machines, [Machine::Shared, Machine::Shared, Machine::Shared, Machine::CiRunner]);
    }

    #[test]
    fn a_file_of_github_actions_needs_a_variable_that_is_set_and_not_empty() {
        // Setup
        let variables = [None, Some("".into()), Some("/summary.md".into())];

        // Execute
        let files = variables.map(github_file);

        // Assert
        assert_eq!(files, [None, None, Some("/summary.md".into())]);
    }

    #[test]
    fn the_workspace_root_holds_this_crate() {
        // Execute
        let root = super::workspace_root().expect("workspace root");

        // Assert
        assert!(root.join("xtask/Cargo.toml").is_file(), "{}", root.display());
    }
}
