//! Runs the `agy` command with a time limit.

use std::process::{Output, Stdio};
use std::time::Duration;

use egregore_contracts::error::{Error, Result};
use tokio::process::Command;

pub(crate) const ANSWERS_WITHIN: Duration = Duration::from_secs(30);
/// How often a running `agy` is checked against the daemon's stop, so that a slow one does not delay it.
const STOP_CHECK: Duration = Duration::from_millis(200);

/// Runs `argv` and returns its output, whatever its exit status, or `None` when `keep_running` turns false before it
/// ends. Kills a command that is still running after `within`.
///
/// # Errors
///
/// Returns [`Error::Config`] if `argv` is empty, cannot run, or gives no answer in time.
pub(crate) fn output_within(
    argv: &[&str],
    within: Duration,
    keep_running: impl Fn() -> bool,
) -> Result<Option<Output>> {
    let failed = |reason: String| Error::Config(format!("`{}` {reason}", argv.join(" ")));
    let (program, args) = argv.split_first().ok_or_else(|| failed("names no program".to_owned()))?;
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).kill_on_drop(true);
    let ended = runtime.block_on(async {
        tokio::select! {
            ended = tokio::time::timeout(within, command.output()) => Some(ended),
            () = stopped(keep_running) => None,
        }
    });
    ended
        .map(|ended| {
            ended
                .map_err(|_elapsed| failed(format!("gave no answer within {within:?}")))?
                .map_err(|err| failed(format!("did not run: {err}")))
        })
        .transpose()
}

async fn stopped(keep_running: impl Fn() -> bool) {
    while keep_running() {
        tokio::time::sleep(STOP_CHECK).await;
    }
}
