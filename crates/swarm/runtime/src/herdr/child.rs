//! Labels the terminal the daemon runs in, shows a terminal beside another, and attaches the maintainer's terminal to
//! one.

use std::path::Path;
use std::process::{Command, ExitStatus};
use std::thread;
use std::time::Instant;

use egregore_config::aeon::{AEON_ROLE_LABEL, DAEMON_ROLE_VALUE};
use egregore_contracts::error::{Error, Result};

use super::{HerdrAdapter, combined_output, hc_run_failed};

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
        let output = self.hc_run(spec.name, spec.cwd).arg("--").args(spec.argv).output()?;
        if output.status.success() {
            return Ok(());
        }
        Err(hc_run_failed(spec.name, &combined_output(&output)))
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
            Command::new(&self.hc_bin).args(["label", address, &format!("{AEON_ROLE_LABEL}={value}")]).output()?;
        if output.status.success() {
            return Ok(());
        }
        Err(Error::Config(format!("`hc label {address}` failed: {}", String::from_utf8_lossy(&output.stderr).trim())))
    }

    /// Shows terminal `address`, which has no pane, in a new pane beside the one showing terminal `anchor`: to its
    /// right when that pane is wider than it is tall, and below it otherwise. egregore's window keeps the tab it shows.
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
            // Fail at once when no pane shows the anchor, which no retry changes.
            self.app.focus_in_tab(anchor)?;
            match self.app.keep_beside(address, anchor, side.place()) {
                Ok(()) => return Ok(()),
                Err(err) if Instant::now() >= deadline => return Err(err),
                Err(_not_yet) => thread::sleep(self.poll_interval),
            }
        }
    }

    /// Makes the pane showing terminal `address` the focused one of its tab. egregore's window keeps the tab it shows.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when the Herdr window does not answer, or no pane shows the terminal.
    pub fn focus_in_tab(&self, address: &str) -> Result<()> {
        self.app.focus_in_tab(address)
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
    use std::fs;
    use std::time::Duration;

    use egregore_test_support::write_executable;

    use super::{HerdrAdapter, Side};
    use crate::herdr::app::HerdrApp;

    /// Returns the calls that the desktop program named `program` gets when the aeon `t2` is shown beside the
    /// interface `t1` and the interface is then focused.
    fn calls_showing_the_aeon(program: &str) -> Vec<String> {
        let dir = std::env::temp_dir().join(format!("egregore-beside-{program}-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("scratch dir");
        let (hc, app, calls) = (dir.join("hc"), dir.join(program), dir.join("calls"));
        write_executable(&hc, "#!/bin/sh\necho '{\"address\":\"t1\",\"cols\":200,\"rows\":40}'\n").expect("fake hc");
        write_executable(&app, &format!("#!/bin/sh\necho \"$@\" >> {}\n", calls.display())).expect("fake app");
        let mut adapter = HerdrAdapter::with_bin(hc.display().to_string(), Duration::from_secs(1), Duration::ZERO);
        adapter.app = HerdrApp::new(app);

        adapter.show_beside("t2", "t1").expect("shown");
        adapter.focus_in_tab("t1").expect("focused");

        let recorded = fs::read_to_string(&calls).expect("calls");
        fs::remove_dir_all(&dir).expect("remove the scratch dir");
        recorded.lines().map(str::to_owned).collect()
    }

    #[test]
    fn egregores_window_shows_the_aeon_beside_the_interface_without_selecting_their_tab() {
        // Execute
        let calls = calls_showing_the_aeon("egregore-ui");

        // Assert
        let focus = r#"do pane.focus {"select":false,"terminal":"t1"}"#;
        let keep = r#"do terminal.keep {"beside":"t1","place":"right","terminal":"t2"}"#;
        assert_eq!(calls, [focus, keep, focus]);
    }

    #[test]
    fn herdrs_own_app_gets_only_the_arguments_it_knows() {
        // Execute
        let calls = calls_showing_the_aeon("herdr-app");

        // Assert
        let focus = r#"do pane.focus {"terminal":"t1"}"#;
        assert_eq!(calls, [focus, r#"do terminal.keep {"place":"right","terminal":"t2"}"#, focus]);
    }

    #[test]
    fn a_wide_pane_takes_its_neighbour_on_the_right_and_a_tall_one_below() {
        // Setup
        let (landscape, portrait, square_pixels) = ((286, 38), (56, 73), (100, 50));

        // Execute
        let sides = [landscape, portrait, square_pixels].map(|(cols, rows)| Side::of_pane(cols, rows));

        // Assert
        assert_eq!(sides, [Side::Right, Side::Below, Side::Right]);
        assert_eq!(Side::Right.place(), "right");
        assert_eq!(Side::Below.place(), "down");
    }

    #[test]
    fn child_operations_pass_expected_hc_arguments_and_report_failures() {
        // Setup
        let dir = std::env::temp_dir().join(format!("eg-herdr-child-{}", std::process::id()));
        let log = dir.join("hc.log");
        let ok_hc = dir.join("ok-hc");
        let fail_hc = dir.join("fail-hc");
        egregore_test_support::write_executable(
            &ok_hc,
            &format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"{}\"\nexit 0\n", log.display()),
        )
        .expect("ok hc");
        egregore_test_support::write_executable(&fail_hc, "#!/bin/sh\necho nope >&2\nexit 1\n").expect("fail hc");
        let ok = super::HerdrAdapter::with_bin(
            ok_hc.to_string_lossy().into_owned(),
            std::time::Duration::from_millis(50),
            std::time::Duration::from_millis(5),
        );
        let fail = super::HerdrAdapter::with_bin(
            fail_hc.to_string_lossy().into_owned(),
            std::time::Duration::from_millis(50),
            std::time::Duration::from_millis(5),
        );
        let argv = vec!["egregore".to_owned(), "daemon".to_owned()];
        let spec = super::ChildSpec { name: "egregore-daemon", cwd: &dir, argv: &argv };

        // Execute
        ok.start_detached(&spec).expect("start ok");
        ok.label_daemon("t1", super::DaemonLabel::Set).expect("label set");
        ok.label_daemon("t1", super::DaemonLabel::Clear).expect("label clear");
        let status = ok.attach("egregore-daemon").expect("attach");
        let start_err = fail.start_detached(&spec).expect_err("start fail");
        let label_err = fail.label_daemon("t1", super::DaemonLabel::Set).expect_err("label fail");
        let recorded = std::fs::read_to_string(&log).expect("log");

        // Assert
        assert!(status.success());
        assert!(recorded.contains("run --bg --no-parent --name egregore-daemon"));
        assert!(recorded.contains("label t1 egregore.role=daemon"));
        assert!(recorded.contains("label t1 egregore.role="));
        assert!(recorded.contains("attach egregore-daemon"));
        assert!(start_err.to_string().contains("nope"), "{start_err}");
        assert!(label_err.to_string().contains("nope"), "{label_err}");
        drop(std::fs::remove_dir_all(&dir));
    }
}
