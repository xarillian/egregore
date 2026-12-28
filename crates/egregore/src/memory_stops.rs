//! Tells each agent when the system stopped a process in its scope because memory ran out.
//!
//! An agent cannot see that itself, because a servitor's sandbox mounts no `/sys`, so the running daemon reads the
//! scopes' `memory.events` for it.

use std::io::{self, Write as _};
use std::path::Path;
use std::time::Duration;

use egregore_contracts::{
    HarnessLauncher, LogBlock, LogRecord, LogTone, StructuredLog, TerminalInfo, is_aeon_terminal, is_busy_status,
};
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::daemon::effect::{EffectKey, EffectKind};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog as _, StructuredDaemonLog};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{DaemonPollingState, LedgerStore as _};
use egregore_swarm_core::{MailboxPriority, PeerRole};
use egregore_swarm_runtime::agent_limits::memory_stop_message;
use egregore_swarm_runtime::agent_slice::{Agent, StoppedProcesses};
use egregore_swarm_store::{NewMailboxItem, SwarmStore};

use crate::live_machine::Live;

/// How often the running daemon looks for stopped processes. A scope's count ends with the scope, so a longer interval
/// would miss more of them.
const ROUND_INTERVAL: Duration = Duration::from_secs(5);

/// The `source` of the mailbox item that tells an archon.
const MAILBOX_SOURCE: &str = "memory";

/// The agent whose scope had a process stopped, and how to reach it.
#[derive(Debug, Clone, Copy)]
enum Recipient<'a> {
    /// A servitor or the aeon, which hears at its terminal.
    Terminal { name: &'a str, address: &'a str },
    /// An archon, which hears from its mailbox at its next wake.
    Archon(&'a str),
}

impl<'a> Recipient<'a> {
    /// Returns who to tell about the scope `unit` now. A servitor that is not working gets `None`, so the daemon tells
    /// it in a later round, because waking it would need a harness slot.
    fn of(unit: &str, terminals: &'a [TerminalInfo], config: &'a DaemonConfig) -> Option<Self> {
        let holds = |agent: Agent<'_>| unit.starts_with(&agent.unit_prefix());
        if let Some(archon) = config.archons.iter().find(|archon| holds(Agent::Archon(&archon.name))) {
            return Some(Self::Archon(&archon.name));
        }
        let (name, terminal) = terminals
            .iter()
            .filter_map(|terminal| Some((terminal.name.as_deref()?, terminal)))
            .find(|(name, _)| holds(Agent::Terminal(name)))?;
        let hears = is_aeon_terminal(terminal) || is_busy_status(&terminal.status_state);
        hears.then_some(Self::Terminal { name, address: &terminal.address })
    }

    const fn name(self) -> &'a str {
        match self {
            Self::Terminal { name, .. } | Self::Archon(name) => name,
        }
    }
}

/// A scope with stopped processes that its agent has not heard of.
struct Unheard<'a> {
    unit: &'a str,
    count: u64,
    /// How many of the `count` the agent has not heard of.
    new: u64,
}

/// Tells each agent about the processes of its scope that the system stopped, and records how many it has heard of.
pub(crate) struct MemoryStopWatcher<'a, L, G> {
    launcher: &'a L,
    /// The machine config in force, which names the archons.
    config: &'a Live<DaemonConfig>,
    log: &'a G,
    ledger: SqliteLedger,
    store: SwarmStore,
}

impl<'a, L: HarnessLauncher, G: StructuredLog> MemoryStopWatcher<'a, L, G> {
    /// Returns a watcher with its own connections to the database at `db_path`, so that it can run on its own thread.
    ///
    /// # Errors
    ///
    /// Returns an error if the database cannot be opened.
    pub(crate) fn open(db_path: &Path, launcher: &'a L, config: &'a Live<DaemonConfig>, log: &'a G) -> Result<Self> {
        let ledger = SqliteLedger::open(db_path)?;
        Ok(Self { launcher, config, log, ledger, store: SwarmStore::open(db_path)? })
    }

    /// Runs a round every [`ROUND_INTERVAL`] while `keep_running` returns true, reading the scopes from `stopped`. A
    /// failing round goes to the daemon log once, and again only when its error changes.
    pub(crate) fn watch(
        &self,
        stopped: impl Fn() -> Result<Vec<StoppedProcesses>>,
        sleep: impl Fn(Duration),
        keep_running: impl Fn() -> bool,
        now: impl Fn() -> u64,
    ) {
        let mut failing = None;
        loop {
            sleep(ROUND_INTERVAL);
            if !keep_running() {
                return;
            }
            let error = stopped().and_then(|stopped| self.round(&stopped, now())).err();
            let failure = error.as_ref().map(ToString::to_string);
            if let Some(error) = error.as_ref().filter(|_| failure != failing) {
                self.report(error);
            }
            failing = failure;
        }
    }

    /// Tells each agent in `stopped` about the processes it has not heard of. While polling is paused it tells no one,
    /// and the agents hear in the first round after a resume.
    ///
    /// # Errors
    ///
    /// Returns the first error once every agent has had its turn. A message that was not delivered is not recorded, so
    /// the next round sends it again.
    fn round(&self, stopped: &[StoppedProcesses], now: u64) -> Result<()> {
        if stopped.is_empty() || self.ledger.daemon_polling_state()? == DaemonPollingState::Paused {
            return Ok(());
        }
        let unheard = self.unheard(stopped)?;
        if unheard.is_empty() {
            return Ok(());
        }
        let terminals = self.launcher.list_terminals()?;
        let config = self.config.current();
        // Give every agent its turn before the round reports a failure.
        let told = unheard.iter().map(|scope| {
            Recipient::of(scope.unit, &terminals, &config).map_or(Ok(()), |recipient| self.tell(recipient, scope, now))
        });
        told.fold(Ok(()), Result::and)
    }

    fn unheard<'s>(&self, stopped: &'s [StoppedProcesses]) -> Result<Vec<Unheard<'s>>> {
        let mut unheard = Vec::new();
        for StoppedProcesses { unit, count } in stopped {
            let heard = self.heard(unit)?;
            if *count > heard {
                unheard.push(Unheard { unit, count: *count, new: count - heard });
            }
        }
        Ok(unheard)
    }

    /// Returns how many stopped processes of the scope `unit` its agent has heard of.
    fn heard(&self, unit: &str) -> Result<u64> {
        let told = self.ledger.applied_effects(EffectKind::MemoryStop, unit)?;
        told.iter().try_fold(0, |heard, effect| {
            let count = effect.event.parse().map_err(|err| {
                Error::Database(format!("memory-stop of {unit} records `{}`, not a count: {err}", effect.event))
            })?;
            Ok(u64::max(heard, count))
        })
    }

    fn tell(&self, recipient: Recipient<'_>, scope: &Unheard<'_>, now: u64) -> Result<()> {
        let message = memory_stop_message(scope.new);
        match recipient {
            Recipient::Terminal { address, .. } => self.launcher.send(address, &message)?,
            Recipient::Archon(name) => self.enqueue(name, scope, message, now)?,
        }
        let key =
            EffectKey { kind: EffectKind::MemoryStop, subject: scope.unit.to_owned(), event: scope.count.to_string() };
        self.ledger.record_effect(&key, now)?;
        let sentence = format!(
            "Told {} that the system stopped {} of its processes because memory ran out.",
            recipient.name(),
            scope.new
        );
        self.log_told(sentence)
    }

    fn enqueue(&self, archon: &str, scope: &Unheard<'_>, body: String, now: u64) -> Result<()> {
        let item = NewMailboxItem {
            agent_name: archon.to_owned(),
            source: MAILBOX_SOURCE.to_owned(),
            dedupe_key: format!("{} {}", scope.unit, scope.count),
            priority: MailboxPriority::Waking,
            peer_id: None,
            peer_role: Some(PeerRole::System),
            thread_id: None,
            reply_channel: None,
            title: "The system stopped a process because memory ran out".to_owned(),
            body,
            payload_json: "{}".to_owned(),
            arrived_at: now,
            next_eligible_at: now,
        };
        self.store.enqueue_item(&item).map(drop)
    }

    fn log_told(&self, sentence: String) -> Result<()> {
        let record = LogRecord {
            seq: 0,
            timestamp: String::new(),
            verb: "memory-stop".to_owned(),
            text: sentence.clone(),
            sentences: vec![sentence],
            tone: LogTone::Warning,
            block: LogBlock::None,
            next_pass: None,
        };
        self.log.emit(&record)
    }

    fn report(&self, error: &Error) {
        let event = DaemonEvent::CallFailed { repo: None, call: "tell agents about stopped processes", error };
        if let Err(err) = StructuredDaemonLog::new(self.log).record(&event) {
            drop(writeln!(io::stderr().lock(), "Daemon log write failed: {err}"));
        }
    }
}

#[cfg(test)]
mod tests;
