//! Pure-RAM runtime state for `swarm` (zero SQLite tables).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use egregore_contracts::{ActivityMark, DaemonPollingState, Error, HeldMessage, RepoId, Result, SwarmRuntimeState};

use crate::mailbox::Mailbox;

#[derive(Debug, Default)]
struct Inner {
    polling: DaemonPollingState,
    /// Whether something asked for a pass that has not started yet.
    pass_requested: bool,

    activity: Vec<ActivityMark>,
    mailbox: Mailbox,
    /// When each harness leaves cooldown, in epoch seconds.
    harness_cooldowns: BTreeMap<String, u64>,
    /// When each `(harness, model)` leaves cooldown, in epoch seconds.
    model_cooldowns: BTreeMap<(String, String), u64>,
}

/// Thread-safe in-memory store holding ephemeral swarm state served over Cap'n Proto RPC.
#[derive(Debug, Clone, Default)]
pub struct InMemorySwarmState {
    inner: Arc<Mutex<Inner>>,
}

impl InMemorySwarmState {
    /// Creates an empty in-memory state defaulting to [`DaemonPollingState::Polling`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Inner>> {
        self.inner.lock().map_err(|err| Error::Ipc(format!("swarm state lock poisoned: {err}")))
    }

    /// Returns the current polling state.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn polling_state(&self) -> Result<DaemonPollingState> {
        Ok(self.lock()?.polling)
    }

    /// Updates the current polling state.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn set_polling_state(&self, state: DaemonPollingState) -> Result<()> {
        self.lock()?.polling = state;
        Ok(())
    }

    /// Asks for a pass as soon as the loop can start one.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn request_pass(&self) -> Result<()> {
        self.lock()?.pass_requested = true;
        Ok(())
    }

    /// Returns whether a requested pass has yet to start.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn pass_requested(&self) -> Result<bool> {
        Ok(self.lock()?.pass_requested)
    }

    /// Marks the requested pass, if any, as started.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn start_requested_pass(&self) -> Result<()> {
        self.lock()?.pass_requested = false;
        Ok(())
    }
}

impl SwarmRuntimeState for InMemorySwarmState {
    fn load_agent_activity(&self) -> Result<Vec<ActivityMark>> {
        let mut marks = self.lock()?.activity.clone();
        marks.sort_by(|a, b| a.terminal.cmp(&b.terminal));
        Ok(marks)
    }

    fn save_agent_activity(&self, marks: &[ActivityMark]) -> Result<()> {
        self.lock()?.activity = marks.to_vec();
        Ok(())
    }

    fn replace_held_messages(&self, repo: &RepoId, held: &[HeldMessage], at_epoch_secs: u64) -> Result<()> {
        self.lock()?.mailbox.replace(repo, held, at_epoch_secs);
        Ok(())
    }

    fn held_messages(&self, repo: &RepoId) -> Result<Vec<(HeldMessage, u64)>> {
        Ok(self.lock()?.mailbox.for_repo(repo))
    }

    fn is_harness_in_cooldown(&self, harness: &str, now_epoch_secs: u64) -> Result<bool> {
        Ok(self.lock()?.harness_cooldowns.get(harness).is_some_and(|until| *until > now_epoch_secs))
    }

    fn set_harness_cooldown(&self, harness: &str, until_epoch_secs: u64) -> Result<()> {
        self.lock()?.harness_cooldowns.insert(harness.to_owned(), until_epoch_secs);
        Ok(())
    }

    fn is_model_in_cooldown(&self, harness: &str, model: &str, now_epoch_secs: u64) -> Result<bool> {
        Ok(self
            .lock()?
            .model_cooldowns
            .get(&(harness.to_owned(), model.to_owned()))
            .is_some_and(|until| *until > now_epoch_secs))
    }

    fn set_model_cooldown(&self, harness: &str, model: &str, until_epoch_secs: u64) -> Result<()> {
        self.lock()?.model_cooldowns.insert((harness.to_owned(), model.to_owned()), until_epoch_secs);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use egregore_contracts::{ActivityMark, DaemonPollingState, HeldMessage, RepoId, SwarmRuntimeState};

    use super::InMemorySwarmState;

    #[test]
    fn tracks_activity_cooldowns_polling_and_held_messages_in_memory() {
        // Setup
        let state = InMemorySwarmState::new();
        let mark = ActivityMark {
            terminal: "t1".to_owned(),
            state: "working".to_owned(),
            status_message: Some("Running".to_owned()),
            foreground: None,
            since: 10,
        };
        let held = HeldMessage { terminal: "t2".to_owned(), about: "CI".to_owned(), reason: "full".to_owned() };
        let repo = RepoId::parse("acme/app").expect("repo");

        // Execute
        state.save_agent_activity(std::slice::from_ref(&mark)).expect("save activity");
        state.set_harness_cooldown("claude", 200).expect("harness cooldown");
        state.set_model_cooldown("pi", "local", 300).expect("model cooldown");
        state.replace_held_messages(&repo, std::slice::from_ref(&held), 50).expect("hold");
        state.set_polling_state(DaemonPollingState::Paused).expect("pause");

        // Assert
        assert_eq!(state.load_agent_activity().expect("load"), [mark]);
        assert!(state.is_harness_in_cooldown("claude", 150).expect("cooling"));
        assert!(!state.is_harness_in_cooldown("claude", 250).expect("expired"));
        assert!(state.is_model_in_cooldown("pi", "local", 250).expect("cooling"));
        assert_eq!(state.held_messages(&repo).expect("held"), [(held, 50)]);
        assert_eq!(state.polling_state().expect("polling"), DaemonPollingState::Paused);
    }
}
