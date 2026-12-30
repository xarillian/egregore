//! `egregore daemon end-cooldown`, `quit`, and `log`: act on the daemon that serves `swarm.sock`.

use std::io::{self, Write as _};
use std::process::ExitCode;
use std::time::Duration;

use clap::Args;

use egregore_client::{rpc_end_cooldown, rpc_recent_logs, rpc_request_shutdown};
use egregore_contracts::swarm_capnp as sc;
use egregore_contracts::xdg::resolve_swarm_socket_path;
use egregore_contracts::{LogBlock, LogRecord};
use egregore_factory_rules::error::Result;

use crate::rpc::call_if_live;

/// How often `daemon log --follow` asks the daemon for new records.
const FOLLOW_EVERY: Duration = Duration::from_secs(1);

#[derive(Args)]
pub(crate) struct DaemonLogArgs {
    /// Print at most this many of the latest records.
    #[arg(long, default_value_t = 50)]
    limit: usize,
    /// Keep printing new records until the daemon stops.
    #[arg(long)]
    follow: bool,
}

#[derive(Args)]
pub(crate) struct EndCooldownArgs {
    /// The harness, as `[harnesses.<name>]` in the machine configuration names it.
    harness: String,
}

/// Asks the running daemon to end the cooldowns of a harness and its models. Without a daemon there are none, because
/// the daemon holds them in memory.
///
/// # Errors
///
/// Returns an error when the runtime socket path cannot be resolved or the daemon cannot record the end.
pub(crate) fn handle_end_cooldown(EndCooldownArgs { harness }: &EndCooldownArgs) -> Result<ExitCode> {
    let swarm = resolve_swarm_socket_path()?;
    let ended = call_if_live::<sc::swarm_service::Client, _>(&swarm, |service| async move {
        rpc_end_cooldown(&service, harness).await
    })?;
    let message = match ended {
        Some(true) => {
            format!("Ended the cooldown of `{harness}`. The daemon's next pass can start agents on it.")
        }
        Some(false) => format!("`{harness}` is not cooling down, so nothing changed."),
        None => "No daemon is running, so no harness is cooling down.".to_owned(),
    };
    writeln!(io::stdout().lock(), "{message}")?;
    Ok(ExitCode::SUCCESS)
}

/// Asks the running daemon to end its process, as `q` in its interface does.
///
/// # Errors
///
/// Returns an error when the runtime socket path cannot be resolved or the daemon refuses the request.
pub(crate) fn handle_quit() -> Result<ExitCode> {
    let swarm = resolve_swarm_socket_path()?;
    let asked =
        call_if_live::<sc::swarm_service::Client, _>(
            &swarm,
            |service| async move { rpc_request_shutdown(&service).await },
        )?;
    let message = match asked {
        Some(()) => "Asked the daemon to quit. It finishes the step in progress first.",
        None => "No daemon is running.",
    };
    writeln!(io::stdout().lock(), "{message}")?;
    Ok(ExitCode::SUCCESS)
}

/// Prints the latest records of the running daemon's log, then new ones as they arrive with `--follow`.
///
/// # Errors
///
/// Returns an error when the runtime socket path cannot be resolved, the first read fails, or stdout closes.
pub(crate) fn handle_log(args: &DaemonLogArgs) -> Result<ExitCode> {
    let swarm = resolve_swarm_socket_path()?;
    let (limit, follow) = (args.limit, args.follow);
    let read = call_if_live::<sc::swarm_service::Client, _>(&swarm, |service| async move {
        let records = rpc_recent_logs(&service, 0, u32::MAX).await?;
        let lines: Vec<&LogRecord> = records.iter().filter(|record| is_line(record)).collect();
        print_records(lines.iter().skip(lines.len().saturating_sub(limit)).copied())?;
        if follow {
            follow_from(&service, newest_seq(&records, 0)).await?;
        }
        Ok(())
    })?;
    if read.is_none() {
        writeln!(io::stderr().lock(), "No daemon is running.")?;
        return Ok(ExitCode::FAILURE);
    }
    Ok(ExitCode::SUCCESS)
}

/// Prints each record the daemon publishes after `after` until the daemon stops.
async fn follow_from(service: &sc::swarm_service::Client, mut after: u64) -> io::Result<()> {
    loop {
        tokio::time::sleep(FOLLOW_EVERY).await;
        // A failed read here means the daemon has stopped, which is where following ends.
        let Ok(more) = rpc_recent_logs(service, after, u32::MAX).await else {
            return writeln!(io::stdout().lock(), "The daemon stopped.");
        };
        print_records(more.iter().filter(|record| is_line(record)))?;
        after = newest_seq(&more, after);
    }
}

/// Returns whether `record` is a line of the log rather than the start or end of a pass.
fn is_line(record: &LogRecord) -> bool {
    record.block == LogBlock::None
}

/// Prints `records` one per line.
fn print_records<'a>(records: impl Iterator<Item = &'a LogRecord>) -> io::Result<()> {
    let mut out = io::stdout().lock();
    for record in records {
        writeln!(out, "{}", line(record))?;
    }
    Ok(())
}

/// Returns the sequence number to follow on from: the newest in `records`, printed or not, or `after` when it is newer.
fn newest_seq(records: &[LogRecord], after: u64) -> u64 {
    records.iter().map(|record| record.seq).fold(after, u64::max)
}

/// Returns `record` as `<timestamp> <verb> <sentences>`, the form `daemon.log` keeps.
fn line(record: &LogRecord) -> String {
    let body = if record.sentences.is_empty() { record.text.clone() } else { record.sentences.join(" ") };
    format!("{} {} {body}", record.timestamp, record.verb)
}

#[cfg(test)]
mod tests {
    use egregore_contracts::{LogBlock, LogRecord, LogTone};

    use super::newest_seq;

    fn record(seq: u64) -> LogRecord {
        LogRecord {
            seq,
            timestamp: "2026-12-20T20:00:00-06:00".to_owned(),
            verb: "pass".to_owned(),
            text: "pass".to_owned(),
            sentences: Vec::new(),
            tone: LogTone::Quiet,
            block: LogBlock::None,
            next_pass: None,
        }
    }

    #[test]
    fn following_starts_after_the_newest_record_even_when_none_was_printed() {
        // Setup
        let records = [record(1), record(2), record(3)];

        // Execute
        let after = newest_seq(&records, 0);

        // Assert
        assert_eq!(after, 3);
    }

    #[test]
    fn a_read_with_no_new_records_keeps_the_place_already_reached() {
        // Setup
        let nothing_new: [LogRecord; 0] = [];

        // Execute
        let after = newest_seq(&nothing_new, 7);

        // Assert
        assert_eq!(after, 7);
    }
}
