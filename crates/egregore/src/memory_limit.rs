//! Watches whether agents are at their shared memory limit, where the daemon starts no agent.

use std::time::Duration;

use egregore_contracts::{LogRecord, LogTone, StructuredLog, SwarmRuntimeState as _};
use egregore_factory_rules::daemon::stall::format_duration;
use egregore_factory_rules::error::Result;
use egregore_swarm_core::InMemorySwarmState;
use egregore_swarm_runtime::agent_slice::SliceMemory;

use crate::repeated_failure::log_new_failure;

/// How often the running daemon reads the memory of the slice.
const ROUND_INTERVAL: Duration = Duration::from_secs(5);

/// How long the readings stay below the limit before agents may start again. Builds move around the limit, and without
/// the delay each swing would log two lines and let an agent start right after the kernel stopped a process.
const BELOW_LIMIT_SECS: u64 = 60;

const LOG_VERB: &str = "memory-limit";

/// Keeps in the swarm state since when agents are at their shared memory limit, and logs when that starts and ends.
pub(crate) struct MemoryLimitWatcher<'a, G> {
    state: &'a InMemorySwarmState,
    log: &'a G,
    previous: Option<SliceMemory>,
    /// The time of the last reading at the limit (Unix epoch seconds).
    last_at_limit: u64,
    /// The error of the last round, if it failed.
    failing: Option<String>,
}

impl<'a, G: StructuredLog> MemoryLimitWatcher<'a, G> {
    pub(crate) const fn new(state: &'a InMemorySwarmState, log: &'a G) -> Self {
        Self { state, log, previous: None, last_at_limit: 0, failing: None }
    }

    /// Runs a round every [`ROUND_INTERVAL`] while `keep_running` returns true, reading the slice with `read`.
    pub(crate) fn watch(
        mut self,
        read: impl Fn() -> Result<Option<SliceMemory>>,
        sleep: impl Fn(Duration),
        keep_running: impl Fn() -> bool,
        now: impl Fn() -> u64,
    ) {
        loop {
            sleep(ROUND_INTERVAL);
            if !keep_running() {
                return;
            }
            self.round(read(), now());
        }
    }

    /// Updates the state from one reading of the slice, which is `None` when no agent runs. A failed reading leaves the
    /// state as it is, and goes to the daemon log once and again only when its error changes.
    pub(crate) fn round(&mut self, reading: Result<Option<SliceMemory>>, now: u64) {
        let updated = reading.and_then(|memory| self.update(memory, now));
        log_new_failure(self.log, "watch the memory limit of agents", &updated, &mut self.failing);
    }

    fn update(&mut self, memory: Option<SliceMemory>, now: u64) -> Result<()> {
        let at_limit = memory.is_some_and(|memory| memory.is_at_limit(self.previous.as_ref()));
        self.previous = memory;
        if at_limit {
            self.last_at_limit = now;
        }
        match (self.state.memory_limit_since()?, memory.filter(|_| at_limit)) {
            (None, Some(memory)) => self.start(memory, now),
            (Some(since), None) if now.saturating_sub(self.last_at_limit) >= BELOW_LIMIT_SECS => self.end(since, now),
            (None, None) | (Some(_), _) => Ok(()),
        }
    }

    // `start` and `end` set the state before they log, so that a failed write loses no hold.

    fn start(&self, memory: SliceMemory, now: u64) -> Result<()> {
        self.state.set_memory_limit_since(Some(now))?;
        let limit = memory.limit.map_or_else(String::new, |limit| format!(" of {}", gib(limit)));
        let used = gib(memory.unreclaimable);
        let sentence = format!(
            "Agents are at their shared memory limit{limit}, with {used} in use. No agent starts until memory is free."
        );
        self.log.emit(&LogRecord::sentence(LogTone::Warning, LOG_VERB, sentence))
    }

    fn end(&self, since: u64, now: u64) -> Result<()> {
        self.state.set_memory_limit_since(None)?;
        let lasted = format_duration(now.saturating_sub(since));
        let sentence = format!("Agents are below their shared memory limit again after {lasted}.");
        self.log.emit(&LogRecord::sentence(LogTone::Plain, LOG_VERB, sentence))
    }
}

/// Formats `bytes` in GiB with one decimal, rounded down.
fn gib(bytes: u64) -> String {
    const TENTH: u64 = (1 << 30) / 10;
    let tenths = bytes / TENTH;
    format!("{}.{} GiB", tenths / 10, tenths % 10)
}

#[cfg(test)]
mod tests;
