//! Stand-ins for programs that a test must not run for real: `gh`, so the test machine's own login stays out of a test,
//! and `systemctl` and `systemd-run`, so that no test touches its systemd user session.

pub(crate) mod factory;

use std::env;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use egregore_harness_env::identity::default_tool_dir;
use egregore_harness_env::tool_wrappers::strip_wrapper_dirs;

/// Writes `script` as an executable `gh` in `dir` and returns a `PATH` that finds it before any other `gh`.
pub(crate) fn gh_on_path(dir: &Path, script: &str) -> io::Result<OsString> {
    write_stand_in(&dir.join("gh"), script)?;
    let inherited_path = strip_wrapper_dirs(env::var_os("PATH").as_deref(), default_tool_dir().ok().as_deref());
    let inherited: Vec<PathBuf> = inherited_path.map(|path| env::split_paths(&path).collect()).unwrap_or_default();
    env::join_paths([dir.to_path_buf()].into_iter().chain(inherited)).map_err(io::Error::other)
}

/// Writes `script` as an executable `sh` script at `path`, creating its directory.
pub(crate) fn write_stand_in(path: &Path, script: &str) -> io::Result<()> {
    egregore_test_support::write_executable(path, &format!("#!/bin/sh\n{script}\n"))
}

/// Writes a `systemctl` and a `systemd-run` in `bin` that play a user session which can limit agents. `systemctl` runs
/// `script` before it answers.
#[cfg(target_os = "linux")]
pub(crate) fn user_session_stand_ins(bin: &Path, script: &str) -> io::Result<()> {
    write_stand_in(&bin.join("systemctl"), &format!("{script}\n[ \"$2\" = show ] && echo /fake\nexit 0"))?;
    // The probe's trial scope prints the controllers of the user manager.
    write_stand_in(&bin.join("systemd-run"), "echo cpu memory pids")
}
