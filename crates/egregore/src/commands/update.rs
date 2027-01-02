//! `egregore update` installs `egregore`, its window, and `oneironautics` from the head of `main`.

use std::env;
use std::ffi::OsString;
use std::fmt;
use std::io::{self, Write as _};
use std::iter;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus};

use egregore_factory_rules::error::{Error, Result};

use super::scratch::Scratch;

pub(crate) const REPOSITORY: &str = "https://github.com/xarillian/egregore";
const MAIN: &str = "refs/heads/main";
const EGREGORE: &str = "egregore";
/// The binaries that belong to `egregore` and are installed beside it.
const COMPANIONS: [&str; 2] = ["oneironautics", "egregore-ui"];

/// Names the commit this binary was built from, or `unknown` when its source was not a git checkout.
const BUILD_COMMIT: &str = env!("EGREGORE_COMMIT");

/// A package of this repository, and the commit its installed binary was built from, when it names one.
struct Package {
    name: &'static str,
    commit: InstalledCommit,
}

/// The commit an installed binary was built from.
#[derive(Debug, PartialEq, Eq)]
enum InstalledCommit {
    Named(String),
    /// The binary cannot run or names none, as a build from before `oneironautics` recorded its commit does.
    Unknown,
    NotInstalled,
}

impl fmt::Display for InstalledCommit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Named(commit) => commit,
            Self::Unknown => "unknown",
            Self::NotInstalled => "not installed",
        })
    }
}

/// Builds the head of `main` and installs `egregore` and [`COMPANIONS`] where they are not already that commit. Every build
/// finishes before the first install, so a failed build changes no installed binary.
pub(crate) fn handle_update() -> Result<ExitCode> {
    let binary = env::current_exe()?;
    let root = install_root(&binary)?;
    let head = head_of_main()?;
    let mut out = io::stdout().lock();
    let outdated = outdated_packages(&mut out, &binary, &head)?;
    if outdated.is_empty() {
        writeln!(out, "Nothing to build.")?;
        return Ok(ExitCode::SUCCESS);
    }

    let scratch = BuildDir::create()?;
    let staging = scratch.staging();
    for Package { name, .. } in &outdated {
        if !install(name, &head, &staging, &scratch)?.success() {
            writeln!(io::stderr().lock(), "Could not build {name}; no installed binary changed.")?;
            return Ok(ExitCode::FAILURE);
        }
    }
    // Cargo finds each package already built in the scratch target directory, so these calls only install.
    for Package { name, .. } in &outdated {
        if !install(name, &head, root, &scratch)?.success() {
            writeln!(io::stderr().lock(), "Could not install {name}; run `egregore update` again to finish.")?;
            return Ok(ExitCode::FAILURE);
        }
        let path = binary.with_file_name(name);
        writeln!(out, "Installed {name} {head} at {}.", path.display())?;
    }
    Ok(ExitCode::SUCCESS)
}

/// Returns the packages whose commit is not `head`, and says on `out` where each package stands.
fn outdated_packages(out: &mut impl io::Write, binary: &Path, head: &str) -> Result<Vec<Package>> {
    let mut outdated = Vec::new();
    for package in packages(binary) {
        let name = package.name;
        if package.commit == InstalledCommit::Named(head.to_owned()) {
            writeln!(out, "{name} {head} is already at the head of main.")?;
        } else {
            writeln!(out, "Updating {name} from {} to {head}.", package.commit)?;
            outdated.push(package);
        }
    }
    Ok(outdated)
}

/// Returns `egregore`, whose binary is `binary`, and each of [`COMPANIONS`].
fn packages(binary: &Path) -> Vec<Package> {
    let own = Package { name: EGREGORE, commit: InstalledCommit::Named(BUILD_COMMIT.to_owned()) };
    let companions =
        COMPANIONS.into_iter().map(|name| Package { name, commit: installed_commit(&binary.with_file_name(name)) });
    iter::once(own).chain(companions).collect()
}

/// Returns the commit that `binary --version` names.
fn installed_commit(binary: &Path) -> InstalledCommit {
    if !binary.is_file() {
        return InstalledCommit::NotInstalled;
    }
    match Command::new(binary).arg("--version").output() {
        Ok(output) if output.status.success() => version_commit(&String::from_utf8_lossy(&output.stdout))
            .map_or(InstalledCommit::Unknown, |commit| InstalledCommit::Named(commit.to_owned())),
        Ok(_) | Err(_) => InstalledCommit::Unknown,
    }
}

/// Returns the commit in the closing parentheses of a `--version` line.
fn version_commit(version: &str) -> Option<&str> {
    version.trim().strip_suffix(')')?.rsplit_once(" (").map(|(_, commit)| commit)
}

pub(crate) fn install_root(binary: &Path) -> Result<&Path> {
    binary.parent().filter(|dir| dir.file_name().is_some_and(|name| name == "bin")).and_then(Path::parent).ok_or_else(
        || {
            Error::Validation(format!(
                "{} is not in a `bin` directory, so `cargo install` cannot replace it",
                binary.display()
            ))
        },
    )
}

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

/// Installs `package` at `commit` into `root/bin`, building in `scratch`.
fn install(package: &str, commit: &str, root: &Path, scratch: &BuildDir) -> Result<ExitStatus> {
    let status = Command::new("cargo")
        .args(["install", "--locked", "--force", "--git", REPOSITORY, "--rev", commit, "--root"])
        .arg(root)
        .arg("--target-dir")
        .arg(scratch.target())
        .arg(package)
        .env("PATH", scratch.search_path()?)
        .status()?;
    Ok(status)
}

/// The directory one update builds in, removed on drop.
struct BuildDir(Scratch);

impl BuildDir {
    fn create() -> Result<Self> {
        Ok(Self(Scratch::create("update")?))
    }

    /// Returns the install root that only proves each package builds.
    fn staging(&self) -> PathBuf {
        self.0.path().join("root")
    }

    fn target(&self) -> PathBuf {
        self.0.path().join("target")
    }

    /// Returns `PATH` led by the staging `bin`, so cargo does not tell the user to add a directory that the update
    /// removes. Every `cargo` call gets it, because a changed `PATH` could make the second pass build again.
    fn search_path(&self) -> Result<OsString> {
        let inherited = env::var_os("PATH");
        let rest = inherited.iter().flat_map(env::split_paths);
        env::join_paths(iter::once(self.staging().join("bin")).chain(rest))
            .map_err(|err| Error::Validation(format!("cannot add {} to PATH: {err}", self.0.path().display())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_root_is_the_parent_of_bin() {
        // Execute
        let root = install_root(Path::new("/home/a/.local/bin/egregore")).expect("root");

        // Assert
        assert_eq!(root, Path::new("/home/a/.local"));
    }

    #[test]
    fn binary_outside_bin_has_no_install_root() {
        // Execute
        let err = install_root(Path::new("/home/a/target/debug/egregore")).expect_err("not in bin");

        // Assert
        assert!(err.to_string().contains("is not in a `bin` directory"), "{err}");
    }

    #[test]
    fn version_commit_is_the_text_in_the_closing_parentheses() {
        // Setup
        let versions = ["oneironautics 0.1.0 (abc123)\n", "oneironautics 0.1.0\n", "", "oneironautics)"];

        // Execute
        let commits = versions.map(version_commit);

        // Assert
        assert_eq!(commits, [Some("abc123"), None, None, None]);
    }
}
