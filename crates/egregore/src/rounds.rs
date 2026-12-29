//! Runs the rounds of a watcher until the daemon shuts down.

use std::time::Duration;

/// Runs `round` after each `interval`, until `keep_running` returns false after a sleep.
pub(crate) fn run_rounds(
    interval: Duration,
    sleep: impl Fn(Duration),
    keep_running: impl Fn() -> bool,
    mut round: impl FnMut(),
) {
    loop {
        sleep(interval);
        if !keep_running() {
            return;
        }
        round();
    }
}
