//! Strata servers that serve a pi agent's local model: started on demand, checked before every pi launch on them.

mod catalog;
mod launcher;
mod meminfo;
mod pi_models;
mod probe;
mod process;

use std::fs::{self, File};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use egregore_domain::error::{Error, Result};
use egregore_domain::strata::{Readiness, StrataModel};

pub use launcher::StrataLauncher;
pub use meminfo::mem_available_gib;
pub use probe::probe_models;

use crate::{encode_path_segment, xdg_path};

/// Starts and checks the Strata servers behind `[strata."<model>"]` tables, one entry at a time across egregore processes.
#[derive(Debug, Clone)]
pub struct StrataServer {
    lock_dir: PathBuf,
    pi_bin: String,
    pi_agent_dir: PathBuf,
    poll_interval: Duration,
    mem_available_gib: fn() -> Result<u64>,
}

impl StrataServer {
    /// Returns a server keeping its locks and logs in `lock_dir`, listing models with `pi_bin` and registering them
    /// in `pi_agent_dir`, checking readiness every `poll_interval`, and reading host RAM with `mem_available_gib`.
    #[must_use]
    pub fn new(
        lock_dir: PathBuf,
        pi_bin: impl Into<String>,
        pi_agent_dir: PathBuf,
        poll_interval: Duration,
        mem_available_gib: fn() -> Result<u64>,
    ) -> Self {
        Self { lock_dir, pi_bin: pi_bin.into(), pi_agent_dir, poll_interval, mem_available_gib }
    }

    /// Returns the server this machine uses: locks under `$XDG_STATE_HOME/egregore/strata`, `pi` from `PATH` with
    /// its agent directory (`PI_CODING_AGENT_DIR`, else `~/.pi/agent`), and `/proc/meminfo`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when neither `XDG_STATE_HOME` nor `HOME` is set.
    pub fn for_machine() -> Result<Self> {
        let lock_dir = xdg_path("XDG_STATE_HOME", &[".local", "state"], "strata", "Strata server locks")?;
        Ok(Self::new(lock_dir, "pi", pi_agent_dir()?, Duration::from_secs(1), mem_available_gib))
    }

    /// Makes sure `entry`'s server serves its model and pi lists it, starting the server when nothing listens.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] naming the entry when host RAM is below its floor, another model is served, `serve`
    /// fails or the model is not served in time, or pi does not list the model after egregore registers it.
    pub fn ensure_ready(&self, entry: &StrataModel) -> Result<()> {
        let _held = self.lock(entry)?;
        self.ensure_serving(entry)?;
        catalog::ensure_listed(&self.pi_bin, &self.pi_agent_dir, entry)
    }

    /// Holds `entry`'s lock file until the returned file drops, so concurrent launches wait for one `serve`.
    fn lock(&self, entry: &StrataModel) -> Result<File> {
        fs::create_dir_all(&self.lock_dir)?;
        let file = File::create(self.lock_dir.join(format!("{}.lock", encode_path_segment(&entry.model))))?;
        file.lock()?;
        Ok(file)
    }

    fn ensure_serving(&self, entry: &StrataModel) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(entry.ready_timeout_secs);
        match entry.judge(&probe_models(entry)) {
            Readiness::Serving => return Ok(()),
            Readiness::ServesOther(ids) => return Err(serves_other(entry, &ids)),
            Readiness::Loading => {}
            Readiness::Stopped => {
                entry.check_ram_headroom((self.mem_available_gib)()?)?;
                self.serve(entry, deadline)?;
            }
        }
        self.wait_until_serving(entry, deadline)
    }

    fn serve(&self, entry: &StrataModel, deadline: Instant) -> Result<()> {
        let log = self.log_path(entry);
        match process::run_logged(&entry.serve, &log, deadline, self.poll_interval)? {
            process::Exit::Success => Ok(()),
            process::Exit::Failed(reason) => Err(Error::Config(format!("strata {}: serve {reason}", entry.model))),
        }
    }

    fn wait_until_serving(&self, entry: &StrataModel, deadline: Instant) -> Result<()> {
        loop {
            match entry.judge(&probe_models(entry)) {
                Readiness::Serving => return Ok(()),
                Readiness::ServesOther(ids) => return Err(serves_other(entry, &ids)),
                Readiness::Loading | Readiness::Stopped => {}
            }
            if Instant::now() >= deadline {
                return Err(Error::Config(format!(
                    "strata {}: {} did not serve {} within {} s",
                    entry.model,
                    entry.models_url(),
                    entry.served_id(),
                    entry.ready_timeout_secs
                )));
            }
            thread::sleep(self.poll_interval);
        }
    }

    fn log_path(&self, entry: &StrataModel) -> PathBuf {
        self.lock_dir.join(format!("{}.serve.log", encode_path_segment(&entry.model)))
    }
}

/// Returns pi's agent directory as pi resolves it.
fn pi_agent_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("PI_CODING_AGENT_DIR").filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    let home =
        std::env::var_os("HOME").ok_or_else(|| Error::Config("HOME is not set for pi's agent directory".to_owned()))?;
    Ok(PathBuf::from(home).join(".pi/agent"))
}

fn serves_other(entry: &StrataModel, ids: &[String]) -> Error {
    Error::Config(format!(
        "strata {}: {} serves {} instead of {}; egregore leaves a server it did not start alone",
        entry.model,
        entry.base_url,
        ids.join(", "),
        entry.served_id()
    ))
}
