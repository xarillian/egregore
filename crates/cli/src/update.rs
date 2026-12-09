//! `egregore update` replaces the running binary with a build of the head of `main`.

use std::env;
use std::io::{self, Write as _};
use std::path::Path;
use std::process::{Command, ExitCode, ExitStatus};

use egregore_domain::error::{Error, Result};

const REPOSITORY: &str = "https://github.com/xarillian/egregore";
const MAIN: &str = "refs/heads/main";

/// Names the commit this binary was built from, or `unknown` when its source was not a git checkout.
const BUILD_COMMIT: &str = env!("EGREGORE_COMMIT");

/// Builds the head of `main` and installs it over the running binary, unless the binary already is that commit.
///
/// Names builds by commit. The installed binary reports its own commit, which confirms what the build produced.
pub(crate) fn handle_update() -> Result<ExitCode> {
    let binary = env::current_exe()?;
    let root = install_root(&binary)?;
    let head = head_of_main()?;
    let mut out = io::stdout().lock();
    if head == BUILD_COMMIT {
        writeln!(out, "egregore {BUILD_COMMIT} is already at the head of main; nothing to build.")?;
        return Ok(ExitCode::SUCCESS);
    }
    writeln!(out, "Updating egregore from {BUILD_COMMIT} to {head}.")?;
    if !install(root, &head)?.success() {
        writeln!(io::stderr().lock(), "Build failed; {} is still {BUILD_COMMIT}.", binary.display())?;
        return Ok(ExitCode::FAILURE);
    }
    writeln!(out, "Replaced {BUILD_COMMIT} with {} at {}.", installed_commit(&binary)?, binary.display())?;
    Ok(ExitCode::SUCCESS)
}

/// Returns the `cargo install --root` that writes over `binary`, because cargo installs into `<root>/bin`.
fn install_root(binary: &Path) -> Result<&Path> {
    binary.parent().filter(|dir| dir.file_name().is_some_and(|name| name == "bin")).and_then(Path::parent).ok_or_else(
        || {
            Error::Validation(format!(
                "{} is not in a `bin` directory, so `cargo install` cannot replace it",
                binary.display()
            ))
        },
    )
}

/// Returns the commit that `binary` reports in `egregore 0.1.0 (<commit>)`.
fn installed_commit(binary: &Path) -> Result<String> {
    let output = Command::new(binary).arg("--version").output()?;
    let reported = String::from_utf8_lossy(&output.stdout);
    reported
        .trim()
        .strip_suffix(')')
        .and_then(|rest| rest.rsplit_once(" ("))
        .map(|(_, commit)| commit.to_owned())
        .ok_or_else(|| Error::Validation(format!("{} did not report a commit: {}", binary.display(), reported.trim())))
}

/// Asks the remote for the commit at the head of `main` without cloning.
fn head_of_main() -> Result<String> {
    let output = Command::new("git").args(["ls-remote", REPOSITORY, MAIN]).output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Git(format!("git ls-remote {REPOSITORY} failed: {}", stderr.trim())));
    }
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .next()
        .map(str::to_owned)
        .ok_or_else(|| Error::Git(format!("{REPOSITORY} has no `main` branch")))
}

/// Runs `cargo install` for `commit` with its output on this terminal.
///
/// Pinning `--rev` installs the commit already announced even if `main` moves during the build. `--force` lets the
/// install replace a binary cargo recorded from another source, such as a `--path` install. Cargo copies the binary into
/// place only after the build succeeds, so a failed build leaves the installed one untouched.
fn install(root: &Path, commit: &str) -> Result<ExitStatus> {
    let status = Command::new("cargo")
        .args(["install", "--locked", "--force", "--git", REPOSITORY, "--rev", commit, "--root"])
        .arg(root)
        .arg("egregore")
        .status()?;
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_root_is_the_parent_of_bin() {
        let root = install_root(Path::new("/home/a/.local/bin/egregore")).expect("root");

        assert_eq!(root, Path::new("/home/a/.local"));
    }

    #[test]
    fn binary_outside_bin_has_no_install_root() {
        let err = install_root(Path::new("/home/a/target/debug/egregore")).expect_err("not in bin");

        assert!(err.to_string().contains("is not in a `bin` directory"), "{err}");
    }
}
