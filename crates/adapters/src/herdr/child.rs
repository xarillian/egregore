//! Runs the daemon as a visible terminal under the demiurge, and attaches the maintainer's terminal to one.

use std::path::Path;
use std::process::{Command, ExitStatus};

use egregore_domain::error::{Error, Result};

use super::{HerdrAdapter, HerdrPlace, SPACE_LABEL, TAB_LABEL};

/// Label value marking the daemon terminal that `egregore` starts under the demiurge.
const DAEMON_ROLE: &str = "daemon";

/// A program to run as a terminal named `name` under the terminal `parent`.
#[derive(Debug, Clone, Copy)]
pub struct ChildSpec<'a> {
    pub name: &'a str,
    pub parent: &'a str,
    pub cwd: &'a Path,
    pub argv: &'a [String],
}

impl HerdrAdapter {
    /// Starts `spec.argv` in a terminal that ends with its parent. The child joins the Herdr space of the terminal
    /// the maintainer started from, and `--no-notify` keeps its exit from typing notes into the parent's prompt.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when `hc run` fails, or [`Error::Io`] when `hc` cannot start.
    pub fn start_child(&self, spec: &ChildSpec<'_>) -> Result<()> {
        let mut cmd = Command::new(&self.hc_bin);
        cmd.args(["run", "--bg", "--no-notify", "--parent", spec.parent, "--name", spec.name]);
        cmd.arg("--cwd").arg(spec.cwd);
        cmd.args(["--label", &format!("{}={DAEMON_ROLE}", egregore_domain::demiurge::DEMIURGE_ROLE_LABEL)]);
        if let Some(space) = self.resolve_herdr_space() {
            let place = HerdrPlace::new(space, spec.name)?;
            cmd.args(["--label", &format!("{SPACE_LABEL}={}", place.space)]);
            cmd.args(["--label", &format!("{TAB_LABEL}={}", place.tab)]);
        }
        cmd.arg("--").args(spec.argv);

        let output = cmd.output()?;
        if output.status.success() {
            return Ok(());
        }
        let combined =
            format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        Err(Error::Config(format!("`hc run` failed for {}: {}", spec.name, combined.trim())))
    }

    /// Puts the maintainer's terminal on terminal `name` and waits until they detach.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when `hc` cannot start.
    pub fn attach(&self, name: &str) -> Result<ExitStatus> {
        Ok(Command::new(&self.hc_bin).args(["attach", name]).status()?)
    }
}
