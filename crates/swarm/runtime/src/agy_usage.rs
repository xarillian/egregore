//! Reads how much of Antigravity's allowance is used, from the `agy` command.

use std::process::Stdio;
use std::time::Duration;

use egregore_contracts::error::{Error, Result};
use egregore_contracts::usage::AllowanceLimit;
use egregore_harness_adapters::allowance::antigravity_limits;
use tokio::process::Command;

const ANSWERS_WITHIN: Duration = Duration::from_secs(30);
/// How often a running `agy` is checked against the daemon's stop, so that a slow one does not delay it.
const STOP_CHECK: Duration = Duration::from_millis(200);

/// Returns the limits that `agy usage --json` prints, or `None` when `keep_running` turns false before it ends.
///
/// # Errors
///
/// Returns [`Error::Config`] if `agy` cannot run, fails, takes over 30 seconds, or prints no limits.
pub fn agy_allowance(keep_running: impl Fn() -> bool) -> Result<Option<Vec<AllowanceLimit>>> {
    allowance_within("agy", ANSWERS_WITHIN, keep_running)
}

fn allowance_within(
    agy: &str,
    within: Duration,
    keep_running: impl Fn() -> bool,
) -> Result<Option<Vec<AllowanceLimit>>> {
    let failed = |reason: String| Error::Config(format!("`{agy} usage --json` {reason}"));
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let mut command = Command::new(agy);
    command.args(["usage", "--json"]).stdin(Stdio::null()).kill_on_drop(true);
    let ended = runtime.block_on(async {
        tokio::select! {
            ended = tokio::time::timeout(within, command.output()) => Some(ended),
            () = stopped(keep_running) => None,
        }
    });
    let Some(ended) = ended else {
        return Ok(None);
    };
    let output = ended
        .map_err(|_elapsed| failed(format!("gave no answer within {within:?}")))?
        .map_err(|err| failed(format!("did not run: {err}")))?;
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        return Err(failed(format!("exited with {}: {}", output.status, said.trim())));
    }
    let reply = serde_json::from_slice(&output.stdout).map_err(|err| failed(format!("printed no JSON: {err}")))?;
    let limits = antigravity_limits(&reply);
    if limits.is_empty() { Err(failed("printed no limits".to_owned())) } else { Ok(Some(limits)) }
}

async fn stopped(keep_running: impl Fn() -> bool) {
    while keep_running() {
        tokio::time::sleep(STOP_CHECK).await;
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Duration;

    use egregore_test_support::{temp_socket_dir, write_executable};

    use super::allowance_within;

    #[test]
    fn agy_gives_its_limits_or_says_why_it_gave_none_and_a_stopping_daemon_does_not_wait_for_it() {
        // Setup
        let dir = temp_socket_dir("usage-agy");
        let reply = r#"{"command":{"data":{"groups":[{"name":"Gemini Models","buckets":[{"window":"weekly","remaining_fraction":0.6}]}]}}}"#;
        let agy = |name: &str, body: &str| {
            let path = dir.join(name);
            write_executable(&path, &format!("#!/bin/sh\n{body}\n")).expect("stand-in");
            path.display().to_string()
        };
        let answers = agy("answers", &format!("[ \"$*\" = 'usage --json' ] && echo '{reply}'"));
        let fails = agy("fails", "echo 'not logged in' >&2; exit 3");
        let empty = agy("empty", "echo '{}'");
        let hangs = agy("hangs", "exec sleep 30");
        let (long, short) = (Duration::from_secs(20), Duration::from_millis(100));

        // Execute
        let limits = allowance_within(&answers, long, || true);
        let errors = [(&fails, long), (&empty, long), (&hangs, short)]
            .map(|(agy, within)| allowance_within(agy, within, || true).expect_err("no limits").to_string());
        let stopped = allowance_within(&hangs, long, || false);

        // Assert
        let used: Vec<u32> = limits.expect("ran").expect("limits").iter().map(|limit| limit.used_percent).collect();
        assert_eq!(used, [40]);
        assert!(errors[0].contains("exit status: 3") && errors[0].contains("not logged in"), "{errors:?}");
        assert!(errors[1].contains("printed no limits") && errors[2].contains("gave no answer"), "{errors:?}");
        assert_eq!(stopped.expect("stopped"), None);
        drop(fs::remove_dir_all(&dir));
    }
}
