//! `egregore daemon stop` and `egregore daemon log`: act on the daemon that serves `swarm.sock`.

use std::io::{self, Write as _};
use std::process::ExitCode;
use std::time::Duration;

use clap::Args;

use egregore_contracts::LogRecord;
use egregore_contracts::swarm_capnp as sc;
use egregore_contracts::xdg::runtime_socket_path;
use egregore_factory_rules::error::Result;
use egregore_swarm_server::{rpc_recent_logs, rpc_request_shutdown};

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

/// Asks the running daemon to stop, as `q` in its interface does.
///
/// # Errors
///
/// Returns an error when the runtime socket path cannot be resolved or the daemon refuses the request.
pub(crate) fn handle_stop() -> Result<ExitCode> {
    let swarm = runtime_socket_path("swarm")?;
    let asked =
        call_if_live::<sc::swarm_service::Client, _>(
            &swarm,
            |service| async move { rpc_request_shutdown(&service).await },
        )?;
    let message = match asked {
        Some(()) => "Asked the daemon to stop. It finishes the step in progress first.",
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
    let swarm = runtime_socket_path("swarm")?;
    let (limit, follow) = (args.limit, args.follow);
    let read = call_if_live::<sc::swarm_service::Client, _>(&swarm, |service| async move {
        let records = rpc_recent_logs(&service, 0, u32::MAX).await?;
        let after = print_records(records.iter().skip(records.len().saturating_sub(limit)))?;
        if follow {
            follow_from(&service, after).await?;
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
        after = print_records(more.iter())?.max(after);
    }
}

/// Prints `records` one per line and returns the last sequence number printed, or 0 for none.
fn print_records<'a>(records: impl Iterator<Item = &'a LogRecord>) -> io::Result<u64> {
    let mut out = io::stdout().lock();
    let mut last = 0;
    for record in records {
        writeln!(out, "{}", line(record))?;
        last = record.seq;
    }
    Ok(last)
}

/// Returns `record` as `<timestamp> <verb> <sentences>`, the form `daemon.log` keeps.
fn line(record: &LogRecord) -> String {
    let body = if record.sentences.is_empty() { record.text.clone() } else { record.sentences.join(" ") };
    format!("{} {} {body}", record.timestamp, record.verb)
}
