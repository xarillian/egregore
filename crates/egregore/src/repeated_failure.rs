//! Logs the failure of a repeated call once instead of every round.

use std::io::{self, Write as _};

use egregore_contracts::StructuredLog;
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog, StructuredDaemonLog};
use egregore_factory_rules::error::Result;

/// Logs the error of `outcome` as a failure of `call`, unless `failing` holds the same error from the last round, and
/// keeps this round's error in `failing`. A success clears `failing`.
pub(crate) fn log_new_failure<G: StructuredLog>(
    log: &G,
    call: &str,
    outcome: &Result<()>,
    failing: &mut Option<String>,
) {
    record_new_failure(&StructuredDaemonLog::new(log), call, outcome, failing);
}

/// Does what [`log_new_failure`] does, for a caller that has a daemon log and an outcome with a value.
pub(crate) fn record_new_failure<T>(
    log: &dyn DaemonLog,
    call: &str,
    outcome: &Result<T>,
    failing: &mut Option<String>,
) {
    let failure = outcome.as_ref().err().map(ToString::to_string);
    if let Err(error) = outcome
        && failure != *failing
    {
        let event = DaemonEvent::CallFailed { repo: None, call, error };
        if let Err(err) = log.record(&event) {
            drop(writeln!(io::stderr().lock(), "Daemon log write failed: {err}"));
        }
    }
    *failing = failure;
}
