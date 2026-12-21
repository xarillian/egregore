//! OS sleep and lid-close inhibition adapter implementing [`SleepInhibitor`].

use std::process::{Child, Command, Stdio};

use egregore_contracts::SleepInhibitor;
use egregore_contracts::error::{Error, Result};

/// Holds an OS sleep inhibitor subprocess (`systemd-inhibit` on Linux, `caffeinate` on macOS)
/// while automated coding runs are in progress.
///
/// On Linux this inhibits `idle:sleep:handle-lid-switch` in `--mode=block`, allowing lid-close
/// suspend immediately once released. On macOS `caffeinate -i -s` prevents idle and AC system
/// sleep (battery clamshell sleep requires root `pmset disablesleep`, which `egregore` avoids).
#[derive(Debug, Default)]
pub struct SystemSleepInhibitor {
    child: Option<Child>,
    logical_active: bool,
    custom_command: Option<Vec<String>>,
}

impl SystemSleepInhibitor {
    /// Constructs an inhibitor backed by `command` instead of OS defaults (for tests).
    #[must_use]
    pub fn with_command(command: Vec<String>) -> Self {
        Self { child: None, logical_active: false, custom_command: Some(command) }
    }

    fn spawn_inhibitor(&mut self, reason: &str) -> Result<()> {
        let command = match &self.custom_command {
            Some(argv) => Some(custom_inhibitor(argv)?),
            None => platform_inhibitor(reason),
        };
        if let Some(mut command) = command {
            self.child = Some(command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?);
        }
        self.logical_active = true;
        Ok(())
    }
}

fn custom_inhibitor(argv: &[String]) -> Result<Command> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| Error::Config("custom sleep inhibitor command must not be empty".to_owned()))?;
    let mut command = Command::new(program);
    command.args(args);
    Ok(command)
}

#[cfg(target_os = "linux")]
fn platform_inhibitor(reason: &str) -> Option<Command> {
    let mut command = Command::new("systemd-inhibit");
    command.args(["--what=idle:sleep:handle-lid-switch", "--who=egregore", "--why", reason, "--mode=block", "cat"]);
    Some(command)
}

#[cfg(target_os = "macos")]
fn platform_inhibitor(_reason: &str) -> Option<Command> {
    let mut command = Command::new("caffeinate");
    command.args(["-i", "-s"]);
    Some(command)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn platform_inhibitor(_reason: &str) -> Option<Command> {
    None
}

impl SleepInhibitor for SystemSleepInhibitor {
    fn acquire(&mut self, reason: &str) -> Result<()> {
        if let Some(child) = self.child.as_mut() {
            if child.try_wait()?.is_none() {
                return Ok(());
            }
            self.child = None;
        }
        if self.logical_active
            && self.custom_command.is_none()
            && cfg!(not(any(target_os = "linux", target_os = "macos")))
        {
            return Ok(());
        }
        self.spawn_inhibitor(reason)
    }

    fn release(&mut self) -> Result<()> {
        self.logical_active = false;
        let Some(mut child) = self.child.take() else {
            return Ok(());
        };
        drop(child.stdin.take());
        if child.try_wait()?.is_none() {
            let _kill = child.kill();
        }
        let _status = child.wait()?;
        Ok(())
    }

    fn is_active(&self) -> bool {
        self.child.is_some() || self.logical_active
    }
}

impl Drop for SystemSleepInhibitor {
    fn drop(&mut self) {
        let _res = self.release();
    }
}
