#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Fixtures that more than one crate's tests write, kept in one place so they cannot drift apart.

pub mod compiled_unit;
pub mod git;
pub mod http;

use std::fs;
use std::io::{self, Write as _};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

/// Returns a directory path under the system temp directory that no other test in any running process gets, for a
/// test to bind its Unix sockets in. Nothing is created. A Unix socket path holds about 100 bytes at most, so `label`
/// should stay short.
#[must_use]
pub fn temp_socket_dir(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("eg-{label}-{}-{seq}", std::process::id()))
}

/// The path of a database that does not exist yet, in a directory of its own. Dropping it removes the database with the
/// files that SQLite keeps beside it.
#[derive(Debug)]
pub struct TempDatabase {
    path: PathBuf,
    _dir: git::TempRepo,
}

impl TempDatabase {
    /// Creates the directory, and leaves the database to the store that opens it.
    ///
    /// # Errors
    ///
    /// Returns the error from creating the directory.
    pub fn new(label: &str) -> io::Result<Self> {
        let dir = git::TempRepo::new(label)?;
        Ok(Self { path: dir.path.join("egregore.db"), _dir: dir })
    }
}

impl Deref for TempDatabase {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for TempDatabase {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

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

/// Returns the commit of the git checkout that holds `dir`, or `unknown` outside one.
///
/// # Errors
///
/// Returns the error from starting `git`.
pub fn checkout_commit(dir: &Path) -> io::Result<String> {
    let output = Command::new("git").args(["rev-parse", "HEAD"]).current_dir(dir).output()?;
    Ok(if output.status.success() {
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    } else {
        "unknown".to_owned()
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::PathBuf;
    use std::process::Command;
    use std::thread;
    use std::time::{Duration, Instant};

    use super::write_executable;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("egregore-test-support-{name}-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        dir
    }

    #[test]
    fn writes_a_runnable_script_and_its_directory() {
        // Setup
        let path = scratch("plain").join("nested/script");

        // Execute
        write_executable(&path, "#!/bin/sh\nprintf 'hello\\n'").expect("writes");
        let output = Command::new(&path).output().expect("runs");

        // Assert
        assert_eq!(String::from_utf8_lossy(&output.stdout), "hello\n");
        let mode = fs::metadata(&path).expect("metadata").permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
    }

    /// Guards the failure this fixture exists for: a script written by the test process fails with `Text file busy`
    /// while another thread's child still holds its writable descriptor. It only fails when the write moves back into
    /// the test process, so it is a probabilistic guard, not a proof.
    #[test]
    fn a_script_runs_while_other_threads_spawn_processes() {
        // Setup
        let dir = scratch("spawning");
        fs::create_dir_all(&dir).expect("scratch");
        let deadline = Instant::now() + Duration::from_millis(500);

        // Execute
        let spawner = thread::spawn(move || {
            while Instant::now() < deadline {
                drop(Command::new("true").status());
            }
        });
        let writers: Vec<_> = (0..4)
            .map(|writer| {
                let dir = dir.clone();
                thread::spawn(move || {
                    for round in 0..25 {
                        let path = dir.join(format!("{writer}-{round}"));
                        write_executable(&path, &format!("#!/bin/sh\nprintf '{writer}\\n'")).expect("writes");
                        let output = Command::new(&path).output().expect("runs");
                        assert_eq!(String::from_utf8_lossy(&output.stdout), format!("{writer}\n").as_str());
                    }
                })
            })
            .collect();

        // Assert
        for writer in writers {
            writer.join().expect("writer finished");
        }
        spawner.join().expect("spawner finished");
    }
}
