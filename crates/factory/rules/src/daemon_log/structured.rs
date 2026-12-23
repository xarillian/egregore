//! Log adapter converting typed factory [`DaemonEvent`]s into generic [`LogRecord`]s for `StructuredLog`.

use egregore_contracts::error::Result;
use egregore_contracts::{LogBlock, LogRecord, StructuredLog};

use crate::daemon_log::{DaemonEvent, Notice};

/// Log port consumed by factory workflows.
pub trait DaemonLog {
    /// Writes `event` to the daemon log.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::error::Error::Io`] if writing fails.
    fn record(&self, event: &DaemonEvent<'_>) -> Result<()>;

    /// Formats `epoch_secs` in the local time form that starts each log line.
    fn local_time(&self, epoch_secs: u64) -> String;
}

/// Adapts a generic [`StructuredLog`] (from `crates/swarm/runtime`) into a factory [`DaemonLog`].
pub struct StructuredDaemonLog<'a> {
    inner: &'a dyn StructuredLog,
}

impl<'a> StructuredDaemonLog<'a> {
    /// Wraps `inner` to accept typed [`DaemonEvent`]s.
    #[must_use]
    pub const fn new(inner: &'a dyn StructuredLog) -> Self {
        Self { inner }
    }
}

impl std::fmt::Debug for StructuredDaemonLog<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StructuredDaemonLog").field("path", &self.inner.path()).finish()
    }
}

impl DaemonLog for StructuredDaemonLog<'_> {
    fn record(&self, event: &DaemonEvent<'_>) -> Result<()> {
        let Notice { verb, tone, line } = event.notice(&|secs| self.inner.local_time(secs));
        let text = if let DaemonEvent::StartupStep { outcome: found, .. }
        | DaemonEvent::StartupWarning { warning: found } = event
        {
            (*found).to_owned()
        } else {
            line.clone()
        };
        let sentences =
            if let DaemonEvent::PassFinished { outlook, .. } = event { outlook.to_vec() } else { vec![line] };
        let (block, next_pass) = if matches!(event, DaemonEvent::PassStarted { .. }) {
            (LogBlock::PassStart, None)
        } else if let DaemonEvent::PassFinished { next_pass_at, .. } | DaemonEvent::PassFailed { next_pass_at, .. } =
            event
        {
            (LogBlock::PassEnd, next_pass_at.map(|secs| self.inner.local_time(secs)))
        } else {
            (LogBlock::None, None)
        };
        self.inner.emit(&LogRecord {
            seq: 0,
            timestamp: String::new(),
            verb: verb.to_owned(),
            text,
            sentences,
            tone,
            block,
            next_pass,
        })
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        self.inner.local_time(epoch_secs)
    }
}
