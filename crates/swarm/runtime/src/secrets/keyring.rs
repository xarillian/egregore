//! The OS keyring entry `service egregore key <NAME>`: the Secret Service on Linux, the login Keychain on macOS.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use egregore_contracts::error::{Error, Result};

use super::{Asked, launch_error, output_within};

/// What the keyring program is needed for, as errors say it.
const NEEDED_FOR: &str = "a key is kept in the system keyring";

/// Which keyring to use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Keyring {
    /// The keyring that a program opens, which takes the arguments of `secret-tool` on Linux and of `security` on macOS.
    Program(PathBuf),
    /// No keyring, so a test never uses the machine's.
    Absent,
}

impl Keyring {
    /// Returns the machine's own keyring.
    #[must_use]
    pub fn system() -> Self {
        Self::Program(PathBuf::from(SYSTEM_PROGRAM))
    }

    /// Returns the entry for `name`, or `None` when the keyring has none or cannot be read.
    #[must_use]
    pub fn lookup(&self, name: &str) -> Option<String> {
        let Self::Program(program) = self else {
            return None;
        };
        let output = lookup_command(program, name).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
        if !output.status.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&output.stdout).trim().to_owned()).filter(|value| !value.is_empty())
    }

    /// Keeps `value` as the entry for `name`, in place of any earlier one. The keyring program reads the value on its
    /// standard input, so no list of processes shows it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when there is no keyring, or when it does not hold `value` afterwards.
    pub fn store(&self, name: &str, value: &str) -> Result<()> {
        let program = self.program()?;
        let typed = store_input(name, value);
        let output = run(program, &mut store_command(program, name), &typed)?;
        if output.status.success() && self.lookup(name).as_deref() == Some(value) {
            return Ok(());
        }
        // A keyring program can repeat its input in an error.
        let said = String::from_utf8_lossy(&output.stderr).replace(&typed, "[REDACTED]").replace(value, "[REDACTED]");
        Err(refused(&format!("did not keep {name}"), &said))
    }

    /// Removes the entry for `name`, if there is one.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when the keyring still holds an entry afterwards.
    pub fn remove(&self, name: &str) -> Result<()> {
        if self.lookup(name).is_none() {
            return Ok(());
        }
        let program = self.program()?;
        let output = run(program, &mut remove_command(program, name), "")?;
        if self.lookup(name).is_none() {
            return Ok(());
        }
        Err(refused(&format!("did not remove {name}"), &String::from_utf8_lossy(&output.stderr)))
    }

    fn program(&self) -> Result<&Path> {
        match self {
            Self::Program(program) => Ok(program),
            Self::Absent => Err(Error::Config("this machine has no keyring".to_owned())),
        }
    }
}

fn run(program: &Path, command: &mut Command, typed: &str) -> Result<Output> {
    match output_within(command, typed).map_err(|err: io::Error| launch_error(err, program, NEEDED_FOR))? {
        Asked::Ended(output) => Ok(output),
        Asked::TookTooLong => Err(refused("did not answer in a minute", "")),
    }
}

fn refused(what: &str, said: &str) -> Error {
    let said = said.trim();
    let why = if said.is_empty() { String::new() } else { format!(": {said}") };
    Error::Config(format!("the system keyring {what}{why}"))
}

#[cfg(target_os = "macos")]
const SYSTEM_PROGRAM: &str = "security";

#[cfg(target_os = "macos")]
fn lookup_command(program: &Path, name: &str) -> Command {
    let mut command = Command::new(program);
    command.args(["find-generic-password", "-s", "egregore", "-a", name, "-w"]);
    command
}

/// Starts the interactive mode, which reads its commands from standard input.
#[cfg(target_os = "macos")]
fn store_command(program: &Path, _name: &str) -> Command {
    let mut command = Command::new(program);
    command.arg("-i");
    command
}

/// Returns the command that stores `value`, in hexadecimal so that no character of it needs quotes.
#[cfg(target_os = "macos")]
fn store_input(name: &str, value: &str) -> String {
    let hex: String = value.bytes().map(|byte| format!("{byte:02x}")).collect();
    format!("add-generic-password -U -s egregore -a {name} -X {hex}\n")
}

#[cfg(target_os = "macos")]
fn remove_command(program: &Path, name: &str) -> Command {
    let mut command = Command::new(program);
    command.args(["delete-generic-password", "-s", "egregore", "-a", name]);
    command
}

#[cfg(not(target_os = "macos"))]
const SYSTEM_PROGRAM: &str = "secret-tool";

#[cfg(not(target_os = "macos"))]
fn lookup_command(program: &Path, name: &str) -> Command {
    entry_command(program, &["lookup"], name)
}

#[cfg(not(target_os = "macos"))]
fn store_command(program: &Path, name: &str) -> Command {
    entry_command(program, &["store", &format!("--label=egregore {name}")], name)
}

/// Returns `value` as it is: `secret-tool` would keep a final newline as part of it.
#[cfg(not(target_os = "macos"))]
fn store_input(_name: &str, value: &str) -> String {
    value.to_owned()
}

#[cfg(not(target_os = "macos"))]
fn remove_command(program: &Path, name: &str) -> Command {
    entry_command(program, &["clear"], name)
}

#[cfg(not(target_os = "macos"))]
fn entry_command(program: &Path, action: &[&str], name: &str) -> Command {
    let mut command = Command::new(program);
    command.args(action).args(["service", "egregore", "key", name]);
    command
}
