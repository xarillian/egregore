//! Embeds the commit the binary is built from, so `egregore --version` and `egregore update` can name it.

use std::io::{self, Write as _};
use std::process::Command;

fn main() -> io::Result<()> {
    let mut out = io::stdout().lock();
    // Rebuild when a commit or checkout moves `HEAD`, since the index changes with both.
    for file in ["HEAD", "index"] {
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
