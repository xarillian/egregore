//! Names the commit a binary is built from, so `egregore`, `oneironautics`, and `egregore-ui` can print it in
//! `--version` and `egregore update` can compare it with the head of `main`.

#![cfg_attr(not(test), deny(unused_crate_dependencies))]

use std::io::{self, Write};
use std::path::Path;
use std::process::Command;

/// Sets `EGREGORE_COMMIT` for the package whose build script calls this, to `unknown` outside a git checkout.
///
/// # Errors
///
/// Returns the error from writing to stdout, where cargo reads it.
pub fn embed() -> io::Result<()> {
    write_directives(Path::new("."), &mut io::stdout().lock())
}

fn write_directives(checkout: &Path, out: &mut dyn Write) -> io::Result<()> {
    // Rebuild when a checkout moves `HEAD` or a commit moves the branch it names. A commit leaves `HEAD` alone, and
    // the index too when a pre-commit hook has already built from it.
    let branch = git(checkout, &["symbolic-ref", "-q", "HEAD"]);
    for file in ["HEAD", "index"].into_iter().chain(branch.as_deref()) {
        if let Some(path) = git(checkout, &["rev-parse", "--git-path", file]) {
            writeln!(out, "cargo:rerun-if-changed={path}")?;
        }
    }
    let commit = git(checkout, &["rev-parse", "HEAD"]).unwrap_or_else(|| "unknown".to_owned());
    writeln!(out, "cargo:rustc-env=EGREGORE_COMMIT={commit}")
}

/// Returns git's trimmed stdout, or `None` when `checkout` is not a git checkout or git is missing.
fn git(checkout: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).current_dir(checkout).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use egregore_test_support::checkout_commit;

    use super::write_directives;

    fn scratch(name: &str) -> io::Result<PathBuf> {
        let dir = std::env::temp_dir().join(format!("egregore-build-commit-{name}-{}", std::process::id()));
        if dir.exists() {
            fs::remove_dir_all(&dir)?;
        }
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    fn directives(checkout: &Path) -> io::Result<String> {
        let mut out = Vec::new();
        write_directives(checkout, &mut out)?;
        String::from_utf8(out).map_err(io::Error::other)
    }

    #[test]
    fn a_build_names_its_commit_and_runs_again_when_the_branch_moves() {
        let checkout = scratch("checkout").expect("scratch directory");
        for args in [
            &["init", "--quiet", "--initial-branch=trunk"][..],
            &["-c", "user.name=t", "-c", "user.email=t@localhost", "commit", "--quiet", "--allow-empty", "-m", "start"],
        ] {
            assert!(Command::new("git").args(args).current_dir(&checkout).status().expect("git runs").success());
        }
        let commit = checkout_commit(&checkout).expect("commit");

        let directives = directives(&checkout).expect("directives");

        assert_eq!(
            directives,
            format!(
                "cargo:rerun-if-changed=.git/HEAD\n\
                 cargo:rerun-if-changed=.git/index\n\
                 cargo:rerun-if-changed=.git/refs/heads/trunk\n\
                 cargo:rustc-env=EGREGORE_COMMIT={commit}\n"
            )
        );
    }

    #[test]
    fn a_build_outside_a_checkout_does_not_know_its_commit() {
        let dir = scratch("outside").expect("scratch directory");

        let directives = directives(&dir).expect("directives");

        assert_eq!(directives, "cargo:rustc-env=EGREGORE_COMMIT=unknown\n");
    }
}
