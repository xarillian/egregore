//! Runs the binary under test with its home, every XDG base directory, and `GH_CONFIG_DIR` inside a test's scratch
//! directory, and with servitor tool wrappers stripped from `PATH`, so a test never reads the machine's egregore
//! config, secrets file, GitHub App key, token caches, running daemon's credential socket, or real `gh` login, nor
//! writes its ledger or logs. The board and swarm sockets, the shared target directory, and the handed-over
//! `[defaults]` of an agent running the tests are unset too, and so are the window a terminal belongs to, the git
//! configuration an agent's terminal carries, and its model attribution setting. The session bus points nowhere, so
//! `secret-tool` cannot read the machine's keyring.
//! Credential variables such as `GH_TOKEN` pass through untouched: each test sets or removes the ones it relies on.

use std::env;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;
use std::process::Command;

use egregore_contracts::SHARED_TARGET_ENV;
use egregore_contracts::model_attribution::MODEL_ATTRIBUTION_ENV;
use egregore_contracts::window::WINDOW_ENV;
use egregore_contracts::xdg::{BOARD_SOCKET_ENV, MANIFEST_DEFAULTS_ENV, SWARM_SOCKET_ENV};
use egregore_harness_env::identity::default_tool_dir;
use egregore_harness_env::tool_wrappers::{WRAPPER_GUARD_ENV, strip_wrapper_dirs};

use crate::support::window::open_window;

/// Returns a command for the egregore binary under test whose home is `home`.
pub(crate) fn egregore(home: &Path) -> Command {
    binary(env!("CARGO_BIN_EXE_egregore"), home)
}

/// Returns a command that runs the daemon of the binary under test behind an open window, with the home `home`.
pub(crate) fn daemon(home: &Path) -> io::Result<Command> {
    let mut command = egregore(home);
    command.args(["daemon", "serve"]).env(WINDOW_ENV, open_window(home)?);
    Ok(command)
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
        .env("GH_CONFIG_DIR", home.join(".config/gh"))
        .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}", home.join(".run/no-session-bus").display()))
        .env_remove(BOARD_SOCKET_ENV)
        .env_remove(SWARM_SOCKET_ENV)
        .env_remove(SHARED_TARGET_ENV)
        .env_remove(MANIFEST_DEFAULTS_ENV)
        .env_remove(WINDOW_ENV)
        .env_remove(WRAPPER_GUARD_ENV)
        .env_remove(MODEL_ATTRIBUTION_ENV)
        .env_remove("GIT_CONFIG_COUNT");
    if let Some(path) = path_without_wrappers() {
        command.env("PATH", path);
    }
    command
}

fn path_without_wrappers() -> Option<OsString> {
    strip_wrapper_dirs(env::var_os("PATH").as_deref(), default_tool_dir().ok().as_deref())
}
