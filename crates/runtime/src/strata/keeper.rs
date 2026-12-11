//! Stops the Strata servers that egregore started once no agent uses them, so a server does not hold the GPU after
//! its last pi agent.

use std::fmt;
use std::time::Duration;

use egregore_domain::daemon_log::DaemonEvent;
use egregore_domain::error::Result;
use egregore_domain::ports::{DaemonLog, HarnessLauncher};
use egregore_domain::strata::StrataModel;

use super::{StrataServer, Tended, Tending};
use crate::shutdown::ShutdownSignal;

/// Why the daemon tends its Strata servers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Occasion {
    /// A daemon is starting, and a daemon that stopped without cleaning up may have left a server running.
    Startup,
    /// The daemon is running, and a server stops once it has gone unused for its `idle_stop_minutes`.
    Idle,
    /// The daemon is stopping.
    Shutdown,
}

impl Occasion {
    const fn tending(self) -> Tending {
        match self {
            Self::Idle => Tending::WhenIdle,
            Self::Startup | Self::Shutdown => Tending::Now,
        }
    }

    fn stop_reason(self, entry: &StrataModel) -> String {
        match self {
            Self::Startup => "a daemon that stopped without cleaning up left it running".to_owned(),
            Self::Idle => format!("no agent used it for {} minutes", entry.idle_stop_minutes),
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

    /// Tends every server egregore started once. Logs each server it stops or fails to stop, and on startup or
    /// shutdown each server it leaves running.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_domain::error::Error::Io`] when a marker file cannot be read or the log cannot be written.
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
            Err(err) => return self.leave_all(&started, occasion, &format!("listing agent terminals failed: {err}")),
        };
        for entry in started {
            match self.server.tend(entry, &terminals, occasion.tending()) {
                Ok(Tended::Stopped) => {
                    let reason = occasion.stop_reason(entry);
                    self.log.record(&DaemonEvent::StrataServerStopped { model: &entry.model, reason: &reason })?;
                }
                Ok(Tended::InUse(users)) => self.leave(entry, occasion, &using(&users))?,
                Ok(Tended::NoStopCommand) => {
                    let reason = format!("its [strata.\"{}\"] table sets no stop command", entry.model);
                    self.leave(entry, occasion, &reason)?;
                }
                Ok(Tended::LeftAlone) => {}
                Err(err) => self
                    .log
                    .record(&DaemonEvent::StrataServerStopFailed { model: &entry.model, error: &err.to_string() })?,
            }
        }
        Ok(())
    }

    /// Tends the servers every `every` until `shutdown` is requested.
    ///
    /// # Errors
    ///
    /// Returns the first error [`Self::tend`] returns.
    pub fn keep(&self, shutdown: &ShutdownSignal, every: Duration) -> Result<()> {
        loop {
            shutdown.sleep(every);
            if shutdown.requested() {
                return Ok(());
            }
            self.tend(Occasion::Idle)?;
        }
    }

    /// Logs that a running daemon keeps a server, which matters only when it would otherwise have stopped it now.
    fn leave(&self, entry: &StrataModel, occasion: Occasion, reason: &str) -> Result<()> {
        if occasion == Occasion::Idle {
            return Ok(());
        }
        self.log.record(&DaemonEvent::StrataServerLeftRunning { model: &entry.model, reason })
    }

    fn leave_all(&self, entries: &[&StrataModel], occasion: Occasion, reason: &str) -> Result<()> {
        entries.iter().try_for_each(|entry| self.leave(entry, occasion, reason))
    }
}

/// Returns why a server stays: the terminals that run on its model.
fn using(users: &[String]) -> String {
    match users {
        [only] => format!("terminal {only} runs on its model"),
        _ => format!("terminals {} run on its model", users.join(", ")),
    }
}
