//! A launcher over terminals that a test sets.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use egregore_contracts::{
    AeonLaunchSpec, AgentLaunchSpec, AgentSession, HarnessLauncher, LaunchOutcome, NamedTab, TerminalActivity,
    TerminalInfo,
};
use egregore_factory_rules::error::{Error, Result};

pub(crate) fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A launcher whose terminals a test sets, and which keeps each message it was asked to send.
#[derive(Default)]
pub(crate) struct FakeTerminals {
    terminals: Vec<TerminalInfo>,
    /// How often the terminals were asked for.
    pub(crate) listed: AtomicUsize,
    /// Whether the next lists fail.
    pub(crate) down: AtomicBool,
    sent: Mutex<Vec<(String, String)>>,
    /// The address whose terminal takes no message.
    pub(crate) refused: Mutex<Option<String>>,
}

impl FakeTerminals {
    pub(crate) fn holding(terminals: &[(&str, &str)]) -> Self {
        let terminals = terminals
            .iter()
            .map(|(name, state)| TerminalInfo {
                address: format!("address of {name}"),
                name: Some((*name).to_owned()),
                cwd: PathBuf::new(),
                status_state: (*state).to_owned(),
                labels: BTreeMap::new(),
                activity: TerminalActivity::default(),
            })
            .collect();
        Self::with(terminals)
    }

    pub(crate) const fn with(terminals: Vec<TerminalInfo>) -> Self {
        Self {
            terminals,
            listed: AtomicUsize::new(0),
            down: AtomicBool::new(false),
            sent: Mutex::new(Vec::new()),
            refused: Mutex::new(None),
        }
    }

    /// Returns the address of each message sent, and forgets the messages.
    pub(crate) fn heard(&self) -> Vec<(String, String)> {
        std::mem::take(&mut *locked(&self.sent))
    }
}

impl HarnessLauncher for FakeTerminals {
    fn list_terminals(&self) -> Result<Vec<TerminalInfo>> {
        self.listed.fetch_add(1, Ordering::Relaxed);
        if self.down.load(Ordering::Relaxed) {
            return Err(Error::Config("hc does not answer".to_owned()));
        }
        Ok(self.terminals.clone())
    }

    fn launch(&self, _: &AgentLaunchSpec) -> Result<LaunchOutcome> {
        Err(Error::Config("this fake launches nothing".to_owned()))
    }

    fn launch_aeon(&self, _: &AeonLaunchSpec) -> Result<LaunchOutcome> {
        Err(Error::Config("this fake launches nothing".to_owned()))
    }

    fn send(&self, address: &str, text: &str) -> Result<()> {
        if locked(&self.refused).as_deref() == Some(address) {
            return Err(Error::Config(format!("{address} holds an unsent draft")));
        }
        locked(&self.sent).push((address.to_owned(), text.to_owned()));
        Ok(())
    }

    fn kill_and_remove(&self, _: &str) -> Result<()> {
        Ok(())
    }

    fn finished_at(&self, _: &str) -> Result<Option<u64>> {
        Ok(None)
    }

    fn last_message(&self, _: &AgentSession) -> Result<Option<String>> {
        Ok(None)
    }

    fn name_pending_tabs(&self, _: &[TerminalInfo]) -> Result<Vec<NamedTab>> {
        Ok(Vec::new())
    }
}
