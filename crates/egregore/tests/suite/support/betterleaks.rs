//! A stand-in for `betterleaks` that finds one marker, in a home of its own.

use std::env;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::{Command, Output};

use super::{gh_on_path, write_stand_in};
use crate::isolated;

/// A credential that only the stand-in `betterleaks` finds.
pub(crate) const MARKER: &str = "ghs_FAKEFAKEFAKEFAKE";

/// Finds a GitHub App token in any text holding `MARKER`, as betterleaks does for a real one.
const FAKE_BETTERLEAKS: &str = "if [ \"$1\" = version ]; then echo 1.10.1; exit 0; fi
if grep -q ghs_FAKE; then
  echo '[{\"StartLine\":1,\"EndLine\":1,\"Match\":\"m\",\"Secret\":\"s\",\"RuleID\":\"github-app-token\"}]'
else
  echo '[]'
fi
";

/// A home and a `PATH` unique to one test, removed on drop.
pub(crate) struct Scratch {
    pub(crate) path: PathBuf,
}

impl Scratch {
    pub(crate) fn new(name: &str) -> io::Result<Self> {
        let path = env::temp_dir().join(format!("egregore-cli-secrets-{name}-{}", std::process::id()));
        if path.exists() {
            fs::remove_dir_all(&path)?;
        }
        // A `gh` that fails, so a guard that lets a command through still reaches no real forge.
        gh_on_path(&path.join("bin"), "exit 99")?;
        Ok(Self { path })
    }

    pub(crate) fn with_betterleaks(name: &str) -> io::Result<Self> {
        let scratch = Self::new(name)?;
        write_stand_in(&scratch.path.join("bin/betterleaks"), FAKE_BETTERLEAKS)?;
        Ok(scratch)
    }

    pub(crate) fn egregore(&self, args: &[&str]) -> io::Result<Output> {
        self.command(args).output()
    }

    /// Returns egregore with only this scratch's `bin` and the system directories on `PATH`.
    pub(crate) fn command(&self, args: &[&str]) -> Command {
        let mut command = isolated::egregore(&self.path);
        command
            .current_dir(&self.path)
            .args(args)
            .env("PATH", format!("{}:/usr/bin:/bin", self.path.join("bin").display()));
        command
    }

    pub(crate) fn hook(&self, harness: &str, payload: &str) -> io::Result<Output> {
        self.egregore(&["hook", harness, "secrets", payload])
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.path));
    }
}
