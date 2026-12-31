//! Readies the local servers of the archons' models while the archons on other models go on.

use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::thread;
use std::time::Duration;

use egregore_contracts::{Error, Result};
use egregore_factory_rules::strata::StrataModel;
use egregore_swarm_runtime::strata::StrataServer;

/// How long a caller waits for a server. One that already runs answers within it.
const PATIENCE: Duration = Duration::from_secs(1);

/// The local servers that archons run on.
pub(crate) struct LocalModels {
    server: StrataServer,
    /// The checks that outlasted their caller, by model.
    checks: BTreeMap<String, Receiver<Result<()>>>,
}

impl LocalModels {
    pub(crate) const fn new(server: StrataServer) -> Self {
        Self { server, checks: BTreeMap::new() }
    }

    /// Returns whether the server of `entry` serves its model. Starts one that is down on a thread of its own, and returns
    /// `false` until it is up. The caller asks again.
    ///
    /// # Errors
    ///
    /// Returns an error when the server does not start, serves another model, or takes too long.
    pub(crate) fn is_ready(&mut self, entry: &StrataModel) -> Result<bool> {
        let check = match self.checks.remove(&entry.model) {
            Some(running) => running,
            None => self.check(entry)?,
        };
        match check.recv_timeout(PATIENCE) {
            Ok(checked) => checked.map(|()| true),
            Err(RecvTimeoutError::Timeout) => {
                self.checks.insert(entry.model.clone(), check);
                Ok(false)
            }
            Err(RecvTimeoutError::Disconnected) => {
                Err(Error::Config(format!("strata {}: the check of its server ended early", entry.model)))
            }
        }
    }

    /// Returns whether a server that a caller asked for is not up yet.
    pub(crate) fn is_starting(&self) -> bool {
        !self.checks.is_empty()
    }

    fn check(&self, entry: &StrataModel) -> Result<Receiver<Result<()>>> {
        let (checked, check) = channel();
        let (server, entry) = (self.server.clone(), entry.clone());
        thread::Builder::new().name("egregore-local-model".to_owned()).spawn(move || {
            // Nobody asks any more once the daemon ends.
            drop(checked.send(server.ensure_ready(&entry)));
        })?;
        Ok(check)
    }
}
