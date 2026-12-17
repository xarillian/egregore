//! Labels the terminal the daemon runs in, shows a terminal beside another, and attaches the maintainer's terminal to
//! one.

use std::path::Path;
use std::process::{Command, ExitStatus};
use std::thread;
use std::time::Instant;

use egregore_domain::demiurge::{DAEMON_ROLE_VALUE, DEMIURGE_ROLE_LABEL};
use egregore_domain::error::{Error, Result};

use super::HerdrAdapter;

/// A program to run as a terminal named `name`, with no parent and no pane.
#[derive(Debug, Clone, Copy)]
pub struct ChildSpec<'a> {
    pub name: &'a str,
    pub cwd: &'a Path,
    pub argv: &'a [String],
}

/// The side of a pane that a terminal shown beside it takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Right,
    Below,
}

impl Side {
    /// Returns the side for a pane `cols` by `rows` cells: the right of a pane wider than it is tall, and below
    /// one taller than it is wide. A cell is about twice as tall as it is wide.
    pub(crate) fn of_pane(cols: u16, rows: u16) -> Self {
        if u32::from(cols) >= 2 * u32::from(rows) { Self::Right } else { Self::Below }
    }

    const fn place(self) -> &'static str {
        match self {
            Self::Right => "right",
            Self::Below => "down",
        }
    }
}

impl HerdrAdapter {
    /// Starts `spec.argv` in a terminal of its own, for the maintainer to attach to.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when `hc run` fails, or [`Error::Io`] when `hc` cannot start.
    pub fn start_detached(&self, spec: &ChildSpec<'_>) -> Result<()> {
        let mut cmd = Command::new(&self.hc_bin);
        cmd.args(["run", "--bg", "--no-parent", "--name", spec.name]);
        cmd.arg("--cwd").arg(spec.cwd).arg("--").args(spec.argv);
        let output = cmd.output()?;
        if output.status.success() {
            return Ok(());
        }
        let combined =
            format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        Err(Error::Config(format!("`hc run` failed for {}: {}", spec.name, combined.trim())))
    }

    /// Labels terminal `address` as the one the daemon runs in, or clears that label for [`DaemonLabel::Clear`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when `hc label` fails, or [`Error::Io`] when `hc` cannot start.
    pub fn label_daemon(&self, address: &str, label: DaemonLabel) -> Result<()> {
        let value = match label {
            DaemonLabel::Set => DAEMON_ROLE_VALUE,
            DaemonLabel::Clear => "",
        };
        let output =
            Command::new(&self.hc_bin).args(["label", address, &format!("{DEMIURGE_ROLE_LABEL}={value}")]).output()?;
        if output.status.success() {
            return Ok(());
        }
        Err(Error::Config(format!("`hc label {address}` failed: {}", String::from_utf8_lossy(&output.stderr).trim())))
    }

    /// Shows terminal `address`, which has no pane, in a new pane beside the one showing terminal `anchor`: to its
    /// right when that pane is wider than it is tall, and below it otherwise.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when `anchor` is unknown, or the Herdr window does not answer or refuses.
    pub fn show_beside(&self, address: &str, anchor: &str) -> Result<()> {
        let pane = self.get_terminal_detail(anchor).ok_or_else(|| Error::Config(format!("no terminal {anchor}")))?;
        let side = Side::of_pane(pane.cols.unwrap_or(0), pane.rows.unwrap_or(0));
        // The window learns of a new terminal a moment after herdr-core starts it, and refuses to keep it until then.
        let deadline = Instant::now() + self.start_timeout;
        loop {
            self.app.focus_terminal(anchor)?;
            match self.app.keep_terminal(address, side.place()) {
                Ok(()) => return Ok(()),
                Err(err) if Instant::now() >= deadline => return Err(err),
                Err(_not_yet) => thread::sleep(self.poll_interval),
            }
        }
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

/// Whether [`HerdrAdapter::label_daemon`] sets the daemon's label or clears it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DaemonLabel {
    Set,
    Clear,
}

#[cfg(test)]
mod tests {
    use super::Side;

    #[test]
    fn a_wide_pane_takes_its_neighbour_on_the_right_and_a_tall_one_below() {
        // Setup
        let (landscape, portrait, square_pixels) = ((286, 38), (56, 73), (100, 50));

        // Execute
        let sides = [landscape, portrait, square_pixels].map(|(cols, rows)| Side::of_pane(cols, rows));

        // Assert
        assert_eq!(sides, [Side::Right, Side::Below, Side::Right]);
    }
}
