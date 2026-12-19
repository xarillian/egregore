#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Fixtures that more than one crate's tests write, kept in one place so they cannot drift apart.

use std::fs;
use std::io::{self, Write as _};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::Duration;

/// Writes `body` to `path` as an executable script, creating its directory.
///
/// Tests run on parallel threads, and a child another thread forks keeps a copy of every descriptor this process holds
/// until it execs. A copy open for writing makes executing the script fail with `Text file busy`, so a child shell does
/// the writing and no descriptor here ever refers to the file.
///
/// # Errors
///
/// Returns the error from starting the shell or writing `body` to it, and [`io::ErrorKind::Other`] when the shell
/// exits without writing the script.
pub fn write_executable(path: &Path, body: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut writer = Command::new("sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()?;
    let mut stdin = writer.stdin.take().ok_or_else(|| io::Error::other("sh took no stdin"))?;
    let written = stdin.write_all(body.as_bytes());
    drop(stdin);
    let status = writer.wait()?;
    written?;
    if status.success() { Ok(()) } else { Err(io::Error::other(format!("could not write {}", path.display()))) }
}

/// Runs `command` to completion, retrying while executing it fails with `Text file busy`. The retry is for a file
/// that code under test wrote from this process: another test's fork can hold a writable copy of its descriptor for
/// the moment before that child execs.
///
/// # Errors
///
/// Returns the error from running `command`, or `Text file busy` when the file stays busy for about a second.
pub fn output_when_free(command: &mut Command) -> io::Result<Output> {
    let mut tries = 0;
    loop {
        match command.output() {
            Err(err) if err.kind() == io::ErrorKind::ExecutableFileBusy && tries < 100 => {
                tries += 1;
                thread::sleep(Duration::from_millis(10));
            }
            done => return done,
        }
    }
}
