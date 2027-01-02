//! Gives a decision model's process its input, collects its output, and stops it when it takes too long.

use std::io::{self, Read, Write as _};
use std::process::{Child, ExitStatus};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Exit status and captured output of one finished process.
pub(crate) struct Finished {
    status: ExitStatus,
    sent: io::Result<()>,
    stdout: String,
    stderr: String,
}

impl Finished {
    /// Returns what the process printed.
    ///
    /// # Errors
    ///
    /// Returns the exit status and stderr of a process that failed, or why it did not take all of its input.
    pub(crate) fn into_stdout(self) -> Result<String, String> {
        if !self.status.success() {
            let stderr = self.stderr.trim();
            let reason = if stderr.is_empty() { "nothing on stderr" } else { stderr };
            return Err(format!("exited with {}: {reason}", self.status));
        }
        self.sent.map_err(|err| format!("could not send the request: {err}"))?;
        Ok(self.stdout)
    }
}

/// Writes `input` to the stdin of `child`, whose three streams must be piped, and waits until it exits.
///
/// # Errors
///
/// Returns why the process could not be read, or that it ran past `timeout` and was stopped.
pub(crate) fn finish(mut child: Child, input: String, timeout: Duration) -> Result<Finished, String> {
    let sender = send(&mut child, input);
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let status = wait(&mut child, timeout)?;
    Ok(Finished {
        status,
        sent: joined(sender)?,
        stdout: lossy(&joined(stdout)?.map_err(|err| format!("could not read stdout: {err}"))?),
        stderr: lossy(&joined(stderr)?.map_err(|err| format!("could not read stderr: {err}"))?),
    })
}

fn wait(child: &mut Child, timeout: Duration) -> Result<ExitStatus, String> {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().map_err(|err| format!("could not wait for the process: {err}"))? {
            return Ok(status);
        }
        if started.elapsed() >= timeout {
            let stopped = match child.kill().and_then(|()| child.wait()) {
                Ok(_) => "stopped it".to_owned(),
                Err(err) => format!("could not stop it: {err}"),
            };
            return Err(format!("gave no answer within {timeout:?}; egregore {stopped}"));
        }
        thread::sleep(POLL_INTERVAL);
    }
}

/// Writes `input` on its own thread and closes stdin, so a child that never reads cannot block us.
fn send(child: &mut Child, input: String) -> JoinHandle<io::Result<()>> {
    let stdin = child.stdin.take();
    thread::spawn(move || {
        let Some(mut stdin) = stdin else {
            return Err(io::Error::other("stdin was not piped"));
        };
        stdin.write_all(input.as_bytes())
    })
}

/// Reads `source` to its end on its own thread, so a full pipe cannot stall the child.
fn drain(source: Option<impl Read + Send + 'static>) -> JoinHandle<io::Result<Vec<u8>>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut source) = source {
            source.read_to_end(&mut bytes)?;
        }
        Ok(bytes)
    })
}

fn joined<T>(handle: JoinHandle<T>) -> Result<T, String> {
    handle.join().map_err(|panic| format!("a pipe thread panicked: {panic:?}"))
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}
