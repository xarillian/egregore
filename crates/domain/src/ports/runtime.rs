//! Process runtime ports: sleep inhibition and daemon logging.

use std::path::Path;

pub use egregore_contracts::ScanFailure;

use crate::daemon_log::DaemonEvent;
use crate::error::Result;

/// OS power-management inhibitor preventing idle/lid-close sleep while coding agents are active.
pub trait SleepInhibitor {
    /// Acquires (or keeps holding) the sleep inhibitor with human-readable `reason`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Io`] if the platform inhibitor command fails to spawn.
    fn acquire(&mut self, reason: &str) -> Result<()>;

    /// Releases the sleep inhibitor if currently held.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Io`] if releasing or reaping the inhibitor fails.
    fn release(&mut self) -> Result<()>;

    /// Returns whether the sleep inhibitor is currently active.
    fn is_active(&self) -> bool;
}

/// Log the daemon writes as it acts and observes: one timestamped line per event in `daemon.log`.
pub trait DaemonLog {
    /// Writes `event` to `daemon.log` as one line that starts with the current local time.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Io`] if the line cannot be written.
    fn record(&self, event: &DaemonEvent<'_>) -> Result<()>;

    /// Formats `epoch_secs` in the local time form that starts each `daemon.log` line.
    fn local_time(&self, epoch_secs: u64) -> String;

    /// Returns the path of `daemon.log`, or `None` when this log writes to the console alone.
    fn path(&self) -> Option<&Path>;
}
