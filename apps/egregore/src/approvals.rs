//! Connects the servitor sandbox to the board. The files an agent may change beyond the guardrails are the ones the
//! operator approved on its threads, and an approval restarts the agent so its new sandbox mounts them writable.

use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use egregore_divining_store::DiviningStore;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::LaunchOutcome;
use egregore_swarm_runtime::herdr::HerdrAdapter;
use egregore_swarm_runtime::sandbox::{Sandbox, SandboxHost};
use egregore_swarm_server::RestartHook;

/// Returns the sandbox servitors run in on `host`, granting each the files approved on its threads in `db_path`.
///
/// # Errors
///
/// Returns an error if `egregore.db` cannot be opened.
pub(crate) fn servitor_sandbox(host: SandboxHost, db_path: &Path) -> Result<Sandbox> {
    let store = Mutex::new(DiviningStore::open(db_path)?);
    Ok(Sandbox::new(host, move |agent| {
        let store = store.lock().map_err(|err| Error::Config(err.to_string()))?;
        Ok(store.approved_files(agent)?.into_iter().collect())
    }))
}

/// Returns the hook that restarts a servitor through the launcher `restarter` holds once the daemon has built it.
pub(crate) fn restart_hook(restarter: Arc<OnceLock<HerdrAdapter>>) -> RestartHook {
    Arc::new(move |agent, message| {
        let herdr = restarter
            .get()
            .ok_or_else(|| Error::Config("agents cannot restart before the daemon has a launcher".to_owned()))?;
        match herdr.restart(agent, message)? {
            LaunchOutcome::Launched { .. } => Ok(()),
            LaunchOutcome::RateLimited { reason } => Err(Error::Config(format!("{agent} did not restart: {reason}"))),
        }
    })
}
