//! Shared handle backing the `swarm` Cap'n Proto RPC service.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use egregore_contracts::error::{Error, Result};
use egregore_contracts::{DaemonPollingState, StopRequest, TerminalInfo};
use egregore_swarm_core::InMemorySwarmState;
use egregore_swarm_runtime::daemon_log::LogHub;
use egregore_swarm_runtime::shutdown::ShutdownSignal;

use crate::persistent::ArchonSwarmBackend;

/// Callback listing live terminals for `SwarmObserver::snapshot`.
pub type TerminalLister = Arc<dyn Fn() -> Result<Vec<TerminalInfo>> + Send + Sync>;
/// Optional callback persisting polling state changes across daemon restarts.
pub type PollingHook = Arc<dyn Fn(DaemonPollingState, u64) -> Result<()> + Send + Sync>;
/// Optional callback forwarding text to a live terminal.
pub type SendHook = Arc<dyn Fn(&str, &str) -> Result<()> + Send + Sync>;
/// Optional callback terminating and removing a live terminal.
pub type KillHook = Arc<dyn Fn(&str) -> Result<()> + Send + Sync>;
/// Callback returning when an agent can next start if none can at the given Unix epoch second. The factory decides it.
pub type LaunchStopHook = Arc<dyn Fn(u64) -> Result<Option<u64>> + Send + Sync>;
/// Callback listing the stop requests, which `SwarmObserver::snapshot` counts. The factory records them.
pub type StopRequestLister = Arc<dyn Fn() -> Result<Vec<StopRequest>> + Send + Sync>;
/// Callback returning whether the operator paused the issue of the agent that a stop request is for.
pub type PausedAgentCheck = Arc<dyn Fn(&StopRequest) -> Result<bool> + Send + Sync>;
/// Optional callback telling one agent, named by terminal address or name, to continue after a stop request.
pub type ResumeHook = Arc<dyn Fn(&str) -> Result<()> + Send + Sync>;
/// Optional callback ending the cooldowns of a harness and its models. It returns whether any was running.
pub type EndCooldownHook = Arc<dyn Fn(&str) -> Result<bool> + Send + Sync>;
/// Callback returning how long the operator can undo a change of the polling state.
pub type UndoTime = Arc<dyn Fn() -> Duration + Send + Sync>;
/// Callback having the daemon look now whether an archon is due.
pub type DueArchonsHook = Arc<dyn Fn() -> Result<()> + Send + Sync>;
/// Callback logging a failure that no caller waits for, after the name of the call that failed.
pub type FailureLog = Arc<dyn Fn(&str, &Error) + Send + Sync>;
/// Clock returning the current Unix epoch second.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// Thread-safe handle shared by the `swarm` RPC server capabilities.
#[derive(Clone)]
pub struct SwarmHandle {
    pub state: InMemorySwarmState,
    pub log_hub: Arc<LogHub>,
    pub shutdown: ShutdownSignal,
    pub list_terminals: TerminalLister,
    pub on_polling_change: Option<PollingHook>,
    pub send_terminal: Option<SendHook>,
    pub kill_terminal: Option<KillHook>,
    pub launch_stop: LaunchStopHook,
    pub stop_requests: StopRequestLister,
    pub resume_agent: Option<ResumeHook>,
    pub is_paused_agent: PausedAgentCheck,
    pub end_cooldown: Option<EndCooldownHook>,
    pub undo_time: UndoTime,
    pub wake_due_archons: DueArchonsHook,
    pub log_failure: FailureLog,
    pub now_epoch_secs: Clock,
    /// Optional archon backend powering `MailboxIngress` and `ArchonControl`.
    pub persistent: Option<Arc<dyn ArchonSwarmBackend>>,
}

impl SwarmHandle {
    /// Creates a handle that runs no agent and has no hook set, for servers in tests.
    #[must_use]
    pub fn idle() -> Self {
        Self {
            state: InMemorySwarmState::new(),
            log_hub: Arc::new(LogHub::new(1)),
            shutdown: ShutdownSignal::detached(),
            list_terminals: Arc::new(|| Ok(Vec::new())),
            on_polling_change: None,
            send_terminal: None,
            kill_terminal: None,
            launch_stop: Arc::new(|_| Ok(None)),
            stop_requests: Arc::new(|| Ok(Vec::new())),
            resume_agent: None,
            is_paused_agent: Arc::new(|_| Ok(false)),
            end_cooldown: None,
            undo_time: Arc::new(|| Duration::from_secs(8)),
            wake_due_archons: Arc::new(|| Ok(())),
            log_failure: Arc::new(|_, _| {}),
            now_epoch_secs: Arc::new(|| 100),
            persistent: None,
        }
    }

    /// Asks the daemon for a pass and ends its rest, so the pass starts now instead of at the next interval.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Ipc`] if the swarm state cannot be written.
    pub fn request_pass(&self) -> egregore_contracts::Result<()> {
        self.state.request_pass()?;
        self.shutdown.wake();
        Ok(())
    }

    /// Asks a daemon that polls for a pass, and one that stands by for an observation. Either starts now.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Ipc`] if the swarm state cannot be read or written.
    pub fn request_look(&self) -> egregore_contracts::Result<()> {
        if self.state.polling_state()?.stands_by() {
            self.state.request_observation()?;
        } else {
            self.state.request_pass()?;
        }
        self.shutdown.wake();
        Ok(())
    }

    /// Hands a polling state that just came into force to `on_polling_change`.
    pub(crate) fn report_polling(&self, state: DaemonPollingState, updated_at: u64) -> Result<()> {
        self.on_polling_change.as_ref().map_or(Ok(()), |hook| hook(state, updated_at))
    }
}

impl fmt::Debug for SwarmHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SwarmHandle")
            .field("state", &self.state)
            .field("log_hub", &self.log_hub)
            .finish_non_exhaustive()
    }
}
