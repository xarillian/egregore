//! Runs the `agy` command with a time limit.

use std::process::{Output, Stdio};
use std::time::Duration;

use egregore_contracts::error::{Error, Result};
use tokio::process::Command;
use tokio::runtime::{Builder, Runtime};

pub(crate) const ANSWERS_WITHIN: Duration = Duration::from_secs(30);
/// How often a running `agy` is checked against the daemon's stop, so that a slow one does not delay it.
const STOP_CHECK: Duration = Duration::from_millis(200);

/// Runs `argv` and returns its output, whatever its exit status. Kills a command that is still running after `within`.
///
/// # Errors
///
/// Returns [`Error::Config`] if `argv` is empty, cannot run, or gives no answer in time.
pub(crate) fn output_within(argv: &[&str], within: Duration) -> Result<Output> {
    current_thread()?.block_on(answer(argv, within))
}

/// Does what [`output_within`] does, and returns `None` when `keep_running` turns false before the command ends.
///
/// # Errors
///
/// Returns the errors of [`output_within`].
pub(crate) fn output_while(argv: &[&str], within: Duration, keep_running: impl Fn() -> bool) -> Result<Option<Output>> {
    current_thread()?.block_on(async {
        tokio::select! {
            output = answer(argv, within) => output.map(Some),
            () = stopped(keep_running) => Ok(None),
        }
    })
}

fn current_thread() -> Result<Runtime> {
    Ok(Builder::new_current_thread().enable_all().build()?)
}

async fn answer(argv: &[&str], within: Duration) -> Result<Output> {
    let failed = |reason: String| Error::Config(format!("`{}` {reason}", argv.join(" ")));
    let (program, args) = argv.split_first().ok_or_else(|| failed("names no program".to_owned()))?;
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).kill_on_drop(true);
    tokio::time::timeout(within, command.output())
        .await
        .map_err(|_elapsed| failed(format!("gave no answer within {within:?}")))?
        .map_err(|err| failed(format!("did not run: {err}")))
}

async fn stopped(keep_running: impl Fn() -> bool) {
    while keep_running() {
        tokio::time::sleep(STOP_CHECK).await;
    }
}
