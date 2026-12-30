//! Serves `keys.sock`, where egregore's window sees which keys the machine has, changes them, and unlocks a password
//! manager. No answer holds the value of a key.
//!
//! The socket opens before the daemon reads its secrets, since the window answers for the operator during that step.
//! Neither a servitor's sandbox nor the aeon's `swarm.sock` reaches it, because a password passes through it.

mod changes;
mod rows;
mod server;

use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::Duration;

use egregore_contracts::keys::{KeyPage, Password, PasswordManager, Unlocking};
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::secrets::Secret;
use egregore_swarm_runtime::shutdown::ShutdownSignal;

use self::changes::Undoable;
use self::rows::Seen;
pub(crate) use self::server::KeyDeskHost;
use crate::held_secrets::HeldSecrets;
use crate::live_machine::Live;
use crate::needed_secrets::SecretNeed;

/// How often a start that waits for the window checks whether the operator answered or egregore was asked to stop.
const ANSWER_CHECK: Duration = Duration::from_millis(50);

type Hook = Box<dyn Fn() + Send + Sync>;

/// The daemon's keys as the window handles them.
pub(crate) struct KeyDesk {
    secrets: Arc<HeldSecrets>,
    config: Live<DaemonConfig>,
    needs: Live<Vec<SecretNeed>>,
    /// Returns whether the operator's `gh` login gives the GitHub token.
    uses_gh_login: Box<dyn Fn() -> bool + Send + Sync>,
    /// The password manager that the start waits for.
    request: Mutex<Option<PasswordManager>>,
    undoable: Mutex<Option<Undoable>>,
    seen: Mutex<Seen>,
    /// Notified when a lookup of the rows ends.
    looked: Condvar,
    /// Asks for a pass, so that a changed key takes effect now. Unset during the start.
    request_pass: OnceLock<Hook>,
}

impl KeyDesk {
    pub(crate) fn new(
        secrets: Arc<HeldSecrets>,
        config: Live<DaemonConfig>,
        needs: Live<Vec<SecretNeed>>,
        uses_gh_login: Box<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        Self {
            secrets,
            config,
            needs,
            uses_gh_login,
            request: Mutex::default(),
            undoable: Mutex::default(),
            seen: Mutex::default(),
            looked: Condvar::new(),
            request_pass: OnceLock::new(),
        }
    }

    /// Calls `request_pass` after every change from here on.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when the desk already has one.
    pub(crate) fn set_request_pass(&self, request_pass: Hook) -> Result<()> {
        let taken = |_hook| Error::Config("the key desk already asks for passes".to_owned());
        self.request_pass.set(request_pass).map_err(taken)
    }

    /// Has the window ask the operator to unlock `manager`, and waits until it is unlocked or skipped, or until
    /// `shutdown` asks for a stop.
    pub(crate) fn ask_in_window(&self, manager: PasswordManager, shutdown: &ShutdownSignal) {
        *self.requested() = Some(manager);
        while *self.requested() == Some(manager) && !shutdown.requested() {
            thread::sleep(ANSWER_CHECK);
        }
        *self.requested() = None;
    }

    fn page(self: &Arc<Self>) -> KeyPage {
        KeyPage { rows: self.rows(), request: *self.requested(), change: self.change_to_undo() }
    }

    fn unlock(&self, manager: PasswordManager, typed: &Password) -> Unlocking {
        let unlocking = self.secrets.change().unlock(manager, typed, &self.needs.current());
        if unlocking == Unlocking::Unlocked {
            self.end_request(manager);
            self.use_changed_keys();
        }
        unlocking
    }

    fn skip(&self, manager: PasswordManager) {
        self.secrets.change().skip(manager, &self.needs.current());
        self.end_request(manager);
    }

    fn end_request(&self, manager: PasswordManager) {
        let mut request = self.requested();
        if *request == Some(manager) {
            *request = None;
        }
    }

    fn use_changed_keys(&self) {
        if let Some(request_pass) = self.request_pass.get() {
            request_pass();
        }
    }

    fn requested(&self) -> std::sync::MutexGuard<'_, Option<PasswordManager>> {
        self.request.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Returns the secret that the window calls `name`.
fn named(name: &str) -> Result<Secret> {
    Secret::named(name).ok_or_else(|| Error::Validation(format!("egregore reads no key named {name}")))
}

// The fake keyring takes the arguments of the Linux program.
#[cfg(test)]
#[cfg(not(target_os = "macos"))]
mod tests;
