//! Manages warm `on_demand` persistent-agent stdio workers with idle-TTL hibernation, turn
//! timeouts, proactive context-handoff rotation, live event streaming, and interactive attach
//! pause/resume.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use egregore_config::context_limit::{require_pi_window, without_window_tag};
use egregore_contracts::ContextLimit;
use egregore_contracts::error::{Error, Result};
use egregore_contracts::usage::AllowanceLimit;
use egregore_harness_adapters::stdio::codec_for;
use egregore_harness_core::HarnessKind;
use egregore_harness_core::stdio::{StdioCodec, TurnOutcome, TurnUsage, WorkerEvent};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tokio::time::{self, timeout};

/// Dedicated prompt sent before rotating a session that reached its handoff point.
pub const HANDOFF_TURN_PROMPT: &str = "\
Context budget reached. Write a compact, state-only handoff note for your next fresh session:\n\
1. Active goals, open threads, and pending commitments.\n\
2. Key facts or IDs needed immediately on the next wake.\n\
3. A single line listing discarded topics that are no longer active.\n\
Output only the handoff note text.";

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const ABORT_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const GRACEFUL_EXIT_TIMEOUT: Duration = Duration::from_millis(500);
const EVENT_CHANNEL_CAPACITY: usize = 256;
/// Share of a model's context window at which a session hands off when that comes before its limit, so that the harness
/// does not compact it first.
pub(crate) const HANDOFF_WINDOW_PERCENT: u64 = 80;
const STDERR_TAIL_LINES: usize = 16;

/// Spawn command and lifecycle limits for one persistent-agent stdio worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerSpawnConfig {
    pub agent_name: String,
    pub harness: HarnessKind,
    pub model: String,
    /// The command that starts the worker in its scope, which goes before `argv`, or nothing on a host without limits.
    /// Each spawn names a new scope, so a change here leaves a warm worker running.
    pub scope: Vec<String>,
    /// Command line (optional sandbox wrapper followed by harness stdio command).
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    pub idle_ttl_secs: u64,
    /// Stops a turn when its harness emits no decodable event for this duration.
    pub stall_after: Duration,
    pub context_limit: ContextLimit,
}

/// Normalized spawn signature used to detect live config reloads (sandbox, model, prompt, sockets,
/// or harness changes) while ignoring session-resume flags.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WorkerFingerprint {
    harness: HarnessKind,
    model: String,
    argv_without_resume: Vec<String>,
    cwd: PathBuf,
}

impl WorkerFingerprint {
    fn from_config(config: &WorkerSpawnConfig) -> Self {
        let mut normalized = Vec::with_capacity(config.argv.len());
        let mut iter = config.argv.iter();
        while let Some(arg) = iter.next() {
            if matches!(arg.as_str(), "--resume" | "--session") {
                let _skipped: Option<&String> = iter.next();
                continue;
            }
            normalized.push(arg.clone());
        }
        Self {
            harness: config.harness,
            model: config.model.clone(),
            argv_without_resume: normalized,
            cwd: config.cwd.clone(),
        }
    }
}

/// Captured handoff note produced right before retiring a session at its handoff point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffCapture {
    pub note: String,
    pub session_id: Option<String>,
}

/// Completed output of one turn executed by [`WarmWorkerPool`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerTurnOutput {
    pub session_id: Option<String>,
    pub final_text: String,
    pub usage: TurnUsage,
    pub context_tokens: u64,
    pub cost_microusd: u64,
    pub outcome: TurnOutcome,
    pub error_text: Option<String>,
    pub rate_limit_resets_at: Option<u64>,
    /// The limits that the harness last reported during the turn. Empty when it reported none.
    pub allowance: Vec<AllowanceLimit>,
    pub handoff_captured: Option<HandoffCapture>,
}

impl WorkerTurnOutput {
    /// Returns the output of a turn that the machine config stopped before the harness received its prompt.
    fn refused(reason: &Error) -> Self {
        Self {
            session_id: None,
            final_text: String::new(),
            usage: TurnUsage::default(),
            context_tokens: 0,
            cost_microusd: 0,
            outcome: TurnOutcome::Refused,
            error_text: Some(reason.to_string()),
            rate_limit_resets_at: None,
            allowance: Vec::new(),
            handoff_captured: None,
        }
    }
}

/// Structured live event broadcast for `egregore archon tail`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerLogEvent {
    pub agent_name: String,
    pub event: WorkerEvent,
}

/// Point-in-time status of one warm worker tracked in [`WarmWorkerPool`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerStateSnapshot {
    pub agent_name: String,
    pub is_running: bool,
    pub session_id: Option<String>,
    pub last_context_tokens: u64,
    pub idle_until: Option<u64>,
}

/// Checked-out worker handle allowing a turn to run without holding the pool lock.
pub struct CheckedOutWorker {
    worker: Option<WarmWorker>,
    stale_to_shutdown: Option<WarmWorker>,
    events_tx: broadcast::Sender<WorkerLogEvent>,
}

impl fmt::Debug for CheckedOutWorker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CheckedOutWorker").field("warm", &self.worker.is_some()).finish_non_exhaustive()
    }
}

/// Result of running a checked-out worker turn, returned to [`WarmWorkerPool::checkin_worker`].
pub struct CompletedWorkerTurn {
    pub output: Result<WorkerTurnOutput>,
    worker: Option<WarmWorker>,
}

impl fmt::Debug for CompletedWorkerTurn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompletedWorkerTurn").field("kept_warm", &self.worker.is_some()).finish_non_exhaustive()
    }
}

impl CheckedOutWorker {
    /// Executes one prompt, and a handoff turn when the context reached `config.context_limit` or 80% of the model's
    /// window during it, without holding the pool lock.
    pub async fn run_turn(mut self, config: &WorkerSpawnConfig, prompt: &str, now_secs: u64) -> CompletedWorkerTurn {
        if let Some(stale) = self.stale_to_shutdown.take() {
            drop(stale.shutdown().await);
        }
        let mut worker = match self.worker.take() {
            Some(existing) => existing,
            None => match WarmWorker::spawn(config, &self.events_tx).await {
                Ok(spawned) => spawned,
                Err(err) => return CompletedWorkerTurn { output: Err(err), worker: None },
            },
        };
        worker.idle_until = None;
        if let Err(err) = worker.require_window_for(config) {
            drop(worker.shutdown().await);
            return CompletedWorkerTurn { output: Ok(WorkerTurnOutput::refused(&err)), worker: None };
        }
        let raw = match worker.execute_prompt(&config.agent_name, prompt, config.stall_after, &self.events_tx).await {
            Ok(raw) => raw,
            Err(err) => {
                drop(worker.shutdown().await);
                return CompletedWorkerTurn { output: Err(err), worker: None };
            }
        };
        let context_tokens = raw.context_usage.context_tokens();
        if context_tokens > 0 {
            worker.last_context_tokens = context_tokens;
        }
        let observed_tokens = worker.last_context_tokens;

        let mut handoff_captured = None;
        let mut must_hibernate = raw.stream_closed || raw.outcome != TurnOutcome::Success || config.idle_ttl_secs == 0;

        // A harness that compacted during the turn ends it below the peak that the session reached.
        let reached_tokens = raw.peak_context_tokens.max(observed_tokens);

        if !raw.stream_closed
            && raw.outcome == TurnOutcome::Success
            && reached_tokens >= handoff_point(config.context_limit.tokens(), worker.context_window)
        {
            if let Ok(handoff) = worker
                .execute_prompt(&config.agent_name, HANDOFF_TURN_PROMPT, config.stall_after, &self.events_tx)
                .await
                && handoff.outcome == TurnOutcome::Success
                && !handoff.final_text.trim().is_empty()
            {
                handoff_captured = Some(HandoffCapture {
                    note: handoff.final_text.trim().to_owned(),
                    session_id: handoff.session_id.or_else(|| raw.session_id.clone()),
                });
            }
            must_hibernate = true;
        }

        let kept_worker = if must_hibernate {
            drop(worker.shutdown().await);
            None
        } else {
            worker.idle_until = Some(now_secs.saturating_add(config.idle_ttl_secs));
            Some(worker)
        };

        CompletedWorkerTurn {
            output: Ok(WorkerTurnOutput {
                session_id: raw.session_id,
                final_text: raw.final_text,
                usage: raw.usage,
                context_tokens: observed_tokens,
                cost_microusd: raw.cost_microusd,
                outcome: raw.outcome,
                error_text: raw.error_text,
                rate_limit_resets_at: raw.rate_limit_resets_at,
                allowance: raw.allowance,
                handoff_captured,
            }),
            worker: kept_worker,
        }
    }
}

struct WarmWorker {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: Lines<BufReader<ChildStdout>>,
    stderr_tail: Arc<StdMutex<VecDeque<String>>>,
    stderr_drain: JoinHandle<()>,
    codec: Box<dyn StdioCodec>,
    fingerprint: WorkerFingerprint,
    session_id: Option<String>,
    /// Model that the harness said the session runs.
    model: Option<String>,
    context_window: Option<u64>,
    last_context_tokens: u64,
    idle_until: Option<u64>,
}

impl WarmWorker {
    async fn spawn(config: &WorkerSpawnConfig, events_tx: &broadcast::Sender<WorkerLogEvent>) -> Result<Self> {
        let mut line = config.scope.iter().chain(&config.argv);
        let program = line.next().filter(|_| !config.argv.is_empty()).ok_or_else(|| {
            Error::Config(format!("persistent agent `{}` has an empty worker command", config.agent_name))
        })?;
        let mut command = Command::new(program);
        command
            .args(line)
            .current_dir(&config.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn()?;
        let stdin =
            child.stdin.take().ok_or_else(|| Error::Io(io::Error::other("worker child missing piped stdin")))?;
        let stdout =
            child.stdout.take().ok_or_else(|| Error::Io(io::Error::other("worker child missing piped stdout")))?;
        let stderr =
            child.stderr.take().ok_or_else(|| Error::Io(io::Error::other("worker child missing piped stderr")))?;
        // Drain stderr continuously so verbose harness logs never fill the OS pipe buffer, while retaining
        // a small tail of recent lines to surface root causes when a worker exits prematurely.
        let stderr_tail = Arc::new(StdMutex::new(VecDeque::with_capacity(STDERR_TAIL_LINES)));
        let tail_writer = Arc::clone(&stderr_tail);
        let stderr_drain = tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(mut buf) = tail_writer.lock() {
                    if buf.len() >= STDERR_TAIL_LINES {
                        let _evicted: Option<String> = buf.pop_front();
                    }
                    buf.push_back(trimmed.chars().take(240).collect());
                }
            }
        });
        let codec = codec_for(config.harness);
        let mut worker = Self {
            child,
            stdin: Some(stdin),
            stdout: BufReader::new(stdout).lines(),
            stderr_tail,
            stderr_drain,
            codec,
            fingerprint: WorkerFingerprint::from_config(config),
            session_id: None,
            model: None,
            context_window: None,
            last_context_tokens: 0,
            idle_until: None,
        };
        if let Some(handshake) = worker.codec.initial_handshake() {
            worker.write_line(&handshake).await?;
            drop(timeout(HANDSHAKE_TIMEOUT, worker.read_handshake(&config.agent_name, events_tx)).await);
        }
        Ok(worker)
    }

    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    async fn write_line(&mut self, line: &str) -> Result<()> {
        let stdin = self.stdin.as_mut().ok_or_else(|| Error::Io(io::Error::other("worker stdin is already closed")))?;
        stdin.write_all(line.as_bytes()).await?;
        stdin.write_all(b"\n").await?;
        stdin.flush().await?;
        Ok(())
    }

    async fn read_handshake(&mut self, agent_name: &str, events_tx: &broadcast::Sender<WorkerLogEvent>) {
        while let Ok(Some(line)) = self.stdout.next_line().await {
            let mut started = false;
            for event in self.codec.decode_line(&line) {
                if let WorkerEvent::SessionStarted { ref session_id } = event {
                    self.session_id = Some(session_id.clone());
                    started = true;
                }
                self.record_model(&event);
                drop(events_tx.send(WorkerLogEvent { agent_name: agent_name.to_owned(), event }));
            }
            if started {
                return;
            }
        }
    }

    /// Keeps the session's model and that model's context window as the harness reports them.
    fn record_model(&mut self, event: &WorkerEvent) {
        match event {
            WorkerEvent::ModelStarted { model } if self.model.as_ref() != Some(model) => {
                self.model = Some(model.clone());
                self.context_window = None;
            }
            WorkerEvent::ContextWindow { model, tokens }
                if self.model.as_deref().is_some_and(|own| without_window_tag(own) == without_window_tag(model)) =>
            {
                self.context_window = Some(*tokens);
            }
            WorkerEvent::ModelStarted { .. }
            | WorkerEvent::ContextWindow { .. }
            | WorkerEvent::SessionStarted { .. }
            | WorkerEvent::TurnStarted
            | WorkerEvent::TextDelta { .. }
            | WorkerEvent::ToolCall { .. }
            | WorkerEvent::Usage { .. }
            | WorkerEvent::AllowanceRead { .. }
            | WorkerEvent::RateLimited { .. }
            | WorkerEvent::TurnCompleted { .. } => {}
        }
    }

    /// Refuses a written limit above the window that pi reported in the handshake, before pi receives a prompt.
    fn require_window_for(&self, config: &WorkerSpawnConfig) -> Result<()> {
        match (config.harness, self.context_window) {
            (HarnessKind::Pi, Some(window)) => require_pi_window(&config.context_limit, &config.model, window),
            _ => Ok(()),
        }
    }

    async fn execute_prompt(
        &mut self,
        agent_name: &str,
        prompt: &str,
        stall_after: Duration,
        events_tx: &broadcast::Sender<WorkerLogEvent>,
    ) -> Result<RawTurnResult> {
        let stall_after = stall_after.max(Duration::from_millis(1));
        let encoded = self.codec.encode_turn(prompt);
        match timeout(stall_after, self.write_line(&encoded)).await {
            Ok(Ok(())) => {}
            // The worker exited before it read the prompt. Read on, because its stderr says why.
            Ok(Err(Error::Io(err))) if err.kind() == io::ErrorKind::BrokenPipe => {}
            Ok(Err(err)) => return Err(err),
            Err(_) => return Ok(self.stalled_turn_result(stall_after)),
        }

        match self.read_turn_events(agent_name, stall_after, events_tx).await {
            Ok(Some(result)) => Ok(result),
            Ok(None) => {
                if let Some(abort) = self.codec.encode_abort() {
                    // Use a short bound so a full unread pipe cannot stall shutdown for another full stall window.
                    drop(timeout(stall_after.min(ABORT_WRITE_TIMEOUT), self.write_line(&abort)).await);
                }
                Ok(self.stalled_turn_result(stall_after))
            }
            Err(err) => Err(err),
        }
    }

    fn stalled_turn_result(&self, stall_after: Duration) -> RawTurnResult {
        RawTurnResult {
            session_id: self.session_id.clone(),
            final_text: String::new(),
            usage: TurnUsage::default(),
            context_usage: TurnUsage::default(),
            peak_context_tokens: 0,
            cost_microusd: 0,
            outcome: TurnOutcome::Error,
            error_text: Some(format!(
                "turn stalled: {} reported no events for {stall_after:?}",
                self.codec.harness().as_str()
            )),
            rate_limit_resets_at: None,
            allowance: Vec::new(),
            stream_closed: true,
        }
    }

    async fn read_turn_events(
        &mut self,
        agent_name: &str,
        stall_after: Duration,
        events_tx: &broadcast::Sender<WorkerLogEvent>,
    ) -> Result<Option<RawTurnResult>> {
        let mut streamed_text = String::new();
        let mut latest_usage = TurnUsage::default();
        let mut peak_context_tokens = 0_u64;
        let mut saw_rate_limit = None::<String>;
        let mut rate_limit_resets_at = None::<u64>;
        let mut allowance = Vec::new();
        let mut deadline = time::Instant::now() + stall_after;

        loop {
            let line = match time::timeout_at(deadline, self.stdout.next_line()).await {
                Ok(Ok(Some(line))) => line,
                Ok(Ok(None)) => break,
                Ok(Err(err)) => return Err(err.into()),
                Err(_) => return Ok(None),
            };
            let events = self.codec.decode_line(&line);
            // Only decodable events reset the stall window. Non-protocol lines do not prove tool progress.
            if !events.is_empty() {
                deadline = time::Instant::now() + stall_after;
            }
            for event in events {
                drop(events_tx.send(WorkerLogEvent { agent_name: agent_name.to_owned(), event: event.clone() }));
                self.record_model(&event);
                match event {
                    WorkerEvent::SessionStarted { session_id } => {
                        self.session_id = Some(session_id);
                    }
                    WorkerEvent::TextDelta { text } => {
                        streamed_text.push_str(&text);
                    }
                    WorkerEvent::Usage { usage } => {
                        latest_usage = usage;
                        peak_context_tokens = peak_context_tokens.max(usage.context_tokens());
                    }
                    WorkerEvent::AllowanceRead { limits } => allowance = limits,
                    WorkerEvent::RateLimited { resets_at, detail } => {
                        saw_rate_limit = Some(detail);
                        if resets_at.is_some() {
                            rate_limit_resets_at = resets_at;
                        }
                    }
                    WorkerEvent::TurnStarted
                    | WorkerEvent::ToolCall { .. }
                    | WorkerEvent::ModelStarted { .. }
                    | WorkerEvent::ContextWindow { .. } => {}
                    WorkerEvent::TurnCompleted {
                        session_id,
                        final_text,
                        usage,
                        cost_microusd,
                        outcome,
                        error_text,
                    } => {
                        if let Some(id) = session_id {
                            self.session_id = Some(id);
                        }
                        // Total turn usage comes from `result.usage` (cumulative billing across tool calls), while
                        // current context window size comes from the last per-message assistant usage when present.
                        let total_usage = if usage.is_empty() { latest_usage } else { usage };
                        let context_usage = if latest_usage.is_empty() { usage } else { latest_usage };
                        let effective_text = if final_text.is_empty() { streamed_text } else { final_text };
                        let (effective_outcome, effective_error) = match (outcome, saw_rate_limit) {
                            (TurnOutcome::Success, Some(detail)) if effective_text.is_empty() => {
                                (TurnOutcome::RateLimited, Some(detail))
                            }
                            (out, _) => (out, error_text),
                        };
                        return Ok(Some(RawTurnResult {
                            session_id: self.session_id.clone(),
                            final_text: effective_text,
                            usage: total_usage,
                            context_usage,
                            peak_context_tokens,
                            cost_microusd,
                            outcome: effective_outcome,
                            error_text: effective_error,
                            rate_limit_resets_at,
                            allowance,
                            stream_closed: false,
                        }));
                    }
                }
            }
        }

        // Give the stderr drain a brief moment to collect final error lines when stdout closes early.
        time::sleep(Duration::from_millis(20)).await;
        let stderr_detail = self
            .stderr_tail
            .lock()
            .ok()
            .filter(|buf| !buf.is_empty())
            .map(|buf| buf.iter().cloned().collect::<Vec<_>>().join(" | "));
        let error_text = match stderr_detail {
            Some(detail) => format!("worker closed stdout before completing turn: {detail}"),
            None => "worker closed stdout before completing turn".to_owned(),
        };

        Ok(Some(RawTurnResult {
            session_id: self.session_id.clone(),
            final_text: streamed_text,
            usage: latest_usage,
            context_usage: latest_usage,
            peak_context_tokens,
            cost_microusd: 0,
            outcome: TurnOutcome::Error,
            error_text: Some(error_text),
            rate_limit_resets_at,
            allowance,
            stream_closed: true,
        }))
    }

    async fn shutdown(mut self) -> Option<String> {
        // Close stdin first so harnesses that exit on EOF flush their session files cleanly.
        drop(self.stdin.take());
        let exited = timeout(GRACEFUL_EXIT_TIMEOUT, self.child.wait()).await;
        if !matches!(exited, Ok(Ok(_))) {
            drop(self.child.kill().await);
            drop(self.child.wait().await);
        }
        self.stderr_drain.abort();
        drop(time::timeout(Duration::from_millis(50), self.stderr_drain).await);
        self.session_id
    }
}

struct RawTurnResult {
    session_id: Option<String>,
    final_text: String,
    usage: TurnUsage,
    context_usage: TurnUsage,
    /// Most context tokens any message of the turn reported.
    peak_context_tokens: u64,
    cost_microusd: u64,
    outcome: TurnOutcome,
    error_text: Option<String>,
    rate_limit_resets_at: Option<u64>,
    allowance: Vec<AllowanceLimit>,
    stream_closed: bool,
}

/// Returns the context tokens at which a session hands off: its limit, or an earlier share of a known window.
fn handoff_point(limit: u64, window: Option<u64>) -> u64 {
    window.map_or(limit, |window| limit.min(window.saturating_mul(HANDOFF_WINDOW_PERCENT) / 100))
}

/// Pool of warm daemon-owned stdio workers keyed by persistent agent name.
pub struct WarmWorkerPool {
    workers: HashMap<String, WarmWorker>,
    in_flight: HashMap<String, (HarnessKind, String)>,
    attached: HashMap<String, Option<i32>>,
    events_tx: broadcast::Sender<WorkerLogEvent>,
}

impl fmt::Debug for WarmWorkerPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WarmWorkerPool")
            .field("active_workers", &self.workers.len())
            .field("in_flight", &self.in_flight.len())
            .field("attached_agents", &self.attached)
            .finish_non_exhaustive()
    }
}

impl Default for WarmWorkerPool {
    fn default() -> Self {
        Self::new()
    }
}

impl WarmWorkerPool {
    /// Creates an empty pool with a live event broadcast channel.
    #[must_use]
    pub fn new() -> Self {
        let (events_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Self { workers: HashMap::new(), in_flight: HashMap::new(), attached: HashMap::new(), events_tx }
    }

    /// Subscribes to live [`WorkerLogEvent`] frames across all managed workers.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<WorkerLogEvent> {
        self.events_tx.subscribe()
    }

    /// Returns a point-in-time snapshot for `agent_name`, if a worker handle exists.
    #[must_use]
    pub fn snapshot(&mut self, agent_name: &str) -> Option<WorkerStateSnapshot> {
        let worker = self.workers.get_mut(agent_name)?;
        let is_running = worker.is_alive();
        Some(WorkerStateSnapshot {
            agent_name: agent_name.to_owned(),
            is_running,
            session_id: worker.session_id.clone(),
            last_context_tokens: worker.last_context_tokens,
            idle_until: worker.idle_until,
        })
    }

    /// Returns `(agent_name, harness, model)` for every live warm or in-flight worker so Strata
    /// server tending keeps models in use alive.
    #[must_use]
    pub fn active_models(&mut self) -> Vec<(String, HarnessKind, String)> {
        let mut active = Vec::new();
        for (name, worker) in &mut self.workers {
            if worker.is_alive() {
                active.push((name.clone(), worker.fingerprint.harness, worker.fingerprint.model.clone()));
            }
        }
        for (name, (harness, model)) in &self.in_flight {
            active.push((name.clone(), *harness, model.clone()));
        }
        active
    }

    /// Checks out a worker for `config.agent_name` so the turn can run without holding the pool lock.
    ///
    /// Restarts an existing warm worker if its spawn configuration changed (for example after a live
    /// config reload or day/night slot switch).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if the agent is currently attached or already running a turn.
    pub fn checkout_worker(&mut self, config: &WorkerSpawnConfig) -> Result<CheckedOutWorker> {
        if self.attached.contains_key(&config.agent_name) {
            return Err(Error::Validation(format!(
                "persistent agent `{}` is attached interactively and cannot accept background turns",
                config.agent_name
            )));
        }
        if self.in_flight.contains_key(&config.agent_name) {
            return Err(Error::Validation(format!(
                "persistent agent `{}` already has a turn in flight",
                config.agent_name
            )));
        }
        let wanted = WorkerFingerprint::from_config(config);
        let mut reusable = None;
        let mut stale = None;
        if let Some(mut existing) = self.workers.remove(&config.agent_name) {
            if existing.is_alive() && existing.fingerprint == wanted {
                reusable = Some(existing);
            } else {
                stale = Some(existing);
            }
        }
        self.in_flight.insert(config.agent_name.clone(), (config.harness, config.model.clone()));
        Ok(CheckedOutWorker { worker: reusable, stale_to_shutdown: stale, events_tx: self.events_tx.clone() })
    }

    /// Returns a completed worker turn to the pool and releases its in-flight mark.
    ///
    /// # Errors
    ///
    /// Returns the error from [`CompletedWorkerTurn::output`] if the turn failed to spawn or read output.
    pub async fn checkin_worker(
        &mut self,
        agent_name: &str,
        completed: CompletedWorkerTurn,
    ) -> Result<WorkerTurnOutput> {
        self.in_flight.remove(agent_name);
        if let Some(worker) = completed.worker {
            if self.attached.contains_key(agent_name) {
                drop(worker.shutdown().await);
            } else {
                self.workers.insert(agent_name.to_owned(), worker);
            }
        }
        completed.output
    }

    /// Executes one wake turn for `config.agent_name`, reusing a warm worker when alive and
    /// performing proactive context rotation as [`CheckedOutWorker::run_turn`] does.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if the agent is currently attached interactively, or an error
    /// if spawning or writing to the worker fails.
    pub async fn run_turn(
        &mut self,
        config: &WorkerSpawnConfig,
        prompt: &str,
        now_secs: u64,
    ) -> Result<WorkerTurnOutput> {
        let checked_out = self.checkout_worker(config)?;
        let completed = checked_out.run_turn(config, prompt, now_secs).await;
        self.checkin_worker(&config.agent_name, completed).await
    }

    /// Hibernates every warm worker whose `idle_until` has expired at `now_secs` and returns their names.
    pub async fn hibernate_idle(&mut self, now_secs: u64) -> Vec<String> {
        let expired: Vec<String> = self
            .workers
            .iter()
            .filter_map(|(name, worker)| {
                (!self.attached.contains_key(name))
                    .then_some(worker.idle_until)
                    .flatten()
                    .filter(|&deadline| now_secs >= deadline)
                    .map(|_| name.clone())
            })
            .collect();
        for name in &expired {
            if let Some(worker) = self.workers.remove(name) {
                drop(worker.shutdown().await);
            }
        }
        expired
    }

    /// Hibernates one named worker cleanly and returns its last known session ID.
    pub async fn hibernate(&mut self, agent_name: &str) -> Option<String> {
        let worker = self.workers.remove(agent_name)?;
        worker.shutdown().await
    }

    /// Returns whether the agent is in a turn or attached interactively, so that its process must keep running.
    #[must_use]
    pub fn is_occupied(&self, agent_name: &str) -> bool {
        self.in_flight.contains_key(agent_name) || self.attached.contains_key(agent_name)
    }

    /// Returns the agents with a warm worker that are neither in `configured` nor occupied.
    #[must_use]
    pub fn idle_workers_outside(&self, configured: &BTreeSet<&str>) -> Vec<String> {
        let is_outside = |name: &&String| !configured.contains(name.as_str()) && !self.is_occupied(name);
        self.workers.keys().filter(is_outside).cloned().collect()
    }

    /// Hibernates any warm worker for `agent_name` and marks it attached so background turns wait.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if a background turn is currently in flight for `agent_name`.
    pub async fn prepare_attach(&mut self, agent_name: &str, caller_pid: Option<i32>) -> Result<Option<String>> {
        if self.in_flight.contains_key(agent_name) {
            return Err(Error::Validation(format!(
                "persistent agent `{agent_name}` is currently working; wait for the turn to finish before attaching"
            )));
        }
        self.attached.insert(agent_name.to_owned(), caller_pid);
        Ok(self.hibernate(agent_name).await)
    }

    /// Releases the interactive attach lock for `agent_name`.
    pub fn complete_attach(&mut self, agent_name: &str) {
        self.attached.remove(agent_name);
    }

    /// Releases attach locks whose owning CLI process (`caller_pid`) is no longer alive, returning the
    /// agent names released.
    pub fn reap_dead_attaches(&mut self) -> Vec<String> {
        let dead: Vec<String> = self
            .attached
            .iter()
            .filter_map(|(name, pid)| {
                let pid = (*pid)?;
                if pid <= 0 {
                    return None;
                }
                let proc_entry = format!("/proc/{pid}");
                (!Path::new(&proc_entry).exists()).then(|| name.clone())
            })
            .collect();
        for name in &dead {
            self.attached.remove(name);
        }
        dead
    }

    /// Returns whether `agent_name` is currently locked for interactive attach.
    #[must_use]
    pub fn is_attached(&self, agent_name: &str) -> bool {
        self.attached.contains_key(agent_name)
    }

    /// Cleanly terminates all warm workers on daemon shutdown.
    pub async fn shutdown_all(&mut self) {
        let names: Vec<String> = self.workers.keys().cloned().collect();
        for name in names {
            if let Some(worker) = self.workers.remove(&name) {
                drop(worker.shutdown().await);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use egregore_contracts::ContextLimit;
    use egregore_harness_core::HarnessKind;
    use egregore_harness_core::stdio::{TurnOutcome, WorkerEvent};
    use egregore_test_support::write_executable;

    use super::{HANDOFF_TURN_PROMPT, WarmWorker, WarmWorkerPool, WorkerSpawnConfig};

    fn scratch(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("egregore-worker-pool-{label}-{}", std::process::id()));
        drop(fs::remove_dir_all(&dir));
        fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    fn fake_claude_worker(dir: &Path, input_tokens: u64) -> PathBuf {
        let script = dir.join("fake-claude.sh");
        let body = format!(
            "#!/bin/sh\n\
             count=0\n\
             printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sess-fake-1\"}}'\n\
             while IFS= read -r line; do\n\
               count=$((count + 1))\n\
               case \"$line\" in\n\
                 *\"Context budget reached\"*)\n\
                   printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"session_id\":\"sess-fake-1\",\"result\":\"Handoff: thread 7 open; discarded: stale alerts.\",\"total_cost_usd\":0.001,\"usage\":{{\"input_tokens\":50,\"output_tokens\":10}}}}'\n\
                   ;;\n\
                 *)\n\
                   printf '{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"turn-%d-pid-%d\"}}],\"usage\":{{\"input_tokens\":{input_tokens},\"output_tokens\":10}}}}}}\\n' \"$count\" \"$$\"\n\
                   printf '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"session_id\":\"sess-fake-1\",\"result\":\"turn-%d-pid-%d\",\"total_cost_usd\":0.005,\"usage\":{{\"input_tokens\":{input_tokens},\"output_tokens\":10}}}}\\n' \"$count\" \"$$\"\n\
                   ;;\n\
               esac\n\
             done\n"
        );
        write_executable(&script, &body).expect("write fake script");
        script
    }

    fn spawn_config(agent: &str, script: &Path, cwd: &Path, idle_ttl_secs: u64, limit: u64) -> WorkerSpawnConfig {
        WorkerSpawnConfig {
            agent_name: agent.to_owned(),
            harness: HarnessKind::Claude,
            model: "sonnet".to_owned(),
            scope: Vec::new(),
            argv: vec![script.display().to_string()],
            cwd: cwd.to_path_buf(),
            idle_ttl_secs,
            stall_after: Duration::from_secs(10),
            context_limit: ContextLimit::Set { tokens: limit, key: "archons.herald.context_limit".to_owned() },
        }
    }

    #[tokio::test]
    async fn reuses_warm_worker_across_turns_and_hibernates_after_idle_ttl() {
        // Setup
        let dir = scratch("warm-reuse");
        let script = fake_claude_worker(&dir, 1_000);
        let cfg = spawn_config("herald", &script, &dir, 60, 300_000);
        let mut pool = WarmWorkerPool::new();
        let mut rx = pool.subscribe();

        // Execute
        let turn1 = pool.run_turn(&cfg, "first wake", 1_000).await.expect("turn 1");
        let turn2 = pool.run_turn(&cfg, "second wake", 1_010).await.expect("turn 2");
        let active = pool.active_models();
        let still_warm = pool.hibernate_idle(1_050).await;
        let hibernated = pool.hibernate_idle(1_070).await;

        // Assert
        assert_eq!(turn1.outcome, TurnOutcome::Success);
        assert_eq!(turn1.session_id.as_deref(), Some("sess-fake-1"));
        assert!(turn1.final_text.starts_with("turn-1-pid-"));
        assert!(turn2.final_text.starts_with("turn-2-pid-"));
        let pid1 = turn1.final_text.split("pid-").nth(1).expect("pid1");
        let pid2 = turn2.final_text.split("pid-").nth(1).expect("pid2");
        assert_eq!(pid1, pid2);
        assert_eq!(active, vec![("herald".to_owned(), HarnessKind::Claude, "sonnet".to_owned())]);
        assert!(still_warm.is_empty());
        assert_eq!(hibernated, vec!["herald".to_owned()]);
        assert!(pool.snapshot("herald").is_none());
        let first_event = rx.try_recv().expect("broadcast event");
        assert_eq!(first_event.agent_name, "herald");
        assert!(matches!(first_event.event, WorkerEvent::SessionStarted { .. }));

        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn only_a_worker_that_is_neither_configured_nor_in_a_turn_is_idle_outside_the_config() {
        // Setup
        let dir = scratch("outside");
        let script = fake_claude_worker(&dir, 1_000);
        let mut pool = WarmWorkerPool::new();
        for agent in ["herald", "scribe", "smith"] {
            drop(pool.run_turn(&spawn_config(agent, &script, &dir, 600, 300_000), "wake", 100).await.expect("turn"));
        }
        let busy = pool.checkout_worker(&spawn_config("smith", &script, &dir, 600, 300_000)).expect("checkout");

        // Execute
        let outside = pool.idle_workers_outside(&BTreeSet::from(["scribe"]));

        // Assert
        assert_eq!(outside, ["herald"]);
        drop(busy);
        pool.shutdown_all().await;
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn config_change_restarts_warm_worker_with_new_process() {
        // Setup
        let dir = scratch("reload");
        let script = fake_claude_worker(&dir, 1_000);
        let cfg1 = spawn_config("herald", &script, &dir, 600, 300_000);
        let mut cfg2 = cfg1.clone();
        cfg2.model = "opus".to_owned();
        let mut pool = WarmWorkerPool::new();

        // Execute
        let turn1 = pool.run_turn(&cfg1, "before reload", 100).await.expect("turn 1");
        let turn2 = pool.run_turn(&cfg2, "after reload", 110).await.expect("turn 2");
        pool.shutdown_all().await;

        // Assert
        let pid1 = turn1.final_text.split("pid-").nth(1).expect("pid1");
        let pid2 = turn2.final_text.split("pid-").nth(1).expect("pid2");
        assert_ne!(pid1, pid2, "changing model/config must respawn the warm worker");

        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn a_new_scope_leaves_a_warm_worker_running() {
        // Setup
        let dir = scratch("scope");
        let script = fake_claude_worker(&dir, 1_000);
        let scoped = |unit: &str| WorkerSpawnConfig {
            scope: vec!["/usr/bin/env".to_owned(), format!("SCOPE={unit}")],
            ..spawn_config("herald", &script, &dir, 600, 300_000)
        };
        let mut pool = WarmWorkerPool::new();

        // Execute
        let turn1 = pool.run_turn(&scoped("one"), "first wake", 100).await.expect("turn 1");
        let turn2 = pool.run_turn(&scoped("two"), "second wake", 110).await.expect("turn 2");
        pool.shutdown_all().await;

        // Assert
        let pid1 = turn1.final_text.split("pid-").nth(1).expect("pid1");
        let pid2 = turn2.final_text.split("pid-").nth(1).expect("pid2");
        assert_eq!(pid1, pid2);
    }

    #[tokio::test]
    async fn multi_tool_claude_turn_uses_last_assistant_usage_for_context_and_result_for_totals() {
        // Setup: 5 assistant calls of 40k context each, result sums to 200k (> limit 150k).
        let dir = scratch("multi-tool");
        let script = dir.join("fake-multitool.sh");
        let body = "#!/bin/sh\n\
            printf '%s\\n' '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sess-mt\"}'\n\
            while IFS= read -r line; do\n\
              printf '%s\\n' '{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"name\":\"Bash\"}],\"usage\":{\"input_tokens\":40000,\"output_tokens\":100}}}'\n\
              printf '%s\\n' '{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"done\"}],\"usage\":{\"input_tokens\":42000,\"output_tokens\":120}}}'\n\
              printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"session_id\":\"sess-mt\",\"result\":\"done\",\"total_cost_usd\":0.02,\"usage\":{\"input_tokens\":200000,\"output_tokens\":500}}'\n\
            done\n";
        write_executable(&script, body).expect("write");
        let cfg = spawn_config("herald", &script, &dir, 600, 150_000);
        let mut pool = WarmWorkerPool::new();

        // Execute
        let out = pool.run_turn(&cfg, "multi tool", 500).await.expect("turn");
        let still_warm = pool.snapshot("herald").is_some();
        pool.shutdown_all().await;

        // Assert
        assert_eq!(out.context_tokens, 42_120, "context window reflects last assistant call, not summed result");
        assert_eq!(out.usage.input_tokens, 200_000, "batch totals keep cumulative result usage");
        assert!(out.handoff_captured.is_none(), "must not prematurely rotate below real context cap");
        assert!(still_warm);

        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn triggers_proactive_handoff_turn_and_retires_worker_at_the_context_limit() {
        // Setup
        let dir = scratch("handoff");
        let script = fake_claude_worker(&dir, 300_000);
        let cfg = spawn_config("herald", &script, &dir, 600, 300_000);
        let mut pool = WarmWorkerPool::new();

        // Execute
        let result = pool.run_turn(&cfg, "big wake", 2_000).await.expect("turn");

        // Assert
        assert!(HANDOFF_TURN_PROMPT.contains("Context budget reached"));
        assert_eq!(result.outcome, TurnOutcome::Success);
        assert_eq!(result.context_tokens, 300_010);
        let handoff = result.handoff_captured.expect("handoff captured");
        assert_eq!(handoff.note, "Handoff: thread 7 open; discarded: stale alerts.");
        assert_eq!(handoff.session_id.as_deref(), Some("sess-fake-1"));
        assert!(pool.snapshot("herald").is_none(), "worker must retire after handoff rotation");

        drop(fs::remove_dir_all(&dir));
    }

    /// Writes a fake Claude that runs one wake of an assistant message per entry of `usages` on a model with
    /// `window`, and answers the handoff prompt with a note.
    fn fake_claude_wake(dir: &Path, window: u64, usages: &[u64]) -> PathBuf {
        let messages: String = usages
            .iter()
            .map(|tokens| {
                format!(
                    "printf '%s\\n' '{{\"type\":\"assistant\",\"message\":{{\"content\":[],\"usage\":{{\"input_tokens\":{tokens}}}}}}}'\n"
                )
            })
            .collect();
        let result = |text: &str| {
            format!(
                "printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"session_id\":\"sess-w\",\"result\":\"{text}\",\"modelUsage\":{{\"claude-sonnet-5-6\":{{\"contextWindow\":{window}}}}}}}'\n"
            )
        };
        let script = dir.join("fake-claude-wake.sh");
        let body = format!(
            "#!/bin/sh\n\
             printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"sess-w\",\"model\":\"claude-sonnet-5-6\"}}'\n\
             while IFS= read -r line; do\n\
             case \"$line\" in\n\
             *\"Context budget reached\"*)\n{}  ;;\n\
             *)\n{messages}{}  ;;\n\
             esac\n\
             done\n",
            result("note"),
            result("done"),
        );
        write_executable(&script, &body).expect("write fake script");
        script
    }

    #[tokio::test]
    async fn a_session_hands_off_at_the_lower_of_its_limit_and_80_percent_of_the_models_window() {
        // Setup: the window, the usage of each message of the wake, and whether the session hands off.
        let cases: [(u64, &[u64], Handoff); 5] = [
            (1_000_000, &[299_999], Handoff::NotAsked),
            (1_000_000, &[300_000], Handoff::Captured),
            (200_000, &[159_999], Handoff::NotAsked),
            (200_000, &[160_000], Handoff::Captured),
            (1_000_000, &[310_000, 40_000], Handoff::Captured),
        ];

        for (index, (window, usages, expected)) in cases.into_iter().enumerate() {
            let dir = scratch(&format!("handoff-point-{index}"));
            let script = fake_claude_wake(&dir, window, usages);
            let cfg = spawn_config("herald", &script, &dir, 600, 300_000);
            let mut pool = WarmWorkerPool::new();

            // Execute
            let result = pool.run_turn(&cfg, "wake", 1_000).await.expect("turn");
            let handoff = if result.handoff_captured.is_some() { Handoff::Captured } else { Handoff::NotAsked };
            pool.shutdown_all().await;

            // Assert
            assert_eq!(handoff, expected, "window {window}, usages {usages:?}");
            drop(fs::remove_dir_all(&dir));
        }
    }

    #[tokio::test]
    async fn the_window_of_a_subagents_model_does_not_move_the_handoff() {
        // Setup: the session runs a model of 1,000,000 tokens, and its subagent one of 200,000.
        let dir = scratch("subagent-window");
        let script = dir.join("fake-claude.sh");
        let body = "#!/bin/sh\n\
             printf '%s\\n' '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s\",\"model\":\"claude-opus-5-6\"}'\n\
             while IFS= read -r line; do\n\
             printf '%s\\n' '{\"type\":\"assistant\",\"message\":{\"content\":[],\"usage\":{\"input_tokens\":170000}}}'\n\
             printf '%s\\n' '{\"type\":\"result\",\"subtype\":\"success\",\"session_id\":\"s\",\"result\":\"ok\",\"modelUsage\":{\
             \"claude-opus-5-6\":{\"contextWindow\":1000000},\"claude-sonnet-4-5\":{\"contextWindow\":200000}}}'\n\
             done\n";
        write_executable(&script, body).expect("write fake script");
        let cfg = spawn_config("herald", &script, &dir, 600, 300_000);
        let mut pool = WarmWorkerPool::new();

        // Execute
        let result = pool.run_turn(&cfg, "wake", 1_000).await.expect("turn");
        pool.shutdown_all().await;

        // Assert
        assert!(result.handoff_captured.is_none(), "170,000 is under both the limit and 80% of the session's window");
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn the_window_reported_on_an_earlier_wake_still_moves_the_handoff() {
        // Setup: claude names the model on every wake, and only the first result reports its window.
        let dir = scratch("kept-window");
        let script = dir.join("fake-claude.sh");
        let body = "#!/bin/sh\n\
             wake=0\n\
             while IFS= read -r line; do\n\
             wake=$((wake + 1))\n\
             printf '%s\\n' '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s\",\"model\":\"claude-sonnet-5-6\"}'\n\
             if [ \"$wake\" = 1 ]; then tokens=1000; usage=',\"modelUsage\":{\"claude-sonnet-5-6\":{\"contextWindow\":200000}}'\n\
             else tokens=170000; usage=''; fi\n\
             printf '{\"type\":\"assistant\",\"message\":{\"content\":[],\"usage\":{\"input_tokens\":%s}}}\\n' \"$tokens\"\n\
             printf '{\"type\":\"result\",\"subtype\":\"success\",\"session_id\":\"s\",\"result\":\"ok\"%s}\\n' \"$usage\"\n\
             done\n";
        write_executable(&script, body).expect("write fake script");
        let cfg = spawn_config("herald", &script, &dir, 600, 300_000);
        let mut pool = WarmWorkerPool::new();

        // Execute
        let first = pool.run_turn(&cfg, "wake", 1_000).await.expect("first turn");
        let second = pool.run_turn(&cfg, "wake", 1_010).await.expect("second turn");
        pool.shutdown_all().await;

        // Assert
        assert!(first.handoff_captured.is_none(), "1,000 tokens is far under the limit");
        assert!(second.handoff_captured.is_some(), "170,000 is over 80% of the 200,000 window");
        drop(fs::remove_dir_all(&dir));
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Handoff {
        Captured,
        NotAsked,
    }

    #[tokio::test]
    async fn a_pi_archon_with_a_limit_above_its_models_window_fails_before_it_receives_a_prompt() {
        // Setup
        let dir = scratch("pi-window");
        let received = dir.join("received");
        let script = dir.join("fake-pi.sh");
        let body = format!(
            "#!/bin/sh\n\
             IFS= read -r _state\n\
             printf '%s\\n' '{{\"type\":\"response\",\"command\":\"get_state\",\"success\":true,\"data\":{{\"sessionId\":\"p\",\"model\":{{\"id\":\"claude-haiku-4-5\",\"contextWindow\":200000}}}}}}'\n\
             IFS= read -r line && printf '%s\\n' \"$line\" > '{}'\n",
            received.display()
        );
        write_executable(&script, &body).expect("write fake script");
        let cfg = WorkerSpawnConfig {
            harness: HarnessKind::Pi,
            model: "claude-haiku-4-5".to_owned(),
            ..spawn_config("herald", &script, &dir, 600, 300_000)
        };
        let mut pool = WarmWorkerPool::new();

        // Execute
        let refused = pool.run_turn(&cfg, "wake", 1_000).await.expect("turn");
        pool.shutdown_all().await;

        // Assert
        assert_eq!(refused.outcome, TurnOutcome::Refused);
        let error = refused.error_text.expect("why the turn was refused");
        assert!(error.contains("archons.herald.context_limit is 300000"), "{error}");
        assert!(error.contains("50000 to 200000"), "{error}");
        assert!(!received.exists(), "pi must not receive a prompt");
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn prepare_attach_hibernates_blocks_turns_and_reaps_dead_attach_pids() {
        // Setup
        let dir = scratch("attach");
        let script = fake_claude_worker(&dir, 500);
        let cfg = spawn_config("herald", &script, &dir, 600, 300_000);
        let mut pool = WarmWorkerPool::new();
        drop(pool.run_turn(&cfg, "initial", 100).await.expect("initial"));

        // Execute
        let before_attach = pool.is_attached("herald");
        let resting = pool.is_occupied("herald");
        let session = pool.prepare_attach("herald", Some(i32::MAX)).await.expect("prepare");
        let during_attach = pool.is_attached("herald");
        let occupied = pool.is_occupied("herald");
        let blocked = pool.run_turn(&cfg, "while attached", 110).await;
        let reaped = pool.reap_dead_attaches();
        let after_reap = pool.is_attached("herald");
        let resumed = pool.run_turn(&cfg, "after detach", 120).await.expect("after detach");

        // Assert
        assert!(!before_attach);
        assert!(during_attach);
        assert_eq!((resting, occupied), (false, true));
        assert_eq!(reaped, vec!["herald".to_owned()]);
        assert!(!after_reap);
        assert_eq!(session.as_deref(), Some("sess-fake-1"));
        assert!(blocked.is_err());
        assert_eq!(resumed.outcome, TurnOutcome::Success);
        assert!(pool.snapshot("herald").is_some(), "warm worker stays registered before shutdown_all");
        pool.shutdown_all().await;
        assert!(pool.snapshot("herald").is_none(), "shutdown_all removes every warm worker");

        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn cold_single_turn_worker_hibernates_immediately_when_idle_ttl_is_zero() {
        // Setup
        let dir = scratch("cold");
        let script = fake_claude_worker(&dir, 500);
        let cfg = spawn_config("herald", &script, &dir, 0, 300_000);
        let mut pool = WarmWorkerPool::new();

        // Execute
        let out = pool.run_turn(&cfg, "one shot", 500).await.expect("turn");

        // Assert
        assert_eq!(out.outcome, TurnOutcome::Success);
        assert!(pool.snapshot("herald").is_none());

        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn premature_worker_exit_surfaces_stderr_tail_in_error_text() {
        // Setup
        let dir = scratch("stderr-tail");
        let script = dir.join("crashing-worker.sh");
        write_executable(&script, "#!/bin/sh\necho \"bwrap: Can't chdir to /missing: No such file\" >&2\nexit 1\n")
            .expect("write script");
        let cfg = spawn_config("auditor", &script, &dir, 60, 300_000);
        let mut pool = WarmWorkerPool::new();
        // A prompt larger than a pipe holds cannot be written whole to a worker that never reads it.
        let prompt = "hello ".repeat(200_000);

        // Execute
        let out = pool.run_turn(&cfg, &prompt, 500).await.expect("turn outcome");

        // Assert
        assert_eq!(out.outcome, TurnOutcome::Error);
        let err = out.error_text.expect("error_text");
        assert!(err.contains("Can't chdir to /missing"), "stderr detail missing from error_text: {err}");

        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn worker_that_exits_before_reading_the_prompt_surfaces_its_stderr_instead_of_a_broken_pipe() {
        // Setup
        let dir = scratch("unread-prompt");
        let script = dir.join("crashing-worker.sh");
        write_executable(&script, "#!/bin/sh\necho 'no credentials found' >&2\nexit 1\n").expect("write script");
        let cfg = spawn_config("auditor", &script, &dir, 60, 300_000);
        let prompt_larger_than_a_pipe_holds = "x".repeat(1 << 20);

        // Execute
        let out =
            WarmWorkerPool::new().run_turn(&cfg, &prompt_larger_than_a_pipe_holds, 500).await.expect("turn outcome");

        // Assert
        assert_eq!(out.outcome, TurnOutcome::Error);
        let err = out.error_text.expect("error_text");
        assert!(err.contains("no credentials found"), "stderr detail missing from error_text: {err}");

        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn a_prompt_write_that_fails_for_another_reason_than_a_broken_pipe_returns_its_error() {
        // Setup
        let dir = scratch("closed-stdin");
        let script = dir.join("eager-worker.sh");
        write_executable(
            &script,
            r#"#!/bin/sh
printf '{"type":"result","subtype":"success","result":"unasked"}\n'
"#,
        )
        .expect("write script");
        let cfg = spawn_config("auditor", &script, &dir, 60, 300_000);
        let pool = WarmWorkerPool::new();
        let mut worker = WarmWorker::spawn(&cfg, &pool.events_tx).await.expect("spawn");
        drop(worker.stdin.take());

        // Execute
        let turn = worker.execute_prompt(&cfg.agent_name, "hello", cfg.stall_after, &pool.events_tx).await;

        // Assert
        let err = turn.map(drop).expect_err("the prompt was never written");
        assert!(err.to_string().contains("worker stdin is already closed"), "{err}");
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn zero_context_turn_preserves_prior_tokens_and_rate_limit_guard_checks_text() {
        // Setup: worker emits 12_000 tokens on turn 1, then 0 tokens + rate_limit_event with non-empty text on turn 2,
        // then rate_limit_event with empty text on turn 3.
        let dir = scratch("guard-and-tokens");
        let script = dir.join("scripted-claude.sh");
        write_executable(
            &script,
            r#"#!/bin/sh
turn=0
while IFS= read -r _line; do
  turn=$((turn + 1))
  if [ "$turn" -eq 1 ]; then
    printf '{"type":"system","subtype":"init","session_id":"sess-guard"}\n'
    printf '{"type":"assistant","message":{"content":[{"type":"text","text":"first"}],"usage":{"input_tokens":12000,"output_tokens":5}}}\n'
    printf '{"type":"result","subtype":"success","session_id":"sess-guard","result":"first","usage":{"input_tokens":12000,"output_tokens":5}}\n'
  elif [ "$turn" -eq 2 ]; then
    printf '{"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning","resetsAt":999999}}\n'
    printf '{"type":"result","subtype":"success","session_id":"sess-guard","result":"still answered"}\n'
  else
    printf '{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":999999}}\n'
    printf '{"type":"result","subtype":"success","session_id":"sess-guard","result":""}\n'
  fi
done
"#,
        )
        .expect("write script");
        let cfg = spawn_config("herald", &script, &dir, 600, 400_000);
        let mut pool = WarmWorkerPool::new();

        // Execute
        let turn1 = pool.run_turn(&cfg, "one", 100).await.expect("turn 1");
        let turn2 = pool.run_turn(&cfg, "two", 110).await.expect("turn 2");
        let turn3 = pool.run_turn(&cfg, "three", 120).await.expect("turn 3");

        // Assert
        assert_eq!(turn1.outcome, TurnOutcome::Success);
        assert_eq!(turn1.context_tokens, 12_005);
        assert!(turn1.handoff_captured.is_none(), "no handoff under the limit");
        assert_eq!(turn2.outcome, TurnOutcome::Success, "rate_limit_event with non-empty text remains Success");
        assert_eq!(turn2.context_tokens, 12_005, "zero-token turn preserves previous context_tokens");
        assert_eq!(turn3.outcome, TurnOutcome::RateLimited, "rate_limit_event with empty text becomes RateLimited");
        assert_eq!(turn3.rate_limit_resets_at, Some(999_999));

        pool.shutdown_all().await;
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn worker_that_goes_silent_after_one_event_is_stopped_with_stall_error() {
        // Setup
        let dir = scratch("stall-silent");
        let script = dir.join("silent-worker.sh");
        write_executable(
            &script,
            r#"#!/bin/sh
IFS= read -r _line
printf '{"type":"system","subtype":"init","session_id":"sess-stall"}\n'
sleep 5
"#,
        )
        .expect("write script");
        let mut cfg = spawn_config("herald", &script, &dir, 60, 400_000);
        cfg.stall_after = Duration::from_millis(200);
        let mut pool = WarmWorkerPool::new();

        // Execute
        let out = pool.run_turn(&cfg, "hello", 100).await.expect("turn outcome");

        // Assert
        assert_eq!(out.outcome, TurnOutcome::Error);
        assert_eq!(out.error_text.as_deref(), Some("turn stalled: claude reported no events for 200ms"));
        assert!(pool.snapshot("herald").is_none());
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn worker_emitting_events_longer_than_stall_after_in_total_finishes() {
        // Setup
        let dir = scratch("stall-progress");
        let script = dir.join("progress-worker.sh");
        write_executable(
            &script,
            r#"#!/bin/sh
IFS= read -r _line
for i in 1 2 3 4; do
  printf '{"type":"assistant","message":{"content":[{"type":"text","text":"step-%d "}]}}\n' "$i"
  sleep 0.1
done
printf '{"type":"result","subtype":"success","session_id":"sess-ok","result":"done"}\n'
"#,
        )
        .expect("write script");
        let mut cfg = spawn_config("herald", &script, &dir, 60, 400_000);
        cfg.stall_after = Duration::from_millis(250);
        let mut pool = WarmWorkerPool::new();

        // Execute: total turn time (~400ms) exceeds stall_after (250ms), while each gap (~100ms) stays under it.
        let out = pool.run_turn(&cfg, "hello", 100).await.expect("turn outcome");

        // Assert
        assert_eq!(out.outcome, TurnOutcome::Success);
        assert_eq!(out.final_text, "done");
        pool.shutdown_all().await;
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn worker_printing_only_undecodable_lines_is_stopped() {
        // Setup
        let dir = scratch("stall-junk");
        let script = dir.join("junk-worker.sh");
        write_executable(
            &script,
            r#"#!/bin/sh
IFS= read -r _line
i=0
while [ "$i" -lt 30 ]; do
  i=$((i + 1))
  printf 'not json noise %d\n' "$i"
  sleep 0.03
done
"#,
        )
        .expect("write script");
        let mut cfg = spawn_config("herald", &script, &dir, 60, 400_000);
        cfg.stall_after = Duration::from_millis(200);
        let mut pool = WarmWorkerPool::new();

        // Execute
        let out = pool.run_turn(&cfg, "hello", 100).await.expect("turn outcome");

        // Assert
        assert_eq!(out.outcome, TurnOutcome::Error);
        let err = out.error_text.expect("error_text");
        assert!(err.contains("turn stalled") && err.contains("claude"), "{err}");
        drop(fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn worker_that_never_reads_a_large_prompt_is_stopped() {
        // Setup
        let dir = scratch("stall-write");
        let script = dir.join("deaf-worker.sh");
        write_executable(&script, "#!/bin/sh\nsleep 5\n").expect("write script");
        let mut cfg = spawn_config("herald", &script, &dir, 60, 400_000);
        cfg.stall_after = Duration::from_millis(200);
        let mut pool = WarmWorkerPool::new();
        let prompt_larger_than_pipe = "x".repeat(1 << 20);

        // Execute
        let out = pool.run_turn(&cfg, &prompt_larger_than_pipe, 100).await.expect("turn outcome");

        // Assert
        assert_eq!(out.outcome, TurnOutcome::Error);
        let err = out.error_text.expect("error_text");
        assert!(err.contains("turn stalled") && err.contains("claude"), "{err}");
        drop(fs::remove_dir_all(&dir));
    }
}
