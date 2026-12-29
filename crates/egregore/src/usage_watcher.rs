//! Reads what the running daemon cannot be told: the tokens that agents wrote, from the memory log, and Antigravity's
//! limits, from `agy`.

use std::io::{self, Write as _};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use egregore_contracts::StructuredLog;
use egregore_contracts::time::rfc3339_utc;
use egregore_contracts::usage::AllowanceLimit;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog as _, StructuredDaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_harness_adapters::allowance::antigravity_limits;
use egregore_harness_core::HarnessKind;
use egregore_swarm_core::InMemorySwarmState;
use oneironautics::log::open_log_read_only;
use oneironautics::usage::{RoleOutput, role_output_since};
use tokio::process::Command;

use crate::live_machine::Live;
use crate::usage_viewer::configured_roles;

const ROUND_INTERVAL: Duration = Duration::from_secs(60);
const ALLOWANCE_EVERY_SECS: u64 = 5 * 60;
/// How far back the tokens count.
const OUTPUT_SECS: u64 = 7 * 24 * 60 * 60;
const AGY_ANSWERS_WITHIN: Duration = Duration::from_secs(30);
/// How often a running `agy` is checked against the daemon's stop, so that a slow one does not delay it.
const STOP_CHECK: Duration = Duration::from_millis(200);

/// Keeps the tokens that agents wrote in the last week, and Antigravity's limits, current for `UsageViewer`.
pub(crate) struct UsageWatcher<'a, G> {
    /// The machine config in force, which says whether an agent may run on Antigravity.
    pub(crate) config: &'a Live<DaemonConfig>,
    pub(crate) state: &'a InMemorySwarmState,
    pub(crate) output: &'a Live<Vec<RoleOutput>>,
    pub(crate) log: &'a G,
}

/// Why each read of a round last failed, as the daemon log has it.
#[derive(Debug, Default)]
struct Failing {
    output: Option<String>,
    allowance: Option<String>,
}

impl<G: StructuredLog> UsageWatcher<'_, G> {
    /// Runs a round every minute while `keep_running` returns true: `read_output` gives the tokens written since a time,
    /// and every fifth minute `read_allowance` gives Antigravity's limits. A read that fails keeps the last reading, and
    /// goes to the daemon log once, and again only when its error changes.
    pub(crate) fn watch(
        &self,
        read_output: impl Fn(u64) -> Result<Vec<RoleOutput>>,
        read_allowance: impl Fn() -> Result<Option<Vec<AllowanceLimit>>>,
        sleep: impl Fn(Duration),
        keep_running: impl Fn() -> bool,
        now: impl Fn() -> u64,
    ) {
        let mut failing = Failing::default();
        let mut allowance_due = 0;
        while keep_running() {
            let at = now();
            let output = read_output(at.saturating_sub(OUTPUT_SECS)).map(|output| self.output.replace(output));
            self.report("read the tokens that agents wrote", &output, &mut failing.output);
            if at >= allowance_due && self.uses_antigravity() {
                allowance_due = at.saturating_add(ALLOWANCE_EVERY_SECS);
                let allowance = read_allowance().and_then(|limits| self.keep(limits));
                self.report("read Antigravity's limits", &allowance, &mut failing.allowance);
            }
            sleep(ROUND_INTERVAL);
        }
    }

    fn uses_antigravity(&self) -> bool {
        let antigravity = HarnessKind::Antigravity.as_str();
        !configured_roles(&self.config.current(), antigravity).is_empty()
            || self.output.current().iter().any(|output| output.harness == antigravity)
    }

    fn keep(&self, limits: Option<Vec<AllowanceLimit>>) -> Result<()> {
        limits.map_or(Ok(()), |limits| self.state.set_allowance(HarnessKind::Antigravity.as_str(), limits))
    }

    fn report(&self, call: &'static str, read: &Result<()>, failing: &mut Option<String>) {
        let failure = read.as_ref().err().map(ToString::to_string);
        if let Some(error) = read.as_ref().err().filter(|_| failure != *failing) {
            let event = DaemonEvent::CallFailed { repo: None, call, error };
            if let Err(err) = StructuredDaemonLog::new(self.log).record(&event) {
                drop(writeln!(io::stderr().lock(), "Daemon log write failed: {err}"));
            }
        }
        *failing = failure;
    }
}

/// Returns what each role wrote since `since_epoch_secs`, from the memory log at `path`. Without a log, no one wrote
/// anything.
///
/// # Errors
///
/// Returns [`Error::Database`] if the log cannot be read.
pub(crate) fn logged_output(path: &Path, since_epoch_secs: u64) -> Result<Vec<RoleOutput>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let since = rfc3339_utc(since_epoch_secs)?;
    open_log_read_only(path)
        .and_then(|log| role_output_since(&log, &since))
        .map_err(|err| Error::Database(format!("the memory log at {}: {err}", path.display())))
}

/// Returns the limits that `agy usage --json` prints, or `None` when `keep_running` turns false before it ends.
///
/// # Errors
///
/// Returns [`Error::Config`] if `agy` cannot run, fails, takes over 30 seconds, or prints no limits.
pub(crate) fn agy_allowance(keep_running: impl Fn() -> bool) -> Result<Option<Vec<AllowanceLimit>>> {
    allowance_within("agy", AGY_ANSWERS_WITHIN, keep_running)
}

fn allowance_within(
    agy: &str,
    within: Duration,
    keep_running: impl Fn() -> bool,
) -> Result<Option<Vec<AllowanceLimit>>> {
    let failed = |reason: String| Error::Config(format!("`{agy} usage --json` {reason}"));
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let mut command = Command::new(agy);
    command.args(["usage", "--json"]).stdin(Stdio::null()).kill_on_drop(true);
    let ended = runtime.block_on(async {
        tokio::select! {
            ended = tokio::time::timeout(within, command.output()) => Some(ended),
            () = stopped(keep_running) => None,
        }
    });
    let Some(ended) = ended else {
        return Ok(None);
    };
    let output = ended
        .map_err(|_elapsed| failed(format!("gave no answer within {within:?}")))?
        .map_err(|err| failed(format!("did not run: {err}")))?;
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        return Err(failed(format!("exited with {}: {}", output.status, said.trim())));
    }
    let reply = serde_json::from_slice(&output.stdout).map_err(|err| failed(format!("printed no JSON: {err}")))?;
    let limits = antigravity_limits(&reply);
    if limits.is_empty() { Err(failed("printed no limits".to_owned())) } else { Ok(Some(limits)) }
}

async fn stopped(keep_running: impl Fn() -> bool) {
    while keep_running() {
        tokio::time::sleep(STOP_CHECK).await;
    }
}

#[cfg(test)]
mod tests;
