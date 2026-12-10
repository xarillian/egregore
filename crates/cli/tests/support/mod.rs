//! Puts a stand-in `gh` on `PATH`, so the test machine's own `gh` login stays out of a test.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, PoisonError};

// Serialize writing a stand-in against spawning children, so no child forked mid-write still holds the script open
// for writing when `gh` runs (`ETXTBSY`).
static EXEC_LOCK: Mutex<()> = Mutex::new(());

/// Writes `script` as an executable `gh` in `dir` and returns a `PATH` that finds it before any other `gh`.
pub(crate) fn gh_on_path(dir: &Path, script: &str) -> io::Result<OsString> {
    write_stand_in(&dir.join("gh"), script)?;
    let inherited: Vec<PathBuf> = env::var_os("PATH").map(|path| env::split_paths(&path).collect()).unwrap_or_default();
    env::join_paths([dir.to_path_buf()].into_iter().chain(inherited)).map_err(io::Error::other)
}

/// Writes `script` as an executable `sh` script at `path`, creating its directory.
pub(crate) fn write_stand_in(path: &Path, script: &str) -> io::Result<()> {
    let _guard = EXEC_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(path, format!("#!/bin/sh\n{script}\n"))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
}

/// Runs `command` to completion without stdin, spawning it only while no stand-in is being written.
pub(crate) fn run(command: &mut Command) -> io::Result<Output> {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let child = {
        let _guard = EXEC_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        command.spawn()?
    };
    child.wait_with_output()
}
