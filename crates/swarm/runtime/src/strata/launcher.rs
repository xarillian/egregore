//! Launcher that readies a Strata server before handing a pi launch on its model to the real launcher.

use std::fmt;

use egregore_config::strata::{StrataModel, strata_model_for};
use egregore_contracts::error::Result;
use egregore_contracts::{
    AeonLaunchSpec, AgentLaunchSpec, AgentSession, HarnessLauncher, LaunchOutcome, NamedTab, TerminalInfo,
};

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

    fn last_message(&self, session: &AgentSession) -> Result<Option<String>> {
        self.inner.last_message(session)
    }

    fn name_pending_tabs(&self, terminals: &[TerminalInfo]) -> Result<Vec<NamedTab>> {
        self.inner.name_pending_tabs(terminals)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use egregore_contracts::error::Result;
    use egregore_contracts::{
        AeonLaunchSpec, AgentLaunchSpec, AgentSession, HarnessCommandBuilder, HarnessLauncher as _, UsageLimit,
    };

    use super::{StrataLauncher, StrataServer};
    use crate::herdr::HerdrAdapter;

    /// Reads the same last message in every session, with the session's ID.
    #[derive(Debug)]
    struct LastMessage;

    impl HarnessCommandBuilder for LastMessage {
        fn preflight(&self) -> Result<()> {
            Ok(())
        }

        fn build_agent_command(&self, _: &AgentLaunchSpec) -> Result<Vec<String>> {
            Ok(Vec::new())
        }

        fn build_aeon_command(&self, _: &AeonLaunchSpec) -> Result<Vec<String>> {
            Ok(Vec::new())
        }

        fn looks_rate_limited(&self, _: &str) -> bool {
            false
        }

        fn usage_limit_on_screen(&self, _: &str, _: u64) -> Option<UsageLimit> {
            None
        }

        fn last_message(&self, session: &AgentSession) -> Result<Option<String>> {
            Ok(Some(format!("on it in {}", session.session_id)))
        }
    }

    fn session() -> AgentSession {
        AgentSession { harness: "pi".to_owned(), session_id: "s1".to_owned(), transcript: PathBuf::from("/s1.jsonl") }
    }

    #[test]
    fn a_finish_time_and_a_last_message_come_from_the_launcher_inside() {
        // Setup
        let dir = std::env::temp_dir().join(format!("eg-strata-finished-{}", std::process::id()));
        let hc = dir.join("hc");
        let script = "#!/bin/sh\necho '{\"address\":\"t1\",\"finished_ms\":7000}'\n";
        egregore_test_support::write_executable(&hc, script).expect("fake hc");
        let inner = HerdrAdapter::with_bin(hc.to_string_lossy().into_owned(), Duration::ZERO, Duration::ZERO)
            .with_command_builder(Arc::new(LastMessage));
        let server = StrataServer::new(dir.clone(), "pi", dir.clone(), Duration::ZERO, || Ok(0));
        let launcher = StrataLauncher::new(&inner, Vec::new(), server);

        // Execute
        let finished_at = launcher.finished_at("t1");
        let last_message = launcher.last_message(&session());

        // Assert
        assert_eq!(finished_at.expect("finished_at"), Some(7));
        assert_eq!(last_message.expect("last_message").as_deref(), Some("on it in s1"));
        drop(std::fs::remove_dir_all(&dir));
    }
}
