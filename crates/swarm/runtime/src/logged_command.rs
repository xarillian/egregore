//! Runs a command with its output in a log file until it exits or a deadline passes.

use std::fs::{self, File};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use egregore_contracts::error::{Error, Result};

/// Log lines quoted back when a command fails.
const TAIL_LINES: usize = 5;

/// How a logged command ended.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Exit {
    Success,
    /// Why the command failed, with the log path and its last lines.
    Failed(String),
}

/// Runs `argv` in `cwd`, or the current directory when `None`, with stdin closed and stdout and stderr written to a
/// fresh `log`, killing it at `deadline`.
///
/// The output goes to a file rather than a pipe because `strata launch` leaves a detached engine holding the
/// inherited descriptors, and a pipe would then never reach end of file.
pub(crate) fn run_logged(
    argv: &[String],
    cwd: Option<&Path>,
    log: &Path,
    deadline: Instant,
    poll: Duration,
) -> Result<Exit> {
    let (program, args) =
        argv.split_first().ok_or_else(|| Error::Validation("a command needs a program".to_owned()))?;
    let out = File::create(log)?;
    let mut command = Command::new(program);
    if let Some(dir) = cwd {
        command.current_dir(dir);
    }
    let mut child = command
        .args(args)
        .stdin(Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(out)
        .spawn()
        .map_err(|err| Error::Config(format!("cannot run `{program}`: {err}")))?;
    match exit_by(&mut child, deadline, poll)? {
        Some(status) if status.success() => Ok(Exit::Success),
        Some(status) => Ok(Exit::Failed(format!("`{program}` exited with {status}{}", tail(log)))),
        None => {
            child.kill()?;
            child.wait()?;
            Ok(Exit::Failed(format!("`{program}` did not finish in time and was stopped{}", tail(log))))
        }
    }
}

/// Waits for `child` to exit, checking every `poll`, and returns `None` when it still runs at `deadline`.
pub(crate) fn exit_by(child: &mut Child, deadline: Instant, poll: Duration) -> Result<Option<ExitStatus>> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        thread::sleep(poll);
    }
}

/// Returns the log path and its last lines, to append to a failure.
fn tail(log: &Path) -> String {
    let text = fs::read_to_string(log).unwrap_or_else(|err| format!("(unreadable: {err})"));
    let lines: Vec<&str> = text.lines().collect();
    let last = lines.get(lines.len().saturating_sub(TAIL_LINES)..).unwrap_or_default();
    format!("; log {}:\n{}", log.display(), last.join("\n"))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{Exit, run_logged};

    fn argv(script: &str) -> Vec<String> {
        vec!["sh".to_owned(), "-c".to_owned(), script.to_owned()]
    }

    fn log_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("egregore-logged-command-{name}-{}.log", std::process::id()))
    }

    #[test]
    fn a_failing_command_reports_its_status_and_last_log_lines() {
        // Setup
        let log = log_path("failing");

        // Execute
        let exit =
            run_logged(&argv("echo loading; echo out of memory >&2; exit 6"), None, &log, far(), short()).expect("ran");

        // Assert
        let Exit::Failed(reason) = exit else { panic!("expected a failure, got {exit:?}") };
        assert!(reason.contains("exit status: 6") && reason.contains("out of memory"), "{reason}");
        drop(std::fs::remove_file(log));
    }

    #[test]
    fn a_command_past_its_deadline_is_stopped() {
        // Setup
        let log = log_path("slow");

        // Execute
        let exit = run_logged(&argv("sleep 5"), None, &log, Instant::now(), short()).expect("ran");

        // Assert
        assert!(matches!(exit, Exit::Failed(ref reason) if reason.contains("did not finish in time")), "{exit:?}");
        drop(std::fs::remove_file(log));
    }

    #[test]
    fn a_succeeding_command_succeeds() {
        // Setup
        let log = log_path("ok");

        // Execute
        let exit = run_logged(&argv("true"), None, &log, far(), short()).expect("ran");

        // Assert
        assert_eq!(exit, Exit::Success);
        drop(std::fs::remove_file(log));
    }

    fn far() -> Instant {
        Instant::now() + Duration::from_secs(10)
    }

    fn short() -> Duration {
        Duration::from_millis(10)
    }
}
