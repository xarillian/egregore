//! Launcher that readies a Strata server before handing a pi launch on its model to the real launcher.

use std::fmt;

use egregore_config::strata::{StrataModel, strata_model_for};
use egregore_contracts::error::Result;
use egregore_contracts::{AeonLaunchSpec, AgentLaunchSpec, HarnessLauncher, LaunchOutcome, NamedTab, TerminalInfo};

use super::StrataServer;

/// Wraps a launcher so a pi agent or aeon on a `[strata."<model>"]` model launches only once its server serves it.
///
/// A refusal is an error rather than [`LaunchOutcome::RateLimited`], so the daemon logs it and starts no cooldown.
pub struct StrataLauncher<'a> {
    inner: &'a dyn HarnessLauncher,
    entries: Vec<StrataModel>,
    server: StrataServer,
}

impl<'a> StrataLauncher<'a> {
    /// Returns a launcher that readies `entries` through `server` before delegating to `inner`.
    #[must_use]
    pub fn new(inner: &'a dyn HarnessLauncher, entries: Vec<StrataModel>, server: StrataServer) -> Self {
        Self { inner, entries, server }
    }

    fn ready(&self, harness: &str, model: &str) -> Result<()> {
        match strata_model_for(&self.entries, harness, model) {
            Some(entry) => self.server.ensure_ready(entry),
            None => Ok(()),
        }
    }
}

impl fmt::Debug for StrataLauncher<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StrataLauncher").field("entries", &self.entries).field("server", &self.server).finish()
    }
}

impl HarnessLauncher for StrataLauncher<'_> {
    fn list_terminals(&self) -> Result<Vec<TerminalInfo>> {
        self.inner.list_terminals()
    }

    fn launch(&self, spec: &AgentLaunchSpec) -> Result<LaunchOutcome> {
        self.ready(&spec.harness, &spec.model)?;
        self.inner.launch(spec)
    }

    fn launch_aeon(&self, spec: &AeonLaunchSpec) -> Result<LaunchOutcome> {
        self.ready(&spec.harness, &spec.model)?;
        self.inner.launch_aeon(spec)
    }

    fn send(&self, address: &str, text: &str) -> Result<()> {
        self.inner.send(address, text)
    }

    fn kill_and_remove(&self, address: &str) -> Result<()> {
        self.inner.kill_and_remove(address)
    }

    fn finished_at(&self, address: &str) -> Result<Option<u64>> {
        self.inner.finished_at(address)
    }

    fn name_pending_tabs(&self, terminals: &[TerminalInfo]) -> Result<Vec<NamedTab>> {
        self.inner.name_pending_tabs(terminals)
    }
}
