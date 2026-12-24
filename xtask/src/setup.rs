//! `cargo xtask setup`: turns on the git hooks and reports missing development tools without installing any.

use std::io::Write;

use crate::runner::{Invocation, Result, Runner, report, run};

const HOOKS_DIR: &str = ".githooks";

/// A development tool, the command that shows it works, and how to install it.
struct Tool {
    name: &'static str,
    program: &'static str,
    args: &'static [&'static str],
    install: &'static str,
}

const TOOLS: [Tool; 7] = [
    Tool {
        name: "capnp",
        program: "capnp",
        args: &["--version"],
        install: "sudo apt-get install capnproto, sudo pacman -S capnproto, or brew install capnp",
    },
    Tool { name: "betterleaks", program: "betterleaks", args: &["--version"], install: "brew install betterleaks" },
    Tool {
        name: "cargo-mutants",
        program: "cargo",
        args: &["mutants", "--version"],
        install: "cargo install --locked cargo-mutants@27.1.0",
    },
    Tool {
        name: "cargo-nextest",
        program: "cargo",
        args: &["nextest", "--version"],
        install: "cargo install --locked cargo-nextest@0.9.151",
    },
    Tool {
        name: "cargo-fuzz",
        program: "cargo",
        args: &["fuzz", "--version"],
        install: "cargo install --locked cargo-fuzz@0.13.2",
    },
    Tool {
        name: "nightly toolchain",
        program: "cargo",
        args: &["+nightly", "--version"],
        install: "rustup toolchain install nightly --profile minimal",
    },
    Tool {
        name: "rust-analyzer",
        program: "rust-analyzer",
        args: &["--version"],
        install: "rustup component add rust-analyzer",
    },
];

/// Points `core.hooksPath` at `.githooks` and reports each tool on `out`. A missing tool is not a failure.
pub(crate) fn run_setup(runner: &dyn Runner, out: &mut dyn Write) -> Result<()> {
    set_hooks_path(runner)?;
    report(out, &format!("core.hooksPath is {HOOKS_DIR}"))?;
    for tool in &TOOLS {
        if works(runner, tool) {
            report(out, &format!("{} works", tool.name))?;
        } else {
            report(out, &format!("{} is missing. Install it with: {}", tool.name, tool.install))?;
        }
    }
    Ok(())
}

fn set_hooks_path(runner: &dyn Runner) -> Result<()> {
    let current = runner.capture(&Invocation::new("git", ["config", "core.hooksPath"]))?;
    // A sandboxed agent sees `.git/config` read-only, so write only when the setting differs.
    if current.stdout.trim() == HOOKS_DIR {
        return Ok(());
    }
    run(runner, &Invocation::new("git", ["config", "core.hooksPath", HOOKS_DIR]))
}

/// Runs the tool, because rustup puts a `rust-analyzer` on `PATH` that fails when the component is absent.
fn works(runner: &dyn Runner, tool: &Tool) -> bool {
    runner.capture(&Invocation::new(tool.program, []).args(tool.args)).is_ok_and(|captured| captured.code == 0)
}

#[cfg(test)]
mod tests {
    use super::run_setup;
    use crate::runner::fake::FakeRunner;

    const WRITE: &str = "git config core.hooksPath .githooks";
    const PROBES: [&str; 7] = [
        "capnp --version",
        "betterleaks --version",
        "cargo mutants --version",
        "cargo nextest --version",
        "cargo fuzz --version",
        "cargo +nightly --version",
        "rust-analyzer --version",
    ];

    fn setup(runner: &FakeRunner) -> String {
        let mut out = Vec::new();
        run_setup(runner, &mut out).expect("setup passes");
        String::from_utf8(out).expect("utf-8")
    }

    #[test]
    fn the_hooks_path_is_written_only_when_it_is_unset_or_different() {
        // Setup
        let unset = FakeRunner::default();
        let different = FakeRunner::default().answer("git config core.hooksPath", 0, ".husky\n");
        let already = FakeRunner::default().answer("git config core.hooksPath", 0, ".githooks\n");

        // Execute
        for runner in [&unset, &different, &already] {
            setup(runner);
        }

        // Assert
        assert!(unset.lines().contains(&WRITE.to_owned()));
        assert!(different.lines().contains(&WRITE.to_owned()));
        assert!(!already.lines().contains(&WRITE.to_owned()));
    }

    #[test]
    fn a_git_that_cannot_write_the_setting_fails() {
        // Setup
        let runner = FakeRunner::default().answer(WRITE, 4, "");

        // Execute
        let outcome = run_setup(&runner, &mut Vec::new());

        // Assert
        assert!(outcome.expect_err("git fails").contains("exited with 4"));
    }

    #[test]
    fn missing_and_broken_tools_are_reported_with_their_install_command_and_never_installed() {
        // Setup
        let runner = FakeRunner::default()
            .answer("git config core.hooksPath", 0, ".githooks\n")
            .missing("betterleaks")
            .answer("cargo fuzz", 101, "")
            .answer("cargo +nightly", 1, "")
            .answer("rust-analyzer", 1, "");

        // Execute
        let report = setup(&runner);

        // Assert
        let missing: Vec<&str> = report.lines().filter(|line| line.contains("is missing")).collect();
        assert_eq!(
            missing,
            [
                "betterleaks is missing. Install it with: brew install betterleaks",
                "cargo-fuzz is missing. Install it with: cargo install --locked cargo-fuzz@0.13.2",
                "nightly toolchain is missing. Install it with: rustup toolchain install nightly --profile minimal",
                "rust-analyzer is missing. Install it with: rustup component add rust-analyzer",
            ]
        );
        assert!(report.contains("capnp works"), "{report}");
        assert_eq!(runner.lines().get(1..), Some(PROBES.map(str::to_owned).as_slice()));
    }
}
