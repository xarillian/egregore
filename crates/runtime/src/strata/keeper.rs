//! Stops the Strata servers that egregore started once no agent uses them, so a server does not hold the GPU after
//! its last pi agent.

use std::fmt;
use std::io::{self, Write as _};
use std::time::Duration;

use egregore_domain::daemon_log::DaemonEvent;
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{DaemonLog, HarnessLauncher, TerminalInfo};
use egregore_domain::strata::StrataModel;

use super::{StrataServer, Tended, Tending};

/// Why the daemon tends its Strata servers.
///
/// Only a looping daemon's shutdown stops a server at once. On every other occasion a server stops only once it has
/// gone unused for its `idle_stop_minutes`, because another daemon may hold it, or a launch may have readied it for a
/// pi terminal that does not exist yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Occasion {
    /// A daemon is starting.
    Startup,
    /// A looping daemon is running.
    Idle,
    /// A `--once` run is exiting.
    OnceExit,
    /// A looping daemon is stopping.
    Shutdown,
}

impl Occasion {
    const fn tending(self) -> Tending {
        match self {
            Self::Startup | Self::Idle | Self::OnceExit => Tending::WhenIdle,
            Self::Shutdown => Tending::Now,
        }
    }

    fn stop_reason(self, entry: &StrataModel) -> String {
        match self {
            Self::Startup | Self::Idle | Self::OnceExit => {
                format!("no agent used it for {} minutes", entry.idle_stop_minutes)
            }
            Self::Shutdown => "the daemon is stopping".to_owned(),
        }
    }
}

/// Tends the servers behind a machine's `[strata."<model>"]` tables, reading agent terminals from a launcher and
/// writing what it does to the daemon log.
pub struct StrataKeeper<'a, L, G> {
    server: &'a StrataServer,
    entries: &'a [StrataModel],
    launcher: &'a L,
    log: &'a G,
}

impl<L, G> fmt::Debug for StrataKeeper<'_, L, G> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StrataKeeper").field("server", &self.server).field("entries", &self.entries).finish()
    }
}

impl<'a, L: HarnessLauncher, G: DaemonLog> StrataKeeper<'a, L, G> {
    /// Returns a keeper for `entries` that stops servers through `server`.
    #[must_use]
    pub const fn new(server: &'a StrataServer, entries: &'a [StrataModel], launcher: &'a L, log: &'a G) -> Self {
        Self { server, entries, launcher, log }
    }

    /// Tends every server egregore started once. Logs each server it stops or fails to stop, and outside the running
    /// daemon's rounds each server it leaves running. A failed log line does not keep it from tending the servers after
    /// it.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_domain::error::Error::Io`] when a marker file cannot be read, or the first log line that
    /// cannot be written.
    pub fn tend(&self, occasion: Occasion) -> Result<()> {
        let mut started = Vec::new();
        for entry in self.entries {
            if self.server.started_by_egregore(entry)? {
                started.push(entry);
            }
        }
        if started.is_empty() {
            return Ok(());
        }
        let terminals = match self.launcher.list_terminals() {
            Ok(terminals) => terminals,
            Err(err) => {
                let reason = format!("listing agent terminals failed: {err}");
                return first_error(started.iter().map(|entry| self.leave(entry, occasion, &reason)));
            }
        };
        first_error(started.iter().map(|entry| self.tend_one(entry, &terminals, occasion)))
    }

    /// Tends the servers every `every`, sleeping with `sleep`, while `keep_running` returns true. A failed round
    /// goes to the daemon log, or to stderr when the log fails, and the next round runs as usual.
    pub fn keep(&self, every: Duration, sleep: impl Fn(Duration), keep_running: impl Fn() -> bool) {
        loop {
            sleep(every);
            if !keep_running() {
                return;
            }
            if let Err(err) = self.tend(Occasion::Idle) {
                self.report(&err);
            }
        }
    }

    fn tend_one(&self, entry: &StrataModel, terminals: &[TerminalInfo], occasion: Occasion) -> Result<()> {
        match self.server.tend(entry, terminals, occasion.tending()) {
            Ok(Tended::Stopped) => {
                let reason = occasion.stop_reason(entry);
                self.log.record(&DaemonEvent::StrataServerStopped { model: &entry.model, reason: &reason })
            }
            Ok(Tended::InUse(users)) => self.leave(entry, occasion, &using(&users)),
            Ok(Tended::NoStopCommand) => {
                let reason = format!("its [strata.\"{}\"] table sets no stop command", entry.model);
                self.leave(entry, occasion, &reason)
            }
            Ok(Tended::LeftAlone) => Ok(()),
            Err(err) => {
                self.log.record(&DaemonEvent::StrataServerStopFailed { model: &entry.model, error: &err.to_string() })
            }
        }
    }

    fn report(&self, err: &Error) {
        let event = DaemonEvent::CallFailed { repo: None, call: "tend Strata servers", error: err };
        if let Err(log_err) = self.log.record(&event) {
            // The daemon log itself failed, so stderr is the only remaining channel.
            drop(writeln!(io::stderr().lock(), "Daemon log write failed: {log_err}"));
        }
    }

    /// Logs that a running daemon keeps a server, which matters only when it would otherwise have stopped it now.
    fn leave(&self, entry: &StrataModel, occasion: Occasion, reason: &str) -> Result<()> {
        if occasion == Occasion::Idle {
            return Ok(());
        }
        self.log.record(&DaemonEvent::StrataServerLeftRunning { model: &entry.model, reason })
    }
}

/// Returns the first error among `results` once every one has run.
fn first_error(results: impl Iterator<Item = Result<()>>) -> Result<()> {
    results.fold(Ok(()), Result::and)
}

/// Returns why a server stays: the terminals that run on its model.
fn using(users: &[String]) -> String {
    match users {
        [only] => format!("terminal {only} runs on its model"),
        _ => format!("terminals {} run on its model", users.join(", ")),
    }
}
