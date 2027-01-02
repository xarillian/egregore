//! Runs the archons in a thread of their own, so that a daemon pass, which can take minutes, holds up no wake.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use egregore_contracts::{LogRecord, LogTone, OPEN_TERMINAL_TIMEOUT};
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_factory_rules::error::{Error, Result};
use egregore_swarm_core::{BatchOutcome, InMemorySwarmState};
use egregore_swarm_daemon::RouteOutcome;
use egregore_swarm_runtime::shutdown::ShutdownSignal;
use egregore_swarm_server::{DueArchonsHook, OpenTerminalHook};
use egregore_swarm_store::SwarmStore;

use crate::divining_adapter::DiviningSpecStore;
use crate::live_machine::Live;
use crate::persistent_runner::{ArchonServices, PersistentRunner};
use crate::repeated_failure::log_new_failure;
use crate::served_log::ServedLog;
use crate::wiring::now_epoch_secs;

/// How often the daemon looks whether the turn of a wake is over.
const SETTLE_EVERY: Duration = Duration::from_secs(2);

/// How often the daemon looks whether an archon is due.
const WAKE_EVERY: Duration = Duration::from_secs(10);

/// What another thread asks of the archons' thread.
pub(crate) enum ArchonRequest {
    /// Look now whether an archon is due.
    Wake,
    OpenTerminal {
        archon: String,
        reply: Sender<Result<String>>,
    },
}

/// What became of a request for a terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Opening {
    Answered,
    Waits,
}

/// Returns the hook that asks the archons' thread for a terminal and waits for its address.
pub(crate) fn terminal_hook(requests: Sender<ArchonRequest>) -> OpenTerminalHook {
    Arc::new(move |archon| {
        let (reply, answer) = mpsc::channel();
        ask(&requests, ArchonRequest::OpenTerminal { archon: archon.to_owned(), reply })?;
        answer
            .recv_timeout(OPEN_TERMINAL_TIMEOUT)
            .map_err(|err| Error::Config(format!("no answer about the terminal of {archon}: {err}")))?
    })
}

/// Returns the hook that has the archons' thread look now whether an archon is due.
pub(crate) fn due_archons_hook(requests: Sender<ArchonRequest>) -> DueArchonsHook {
    Arc::new(move || ask(&requests, ArchonRequest::Wake))
}

/// Sends `request` to the archons' thread.
///
/// # Errors
///
/// Returns an error once the thread has ended.
pub(crate) fn ask(requests: &Sender<ArchonRequest>, request: ArchonRequest) -> Result<()> {
    requests.send(request).map_err(|_closed| Error::Config("the daemon is ending".to_owned()))
}

fn apply_request(
    request: ArchonRequest,
    woken_at: &mut Option<Instant>,
    opening: &mut Vec<(String, Sender<Result<String>>)>,
) {
    match request {
        ArchonRequest::Wake => *woken_at = None,
        ArchonRequest::OpenTerminal { archon, reply } => opening.push((archon, reply)),
    }
}

/// The archons and what they run on. Its connections to the database are its own.
pub(crate) struct ArchonWatch<'a> {
    pub(crate) runner: PersistentRunner,
    pub(crate) requests: Receiver<ArchonRequest>,
    pub(crate) config: Live<DaemonConfig>,
    pub(crate) store: SwarmStore,
    pub(crate) divining: DiviningSpecStore,
    pub(crate) ledger: SqliteLedger,
    pub(crate) runtime_state: &'a InMemorySwarmState,
    pub(crate) log: &'a ServedLog,
}

impl ArchonWatch<'_> {
    /// Settles and wakes archons, and answers requests, until the daemon ends. The archons' terminals stay open.
    pub(crate) fn watch(mut self, shutdown: &ShutdownSignal) {
        let mut woken_at: Option<Instant> = None;
        let mut failing = None;
        let mut opening = Vec::new();
        while !shutdown.requested() {
            match self.requests.recv_timeout(SETTLE_EVERY) {
                Ok(request) => {
                    apply_request(request, &mut woken_at, &mut opening);
                    // Drain queued requests together so burst wakes coalesce and do not delay opening a terminal.
                    while let Ok(more) = self.requests.try_recv() {
                        apply_request(more, &mut woken_at, &mut opening);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => shutdown.sleep(SETTLE_EVERY),
            }
            opening.retain(|(archon, reply)| self.open_terminal(archon, reply) == Opening::Waits);
            let is_due = woken_at.is_none_or(|at| at.elapsed() >= WAKE_EVERY);
            let routed = if is_due {
                woken_at = Some(Instant::now());
                self.tick()
            } else {
                self.with_runner(PersistentRunner::settle_wakes).map(|settled| {
                    // Mail can have waited for the turn that ended.
                    if !settled.is_empty() {
                        woken_at = None;
                    }
                    self.report(settled);
                })
            };
            log_new_failure(self.log, "supervise archons", &routed, &mut failing);
        }
    }

    /// Answers `reply` with the address of the terminal of `archon`, unless the server of its model still starts.
    fn open_terminal(&mut self, archon: &str, reply: &Sender<Result<String>>) -> Opening {
        let opened = self.with_runner(|runner, services, now| runner.open_terminal(services, archon, now));
        let Some(answer) = opened.transpose() else {
            return Opening::Waits;
        };
        // An operator who gave up waiting has nothing left to hear.
        drop(reply.send(answer));
        Opening::Answered
    }

    /// Settles the wakes whose turns are over, and wakes the archons that are due.
    ///
    /// # Errors
    ///
    /// Returns an error when the database cannot be read or written.
    pub(crate) fn tick(&mut self) -> Result<()> {
        self.with_runner(PersistentRunner::tick).map(|routed| self.report(routed))
    }

    /// Ticks for a daemon that ends after one pass. A claimed wake that waits for the server of its model goes out first,
    /// because no later tick would send it.
    ///
    /// # Errors
    ///
    /// Returns an error when the database cannot be read or written.
    pub(crate) fn tick_once(&mut self, shutdown: &ShutdownSignal) -> Result<()> {
        self.tick()?;
        while self.runner.waits_for_a_model() && !shutdown.requested() {
            shutdown.sleep(SETTLE_EVERY);
            self.tick()?;
        }
        Ok(())
    }

    fn with_runner<T>(&mut self, call: impl FnOnce(&mut PersistentRunner, ArchonServices<'_>, u64) -> T) -> T {
        let services = ArchonServices {
            config: &self.config.current(),
            store: &self.store,
            divining: &self.divining,
            ledger: &self.ledger,
            runtime_state: self.runtime_state,
            log: self.log,
        };
        call(&mut self.runner, services, now_epoch_secs())
    }

    fn report(&self, routed: Vec<(String, RouteOutcome)>) {
        for (archon, outcome) in routed {
            log_outcome(self.log, &archon, &outcome, now_epoch_secs());
        }
    }
}

/// Publishes archon wake and hold events to the daemon log so `egregore daemon log` and
/// `egregore archon tail` display them live.
fn log_outcome(log: &ServedLog, agent_name: &str, outcome: &RouteOutcome, now: u64) {
    let (verb, tone, text) = match outcome {
        RouteOutcome::Slept { .. } => return,
        RouteOutcome::Held { reason, retry_at } if reason.is_refusal() => (
            "agent-held",
            LogTone::Warning,
            format!("archon `{agent_name}` wake held ({reason:?}, retry at {retry_at})"),
        ),
        RouteOutcome::Held { .. } => return,
        RouteOutcome::Dispatched { batch_id, trigger, outcome, error_text } => {
            let tone = match outcome {
                BatchOutcome::Failed | BatchOutcome::RateLimited => LogTone::Warning,
                BatchOutcome::Running | BatchOutcome::Completed | BatchOutcome::Silent => LogTone::Quiet,
            };
            let detail = match (outcome, error_text.as_deref().filter(|text| !text.trim().is_empty())) {
                (BatchOutcome::Failed, Some(err)) => format!(": {err}"),
                _ => String::new(),
            };
            (
                "agent-wake",
                tone,
                format!("archon `{agent_name}` {trigger} batch {batch_id} finished: {}{detail}", outcome.as_str()),
            )
        }
    };
    let timestamp = log.structured().local_time(now);
    drop(log.structured().emit(&LogRecord { timestamp, ..LogRecord::sentence(tone, verb, text) }));
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_log_shows_refusals_and_finished_wakes_and_no_hold_that_ends_by_itself() {
        // Setup
        use crate::served_log::ServedLog;
        use egregore_contracts::LogTone;
        use egregore_swarm_daemon::RouteOutcome;
        use egregore_swarm_runtime::daemon_log::LogHub;
        use std::io;
        use std::sync::Arc;

        let hub = Arc::new(LogHub::new(16));
        let log = ServedLog::new(
            egregore_swarm_runtime::daemon_log::StructuredLogWriter::console_only(io::sink())
                .with_hub(Arc::clone(&hub)),
        );

        // Execute
        super::log_outcome(
            &log,
            "herald",
            &RouteOutcome::Held { reason: egregore_swarm_core::HoldReason::Settling, retry_at: 200 },
            100,
        );
        super::log_outcome(
            &log,
            "herald",
            &RouteOutcome::Held { reason: egregore_swarm_core::HoldReason::HarnessCooling, retry_at: 300 },
            101,
        );
        super::log_outcome(
            &log,
            "herald",
            &RouteOutcome::Dispatched {
                batch_id: "batch-1".to_owned(),
                trigger: egregore_swarm_core::TriggerKind::Mailbox,
                outcome: egregore_swarm_core::BatchOutcome::Completed,
                error_text: None,
            },
            102,
        );
        super::log_outcome(
            &log,
            "herald",
            &RouteOutcome::Dispatched {
                batch_id: "batch-2".to_owned(),
                trigger: egregore_swarm_core::TriggerKind::Mailbox,
                outcome: egregore_swarm_core::BatchOutcome::Failed,
                error_text: Some("turn stalled: claude reported no events for 3600s".to_owned()),
            },
            103,
        );
        let records = hub.recent_after(0, 10);

        // Assert
        assert_eq!(records.len(), 3);
        assert_eq!(records[0].timestamp, log.structured().local_time(101));
        assert_eq!(records[0].verb, "agent-held");
        assert_eq!(records[0].tone, LogTone::Warning);
        assert_eq!(records[1].verb, "agent-wake");
        assert_eq!(records[1].tone, LogTone::Quiet);
        assert_eq!(records[2].verb, "agent-wake");
        assert_eq!(records[2].tone, LogTone::Warning);
        assert!(records[2].text.contains("turn stalled: claude reported no events for 3600s"), "{}", records[2].text);
    }
}
