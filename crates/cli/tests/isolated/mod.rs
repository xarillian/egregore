//! Runs the binary under test with its home and every XDG base directory inside a test's scratch directory, so a test
//! never reads the machine's egregore config, secrets file, GitHub App key, token caches, or running daemon's credential
//! socket, nor writes its ledger or logs. The session bus points nowhere, so `secret-tool` cannot read the machine's
//! keyring.
//! Credential variables such as `GH_TOKEN` pass through untouched: each test sets or removes the ones it relies on.

use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;

/// Returns a command for the egregore binary under test whose home is `home`.
pub(crate) fn egregore(home: &Path) -> Command {
    binary(env!("CARGO_BIN_EXE_egregore"), home)
}

/// Returns a command for `program`, a copy of the binary under test, whose home is `home`.
pub(crate) fn binary(program: impl AsRef<OsStr>, home: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_RUNTIME_DIR", home.join(".run"))
        .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}", home.join(".run/no-session-bus").display()));
    command
}
