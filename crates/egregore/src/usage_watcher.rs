//! Reads what the running daemon cannot be told: the tokens that agents wrote, from the memory log, and Antigravity's
//! limits, from `agy`.

use std::path::Path;
use std::time::Duration;

use egregore_contracts::StructuredLog;
use egregore_contracts::time::rfc3339_utc;
use egregore_contracts::usage::AllowanceLimit;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::error::{Error, Result};
use egregore_harness_core::HarnessKind;
use egregore_swarm_core::InMemorySwarmState;
use oneironautics::log::open_log_read_only;
use oneironautics::usage::{RoleOutput, role_output_since};

use crate::live_machine::Live;
use crate::repeated_failure::log_new_failure;

const ROUND_INTERVAL: Duration = Duration::from_secs(60);
const ALLOWANCE_EVERY_SECS: u64 = 5 * 60;
/// How far back the tokens count.
const OUTPUT_SECS: u64 = 7 * 24 * 60 * 60;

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
            log_new_failure(self.log, "read the tokens that agents wrote", &output, &mut failing.output);
            if at >= allowance_due && self.uses_antigravity() {
                allowance_due = at.saturating_add(ALLOWANCE_EVERY_SECS);
                let allowance = read_allowance().and_then(|limits| self.keep(limits));
                log_new_failure(self.log, "read Antigravity's limits", &allowance, &mut failing.allowance);
            }
            sleep(ROUND_INTERVAL);
        }
    }

    fn uses_antigravity(&self) -> bool {
        let antigravity = HarnessKind::Antigravity.as_str();
        !self.config.current().roles_on(antigravity).is_empty()
            || self.output.current().iter().any(|output| output.harness == antigravity)
    }

    fn keep(&self, limits: Option<Vec<AllowanceLimit>>) -> Result<()> {
        limits.map_or(Ok(()), |limits| self.state.set_allowance(HarnessKind::Antigravity.as_str(), limits))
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

#[cfg(test)]
mod tests;
