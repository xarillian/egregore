//! The OS keyring entry `service egregore key <NAME>`: the Secret Service on Linux, the login Keychain on macOS.

use std::process::{Command, Stdio};

/// Which keyring to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keyring {
    /// The machine's keyring.
    System,
    /// No keyring, so a test never reads the machine's.
    Absent,
}

impl Keyring {
    /// Returns the entry for `name`, or `None` when the keyring has none or cannot be read.
    pub(super) fn lookup(self, name: &str) -> Option<String> {
        match self {
            Self::System => system_lookup(name),
            Self::Absent => None,
        }
    }
}

fn system_lookup(name: &str) -> Option<String> {
    let mut command = keyring_command(name);
    let output = command.stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_owned()).filter(|value| !value.is_empty())
}

#[cfg(target_os = "macos")]
fn keyring_command(name: &str) -> Command {
    let mut command = Command::new("security");
    command.args(["find-generic-password", "-s", "egregore", "-a", name, "-w"]);
    command
}

#[cfg(not(target_os = "macos"))]
fn keyring_command(name: &str) -> Command {
    let mut command = Command::new("secret-tool");
    command.args(["lookup", "service", "egregore", "key", name]);
    command
}
