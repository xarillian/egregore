//! Watches when the kernel holds each agent back for lack of memory, so that the stall watch can leave that time out.

use std::collections::BTreeMap;
use std::time::Duration;

use egregore_contracts::{HarnessLauncher, PressureSpan, StructuredLog};
use egregore_factory_rules::error::Result;
use egregore_swarm_core::InMemorySwarmState;
use egregore_swarm_runtime::agent_slice::{MemoryStall, holds_archon};

use crate::memory_stops::terminal_in;
use crate::repeated_failure::log_new_failure;
use crate::rounds::run_rounds;

/// How often the running daemon reads the memory pressure of the scopes.
const ROUND_INTERVAL: Duration = Duration::from_secs(5);

const MICROS_PER_SEC: u64 = 1_000_000;

/// The agent in a scope.
#[derive(Debug)]
enum Holder {
    /// Not looked up yet, because nothing held the scope back so far.
    Unknown,
    /// No live terminal matches the scope.
    NoTerminal,
    /// The agent in the terminal of this name.
    Terminal(String),
}

/// What the watcher knows of one running scope.
#[derive(Debug)]
struct Scope {
    total_micros: u64,
    read_at: u64,
    spans: Vec<PressureSpan>,
    holder: Holder,
}

impl Scope {
    const fn first_read(total_micros: u64, now: u64) -> Self {
        Self { total_micros, read_at: now, spans: Vec::new(), holder: Holder::Unknown }
    }

    /// Takes the next reading, and adds the time since the last one as a span when the kernel held the scope back for
    /// at least half of it. With less, the agent still makes progress. A total that went down is a first reading.
    fn read(&mut self, total_micros: u64, now: u64) {
        let span = PressureSpan { from: self.read_at, until: now };
        let held_micros = total_micros.checked_sub(self.total_micros);
        self.total_micros = total_micros;
        self.read_at = now;
        let elapsed_micros = span.until.saturating_sub(span.from).saturating_mul(MICROS_PER_SEC);
        if elapsed_micros > 0 && held_micros.is_some_and(|held| held.saturating_mul(2) >= elapsed_micros) {
            self.add(span);
        }
    }

    fn add(&mut self, span: PressureSpan) {
        match self.spans.last_mut() {
            Some(last) if last.until == span.from => last.until = span.until,
            _ => self.spans.push(span),
        }
    }

    const fn needs_holder(&self) -> bool {
        matches!(self.holder, Holder::Unknown) && !self.spans.is_empty()
    }
}

/// Keeps in the swarm state when memory pressure held each servitor back.
pub(crate) struct MemoryPressureWatcher<'a, L, G> {
    launcher: &'a L,
    state: &'a InMemorySwarmState,
    log: &'a G,
    /// The running scopes by unit name.
    scopes: BTreeMap<String, Scope>,
    /// The error of the last round, if it failed.
    failing: Option<String>,
}

impl<'a, L: HarnessLauncher, G: StructuredLog> MemoryPressureWatcher<'a, L, G> {
    pub(crate) const fn new(launcher: &'a L, state: &'a InMemorySwarmState, log: &'a G) -> Self {
        Self { launcher, state, log, scopes: BTreeMap::new(), failing: None }
    }

    /// Runs a round every [`ROUND_INTERVAL`] while `keep_running` returns true, reading the scopes with `read`. A
    /// failing round goes to the daemon log once, and again only when its error changes.
    pub(crate) fn watch(
        mut self,
        read: impl Fn() -> Result<Vec<MemoryStall>>,
        sleep: impl Fn(Duration),
        keep_running: impl Fn() -> bool,
        now: impl Fn() -> u64,
    ) {
        run_rounds(ROUND_INTERVAL, sleep, keep_running, || {
            let updated = read().and_then(|stalls| self.round(stalls, now()));
            log_new_failure(self.log, "watch the memory pressure on agents", &updated, &mut self.failing);
        });
    }

    /// Updates the state from one reading of every running scope.
    ///
    /// # Errors
    ///
    /// Returns an error if the terminals cannot be listed. The scopes keep their spans, and the next round looks their
    /// agents up again.
    fn round(&mut self, stalls: Vec<MemoryStall>, now: u64) -> Result<()> {
        self.scopes.retain(|unit, _| stalls.iter().any(|stall| stall.unit == *unit));
        // The stall watch does not judge archons.
        for MemoryStall { unit, total_micros } in stalls.into_iter().filter(|stall| !holds_archon(&stall.unit)) {
            self.scopes
                .entry(unit)
                .and_modify(|scope| scope.read(total_micros, now))
                .or_insert_with(|| Scope::first_read(total_micros, now));
        }
        self.look_up_holders()?;
        self.state.set_memory_pressure(self.pressure())
    }

    /// Looks up the agent of each scope that got its first span. The unit name does not give the terminal's name back,
    /// because it replaces some characters.
    fn look_up_holders(&mut self) -> Result<()> {
        if !self.scopes.values().any(Scope::needs_holder) {
            return Ok(());
        }
        let terminals = self.launcher.list_terminals()?;
        for (unit, scope) in self.scopes.iter_mut().filter(|(_, scope)| scope.needs_holder()) {
            scope.holder =
                terminal_in(unit, &terminals).map_or(Holder::NoTerminal, |(name, _)| Holder::Terminal(name.to_owned()));
        }
        Ok(())
    }

    fn pressure(&self) -> BTreeMap<String, Vec<PressureSpan>> {
        let mut pressure: BTreeMap<String, Vec<PressureSpan>> = BTreeMap::new();
        for scope in self.scopes.values() {
            if let Holder::Terminal(name) = &scope.holder {
                pressure.entry(name.clone()).or_default().extend(&scope.spans);
            }
        }
        pressure
    }
}

#[cfg(test)]
mod tests;
