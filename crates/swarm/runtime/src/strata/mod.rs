//! Strata servers that serve a pi agent's local model: started on demand, checked before every pi launch on them.

mod catalog;
mod keeper;
mod launcher;
mod meminfo;
mod pi_models;
mod probe;

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use egregore_config::strata::{Readiness, StrataModel};
use egregore_contracts::TerminalInfo;
use egregore_contracts::error::{Error, Result};
use egregore_contracts::url::encode_path_segment;

pub use keeper::{Occasion, StrataEntries, StrataKeeper};
pub use launcher::StrataLauncher;
pub use meminfo::mem_available_gib;
pub use probe::probe_models;

use crate::logged_command::{Exit, run_logged};
use crate::xdg_path;

/// How long a `stop` command gets to finish.
const STOP_TIMEOUT: Duration = Duration::from_secs(60);

/// The text of the marker file that records that egregore started a server.
const MARKER_TEXT: &str =
    "egregore started this Strata server. The file's modification time is when an agent last used it.\n";

/// When [`StrataServer::tend`] stops a server that egregore started and no agent uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tending {
    /// Once the server has gone unused for its entry's `idle_stop_minutes`.
    WhenIdle,
    /// At once, as a looping daemon stops.
    Now,
}

/// What [`StrataServer::tend`] did with a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tended {
    /// Egregore did not start the server, it already stopped, or it has not gone unused for long enough.
    LeftAlone,
    /// The terminals at these addresses run on its model.
    InUse(Vec<String>),
    /// Its table sets no `stop` command.
    NoStopCommand,
    Stopped,
}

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
        let marker = self.marker_path(entry);
        if last_used(&marker)?.is_some() {
            mark_used(&marker)?;
        }
        catalog::ensure_listed(&self.pi_bin, &self.pi_agent_dir, entry)
    }

    /// Returns whether egregore started `entry`'s server and has not stopped it since.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the marker file cannot be read.
    pub fn started_by_egregore(&self, entry: &StrataModel) -> Result<bool> {
        Ok(last_used(&self.marker_path(entry))?.is_some())
    }

    /// Returns the `entries` whose servers egregore started and has not stopped since.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when a marker file cannot be read.
    pub fn started_among(&self, entries: Vec<StrataModel>) -> Result<Vec<StrataModel>> {
        let mut started = Vec::new();
        for entry in entries {
            if self.started_by_egregore(&entry)? {
                started.push(entry);
            }
        }
        Ok(started)
    }

    /// Stops `entry`'s server with its `stop` command when egregore started it and none of `terminals` runs on its
    /// model, at once or after it has gone unused for long enough, as `when` says. A server in use counts as used
    /// now. Waits while a launch readies the server.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the lock or marker file cannot be read or written, and [`Error::Config`] when the
    /// `stop` command fails.
    pub fn tend(&self, entry: &StrataModel, terminals: &[TerminalInfo], when: Tending) -> Result<Tended> {
        let _held = self.lock(entry)?;
        let marker = self.marker_path(entry);
        let Some(last_used) = last_used(&marker)? else {
            return Ok(Tended::LeftAlone);
        };
        if matches!(entry.judge(&probe_models(entry)), Readiness::Stopped | Readiness::ServesOther(_)) {
            fs::remove_file(&marker)?;
            return Ok(Tended::LeftAlone);
        }
        let users = entry.users(terminals);
        if !users.is_empty() {
            mark_used(&marker)?;
            return Ok(Tended::InUse(users));
        }
        let idle = last_used.elapsed().unwrap_or(Duration::ZERO);
        if when == Tending::WhenIdle && !entry.idle_long_enough(idle) {
            return Ok(Tended::LeftAlone);
        }
        let Some(stop) = &entry.stop else {
            return Ok(Tended::NoStopCommand);
        };
        let log = self.entry_file(entry, "stop.log");
        match run_logged(stop, None, &log, Instant::now() + STOP_TIMEOUT, self.poll_interval)? {
            Exit::Success => {
                fs::remove_file(&marker)?;
                Ok(Tended::Stopped)
            }
            Exit::Failed(reason) => Err(Error::Config(format!("strata {}: stop {reason}", entry.model))),
        }
    }

    /// Holds `entry`'s lock file until the returned file drops, so concurrent launches wait for one `serve` and a
    /// server is not stopped while a launch readies it.
    fn lock(&self, entry: &StrataModel) -> Result<File> {
        fs::create_dir_all(&self.lock_dir)?;
        let file = File::create(self.entry_file(entry, "lock"))?;
        file.lock()?;
        Ok(file)
    }

    /// Returns the path of the file whose presence records that egregore started `entry`'s server.
    fn marker_path(&self, entry: &StrataModel) -> PathBuf {
        self.entry_file(entry, "started")
    }

    /// Returns `<lock_dir>/<model>.<extension>`, with the model name made safe for a file name.
    fn entry_file(&self, entry: &StrataModel, extension: &str) -> PathBuf {
        self.lock_dir.join(format!("{}.{extension}", encode_path_segment(&entry.model)))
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
                mark_used(&self.marker_path(entry))?;
            }
        }
        self.wait_until_serving(entry, deadline)
    }

    fn serve(&self, entry: &StrataModel, deadline: Instant) -> Result<()> {
        let log = self.entry_file(entry, "serve.log");
        match run_logged(&entry.serve, None, &log, deadline, self.poll_interval)? {
            Exit::Success => Ok(()),
            Exit::Failed(reason) => Err(Error::Config(format!("strata {}: serve {reason}", entry.model))),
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
}

/// Returns when an agent last used the server whose marker is `marker`, or `None` when egregore did not start it.
fn last_used(marker: &Path) -> Result<Option<SystemTime>> {
    match fs::metadata(marker) {
        Ok(metadata) => Ok(Some(metadata.modified()?)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

/// Records that egregore started the server whose marker is `marker`, and that an agent uses it now.
fn mark_used(marker: &Path) -> Result<()> {
    Ok(fs::write(marker, MARKER_TEXT)?)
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
