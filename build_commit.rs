//! Embeds the commit a binary is built from, so `egregore` and `oneironautics` can name it in `--version` and
//! `egregore update` can compare it with the head of `main`.

use std::io::{self, Write as _};
use std::process::Command;

pub(crate) fn main() -> io::Result<()> {
    let mut out = io::stdout().lock();
    // Rebuild when a checkout moves `HEAD` or a commit moves the branch it names. A commit leaves `HEAD` alone, and
    // the index too when a pre-commit hook has already built from it.
    let branch = git(&["symbolic-ref", "-q", "HEAD"]);
    for file in ["HEAD", "index"].into_iter().chain(branch.as_deref()) {
        if let Some(path) = git(&["rev-parse", "--git-path", file]) {
            writeln!(out, "cargo:rerun-if-changed={path}")?;
        }
    }
    let commit = git(&["rev-parse", "HEAD"]).unwrap_or_else(|| "unknown".to_owned());
    writeln!(out, "cargo:rustc-env=EGREGORE_COMMIT={commit}")
}

/// Returns git's trimmed stdout, or `None` when the source is not a git checkout or git is missing.
fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}
