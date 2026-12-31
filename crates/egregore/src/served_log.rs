//! The daemon's own log, which its sockets serve, and what the daemon records in it while it starts.

use std::path::Path;
use std::sync::Arc;

use egregore_contracts::{LogRecord, StructuredLog};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog, StructuredDaemonLog};
use egregore_factory_rules::error::Result;
use egregore_swarm_runtime::daemon_log::{LogHub, StructuredLogWriter};
use egregore_swarm_runtime::shutdown::ShutdownSignal;

use crate::held_secrets::HeldSecrets;
use crate::key_desk::KeyDesk;
use crate::needed_secrets::SecretNeed;

/// Writes each record to `daemon.log` and to the terminal the daemon runs in, and publishes it to the subscribers of
/// `LogStream`.
pub(crate) struct ServedLog(Box<dyn StructuredLog + Send + Sync>);

impl ServedLog {
    pub(crate) fn new(writer: impl StructuredLog + Send + Sync + 'static) -> Self {
        Self(Box::new(writer))
    }

    /// Opens `daemon.log`, publishing every record into `hub`.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the log's directory cannot be created.
    pub(crate) fn open(hub: Arc<LogHub>) -> Result<Self> {
        let path = egregore_swarm_runtime::daemon_log::default_path()?;
        Ok(Self::new(StructuredLogWriter::stdout(path)?.with_hub(hub)))
    }

    pub(crate) fn structured(&self) -> &dyn StructuredLog {
        &*self.0
    }
}

impl StructuredLog for ServedLog {
    fn emit(&self, record: &LogRecord) -> Result<()> {
        self.0.emit(record)
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        self.0.local_time(epoch_secs)
    }

    fn path(&self) -> Option<&Path> {
        self.0.path()
    }
}

impl DaemonLog for ServedLog {
    fn record(&self, event: &DaemonEvent<'_>) -> Result<()> {
        StructuredDaemonLog::new(self.structured()).record(event)
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        self.0.local_time(epoch_secs)
    }
}

/// Records how the start of the daemon goes.
#[derive(Clone, Copy)]
pub(crate) struct StartLog<'a>(&'a ServedLog);

impl<'a> StartLog<'a> {
    pub(crate) const fn new(log: &'a ServedLog) -> Self {
        Self(log)
    }

    /// Records that startup step `step` finished.
    pub(crate) fn finish(self, step: &str, outcome: &str) -> Result<()> {
        self.0.record(&DaemonEvent::StartupStep { step, outcome })
    }

    pub(crate) fn warn(self, warning: &str) -> Result<()> {
        self.0.record(&DaemonEvent::StartupWarning { warning })
    }

    /// Reads what `needs` name into `secrets`, once the window has asked the operator to unlock each password manager
    /// that is locked. Returns a warning for each password manager that failed. A stop that `shutdown` carries ends the
    /// questions.
    pub(crate) fn read_secrets(
        self,
        secrets: &HeldSecrets,
        needs: &[SecretNeed],
        desk: &KeyDesk,
        shutdown: &ShutdownSignal,
    ) -> Result<Vec<String>> {
        for locked in secrets.locked(needs) {
            desk.ask_in_window(locked.manager, shutdown);
            if shutdown.requested() {
                return Ok(Vec::new());
            }
            let is_locked = locked.secrets.iter().any(|secret| secrets.why_unread(*secret).is_some());
            self.finish(locked.manager.as_str(), if is_locked { "stayed locked" } else { "unlocked" })?;
        }
        Ok(secrets.read(needs))
    }
}
