//! Pure-RAM runtime state for `swarm` (zero SQLite tables).

use std::collections::{BTreeMap, VecDeque};
use std::mem;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use egregore_contracts::time::UndoTime;
use egregore_contracts::usage::AllowanceLimit;
use egregore_contracts::{
    ActivityMark, AgentReadings, AgentSession, Cooldown, DaemonPollingState, Error, HeldMessage, PollingUndo,
    PressureSpan, RepoId, Result, SwarmRuntimeState, too_late_to_undo,
};
use egregore_harness_core::HarnessKind;

use crate::mailbox::Mailbox;
use crate::rpc::{ArchonChange, ArchonChangeKind};

/// The polling state and how often polling was resumed, so a resume while already polling still reads as a change.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PollingMark {
    pub state: DaemonPollingState,
    pub resumes: u64,
}

/// Most sessions that the daemon keeps for one agent. Without a limit, an agent could fill the daemon's memory.
const MAX_SESSIONS: usize = 64;

/// A session that an agent runs, as its hooks report it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportedSession {
    pub harness: HarnessKind,
    pub session_id: String,
    /// The session that started this one as a subagent, or `session_id` itself when none did.
    pub root_session_id: String,
    /// The absolute path of the session's transcript, which may not exist yet.
    pub transcript: PathBuf,
}

impl ReportedSession {
    /// Returns whether this session is the agent's own rather than a subagent's.
    #[must_use]
    pub fn is_own_session(&self) -> bool {
        self.session_id == self.root_session_id
    }

    /// Returns the session as the ledger stores it, or `None` for a subagent's session, which is not the agent's own.
    fn as_agent_session(&self) -> Option<AgentSession> {
        self.is_own_session().then(|| AgentSession {
            harness: self.harness.as_str().to_owned(),
            session_id: self.session_id.clone(),
            transcript: self.transcript.clone(),
        })
    }
}

/// The aeon's usage limit as a pass last saw it.
#[derive(Debug)]
struct AeonLimit {
    terminal: String,
    harness: Option<String>,
    until: u64,
}

/// What the operator did to an archon, with what an undo needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchonAct {
    Wake,
    Message { item: String },
    Dismiss { item: String },
}

impl ArchonAct {
    const fn kind(&self) -> ArchonChangeKind {
        match self {
            Self::Wake => ArchonChangeKind::Wake,
            Self::Message { .. } => ArchonChangeKind::Message,
            Self::Dismiss { .. } => ArchonChangeKind::Dismiss,
        }
    }
}

/// Whether something asked for an observation that has not started yet.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Observation {
    #[default]
    WhenDue,
    Requested,
}

#[derive(Debug, Default)]
struct Inner {
    polling: PollingMark,
    /// The one change that can be undone.
    polling_undo: Option<PollingUndo>,
    last_polling_undo_id: u64,
    /// The changes of archons that can be undone, in the order the operator made them.
    archon_changes: Vec<(ArchonChange, ArchonAct)>,
    last_archon_change_id: u64,
    /// Whether something asked for a pass that has not started yet.
    pass_requested: bool,
    observation: Observation,
    activity: Vec<ActivityMark>,
    /// The sessions of each agent, by board name, with the one reported last at the back.
    sessions: BTreeMap<String, VecDeque<ReportedSession>>,
    readings: AgentReadings,
    /// What the session of each agent last said it had cost, in millionths of a US dollar, by board name.
    session_costs: BTreeMap<String, u64>,
    mailbox: Mailbox,
    /// When each harness leaves cooldown, in epoch seconds.
    harness_cooldowns: BTreeMap<String, u64>,
    /// When each `(harness, model)` leaves cooldown, in epoch seconds.
    model_cooldowns: BTreeMap<(String, String), u64>,
    /// When a cooldown of each harness last ended early, in epoch seconds.
    cooldowns_ended_at: BTreeMap<String, u64>,
    /// The limits that each harness last reported.
    allowances: BTreeMap<String, Vec<AllowanceLimit>>,
    aeon_limit: Option<AeonLimit>,
    /// When polling starts again after every harness reached its usage limit, in epoch seconds.
    launch_stop: Option<u64>,
    /// Since when agents are at their shared memory limit, in epoch seconds.
    memory_limit_since: Option<u64>,
}

impl Inner {
    /// Sets the polling state, counting each resume.
    fn poll(&mut self, state: DaemonPollingState) {
        self.polling.state = state;
        if state == DaemonPollingState::Polling {
            self.polling.resumes += 1;
        }
    }

    /// Starts `cooldown`. A harness keeps the later end, and a model takes the new one.
    fn cool_down(&mut self, cooldown: &Cooldown) {
        let Cooldown { harness, model, until } = cooldown;
        match model {
            Some(model) => {
                self.model_cooldowns.insert((harness.clone(), model.clone()), *until);
            }
            None => {
                let end = self.harness_cooldowns.entry(harness.clone()).or_default();
                *end = (*until).max(*end);
            }
        }
    }

    /// Returns the cooldowns still running at `now`: whole harnesses first, then models, each in name order.
    fn running_cooldowns(&self, now: u64) -> impl Iterator<Item = Cooldown> {
        let harnesses = self.harness_cooldowns.iter().map(|(harness, until)| Cooldown {
            harness: harness.clone(),
            model: None,
            until: *until,
        });
        let models = self.model_cooldowns.iter().map(|((harness, model), until)| Cooldown {
            harness: harness.clone(),
            model: Some(model.clone()),
            until: *until,
        });
        harnesses.chain(models).filter(move |cooldown| cooldown.until > now)
    }

    fn take_polling_undo(&mut self, id: u64) -> Option<PollingUndo> {
        self.polling_undo.take_if(|undo| undo.id == id)
    }
}

/// Thread-safe in-memory store holding ephemeral swarm state served over Cap'n Proto RPC.
#[derive(Debug, Clone, Default)]
pub struct InMemorySwarmState {
    inner: Arc<Mutex<Inner>>,
}

impl InMemorySwarmState {
    /// Creates an empty in-memory state defaulting to [`DaemonPollingState::Polling`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Inner>> {
        self.inner.lock().map_err(|err| Error::Ipc(format!("swarm state lock poisoned: {err}")))
    }

    /// Returns the current polling state.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn polling_state(&self) -> Result<DaemonPollingState> {
        Ok(self.polling_mark()?.state)
    }

    /// Returns the current polling state with the count of resumes so far.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn polling_mark(&self) -> Result<PollingMark> {
        Ok(self.lock()?.polling)
    }

    /// Updates the current polling state, counting each resume. The last change can no longer be undone, and one that
    /// waits never applies.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn set_polling_state(&self, state: DaemonPollingState) -> Result<()> {
        let mut inner = self.lock()?;
        inner.polling_undo = None;
        inner.poll(state);
        drop(inner);
        Ok(())
    }

    /// Changes the polling state to `to` so that the change can be undone, and returns what to undo. Pause and Stop
    /// apply at once, and Play waits for [`Self::end_polling_undo`]. The change before it can no longer be undone.
    ///
    /// Returns `None` when `to` is already in force, and drops a Play that waits. Returns `None` too when a Play already
    /// waits and `to` is Play, whose undo time goes on.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn change_polling(&self, to: DaemonPollingState, undo: UndoTime) -> Result<Option<PollingUndo>> {
        let mut inner = self.lock()?;
        let from = inner.polling.state;
        if from == to {
            inner.polling_undo.take_if(|undo| undo.waits());
            return Ok(None);
        }
        if inner.polling_undo.is_some_and(|undo| undo.to == to) {
            return Ok(None);
        }
        inner.last_polling_undo_id += 1;
        let (undo_until_ms, undo_ms) = (undo.until_ms(), undo.length_ms);
        let change = PollingUndo { id: inner.last_polling_undo_id, from, to, undo_until_ms, undo_ms };
        inner.polling_undo = Some(change);
        if !change.waits() {
            inner.poll(to);
        }
        drop(inner);
        Ok(Some(change))
    }

    /// Returns the polling state in force, with the change that can still be undone.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn polling_undo(&self) -> Result<(DaemonPollingState, Option<PollingUndo>)> {
        let inner = self.lock()?;
        Ok((inner.polling.state, inner.polling_undo))
    }

    /// Undoes the change `id` and returns it. A Play that waited never applies, and after any other change the state
    /// before it is in force again.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] when the change can no longer be undone, and [`Error::Ipc`] if the mutex is
    /// poisoned.
    pub fn undo_polling(&self, id: u64) -> Result<PollingUndo> {
        let mut inner = self.lock()?;
        let undo = inner.take_polling_undo(id).ok_or_else(too_late_to_undo)?;
        inner.poll(undo.from);
        drop(inner);
        Ok(undo)
    }

    /// Ends the undo time of the change `id`. A Play that waited is in force from now on. Nothing ends when a later
    /// change replaced `id`, or it was undone.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn end_polling_undo(&self, id: u64) -> Result<()> {
        let mut inner = self.lock()?;
        if inner.take_polling_undo(id).is_some_and(|undo| undo.waits()) {
            inner.poll(DaemonPollingState::Polling);
        }
        drop(inner);
        Ok(())
    }

    /// Keeps what the operator did to `agent` so that it can be undone, and returns its id. Returns `None` for a wake
    /// while another wake of `agent` waits, whose undo time goes on.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn add_archon_change(&self, agent: &str, act: ArchonAct, undo: UndoTime) -> Result<Option<u64>> {
        let mut inner = self.lock()?;
        let waits = |(change, held): &(ArchonChange, ArchonAct)| change.agent == agent && *held == ArchonAct::Wake;
        if act == ArchonAct::Wake && inner.archon_changes.iter().any(waits) {
            return Ok(None);
        }
        inner.last_archon_change_id += 1;
        let id = inner.last_archon_change_id;
        let (undo_until_ms, undo_ms) = (undo.until_ms(), undo.length_ms);
        let change = ArchonChange { id, kind: act.kind(), agent: agent.to_owned(), undo_until_ms, undo_ms };
        inner.archon_changes.push((change, act));
        drop(inner);
        Ok(Some(id))
    }

    /// Drops the dismissal of `item`, which can no longer be undone from then on.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn drop_archon_dismissal(&self, item: &str) -> Result<()> {
        let dismisses = |act: &ArchonAct| matches!(act, ArchonAct::Dismiss { item: dismissed } if dismissed == item);
        self.lock()?.archon_changes.retain(|(_, act)| !dismisses(act));
        Ok(())
    }

    /// Returns the changes of archons that can still be undone, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn archon_changes(&self) -> Result<Vec<ArchonChange>> {
        Ok(self.lock()?.archon_changes.iter().map(|(change, _)| change.clone()).collect())
    }

    /// Takes the change `id` of an archon, which can no longer be undone from then on. Returns `None` when it was
    /// already taken.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn take_archon_change(&self, id: u64) -> Result<Option<(ArchonChange, ArchonAct)>> {
        let mut inner = self.lock()?;
        let at = inner.archon_changes.iter().position(|(change, _)| change.id == id);
        let taken = at.map(|at| inner.archon_changes.remove(at));
        drop(inner);
        Ok(taken)
    }

    /// Returns when the usage limit of the aeon in `terminal` ends, or `None` when it shows none at `now_epoch_secs`.
    /// A limit recorded for another terminal belongs to an aeon that is gone.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn aeon_limit(&self, terminal: &str, now_epoch_secs: u64) -> Result<Option<u64>> {
        let inner = self.lock()?;
        let limit = inner.aeon_limit.as_ref().filter(|limit| limit.terminal == terminal);
        Ok(limit.map(|limit| limit.until).filter(|until| *until > now_epoch_secs))
    }

    /// Replaces the limits of `harness` with `limits`, which are all that it has.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn set_allowance(&self, harness: &str, limits: Vec<AllowanceLimit>) -> Result<()> {
        self.lock()?.allowances.insert(harness.to_owned(), limits);
        Ok(())
    }

    /// Replaces the limits of `harness` that `reported` holds and keeps the others, because a Claude archon reports
    /// fewer limits than a terminal.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn update_allowance(&self, harness: &str, reported: Vec<AllowanceLimit>) -> Result<()> {
        let mut inner = self.lock()?;
        let limits = inner.allowances.entry(harness.to_owned()).or_default();
        for limit in reported {
            match limits.iter_mut().find(|stored| (stored.window, &stored.group) == (limit.window, &limit.group)) {
                Some(stored) => *stored = limit,
                None => limits.push(limit),
            }
        }
        Ok(())
    }

    /// Returns the limits that `harness` last reported, without the ones that have reset by `now_epoch_secs`. No
    /// dispatch decision may read them, because any agent can report limits.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn allowance(&self, harness: &str, now_epoch_secs: u64) -> Result<Vec<AllowanceLimit>> {
        let inner = self.lock()?;
        let limits = inner.allowances.get(harness).into_iter().flatten();
        Ok(limits.filter(|limit| !limit.has_reset(now_epoch_secs)).cloned().collect())
    }

    /// Keeps `session` as the newest one of `agent`. Beyond 64 sessions, the oldest one drops out. The first session that
    /// no other one started stays the agent's own in [`AgentReadings::sessions`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn report_session(&self, agent: &str, session: ReportedSession) -> Result<()> {
        let mut inner = self.lock()?;
        if let Some(own) = session.as_agent_session() {
            inner.readings.sessions.entry(agent.to_owned()).or_insert(own);
        }
        let sessions = inner.sessions.entry(agent.to_owned()).or_default();
        sessions.retain(|kept| *kept != session);
        sessions.push_back(session);
        if sessions.len() > MAX_SESSIONS {
            sessions.pop_front();
        }
        drop(inner);
        Ok(())
    }

    /// Returns each reported session with the board name of its agent.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn reported_sessions(&self) -> Result<Vec<(String, ReportedSession)>> {
        let inner = self.lock()?;
        let sessions = inner.sessions.iter();
        Ok(sessions.flat_map(|(agent, kept)| kept.iter().map(|session| (agent.clone(), session.clone()))).collect())
    }

    /// Returns the session that `agent` last reported and that no other one started, or `None` before it reports one.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn newest_own_session(&self, agent: &str) -> Result<Option<ReportedSession>> {
        let inner = self.lock()?;
        let mut sessions = inner.sessions.get(agent).into_iter().flatten();
        Ok(sessions.rfind(|session| session.session_id == session.root_session_id).cloned())
    }

    /// Keeps `cost_microusd` as what the session of `agent` has cost since its process started.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn report_session_cost(&self, agent: &str, cost_microusd: u64) -> Result<()> {
        self.lock()?.session_costs.insert(agent.to_owned(), cost_microusd);
        Ok(())
    }

    /// Returns what the session of `agent` last said it had cost, or `None` before it says so.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn session_cost(&self, agent: &str) -> Result<Option<u64>> {
        Ok(self.lock()?.session_costs.get(agent).copied())
    }

    /// Forgets the sessions of `agent`, their cost, their models, and its last entry, so that a new agent with the name
    /// starts without them.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn forget_sessions(&self, agent: &str) -> Result<()> {
        let mut inner = self.lock()?;
        inner.sessions.remove(agent);
        inner.readings.last_entries.remove(agent);
        inner.readings.sessions.remove(agent);
        inner.readings.models.remove(agent);
        inner.session_costs.remove(agent);
        drop(inner);
        Ok(())
    }

    /// Records that `session` of `agent` got an entry at `at` (Unix epoch seconds). An entry older than the agent's last
    /// one changes nothing, and neither does one of a session that was forgotten while its transcript was read.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn record_entry(&self, agent: &str, session: &ReportedSession, at: u64) -> Result<()> {
        let mut inner = self.lock()?;
        if inner.sessions.get(agent).is_some_and(|sessions| sessions.contains(session)) {
            let last = inner.readings.last_entries.entry(agent.to_owned()).or_default();
            *last = at.max(*last);
        }
        drop(inner);
        Ok(())
    }

    /// Records that `model` answered a request of `agent` in `session` at `at` (Unix epoch seconds). A subagent's session
    /// adds no model, and neither does one that was forgotten while its transcript was read.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn record_model(&self, agent: &str, session: &ReportedSession, model: &str, at: u64) -> Result<()> {
        let mut inner = self.lock()?;
        let is_reported = inner.sessions.get(agent).is_some_and(|sessions| sessions.contains(session));
        if is_reported && session.as_agent_session().is_some() {
            let models = inner.readings.models.entry(agent.to_owned()).or_default();
            let last = models.entry(model.to_owned()).or_default();
            *last = at.max(*last);
        }
        drop(inner);
        Ok(())
    }

    /// Replaces the memory pressure of every agent with `pressure`, by terminal name.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn set_memory_pressure(&self, pressure: BTreeMap<String, Vec<PressureSpan>>) -> Result<()> {
        self.lock()?.readings.pressure = pressure;
        Ok(())
    }

    /// Records since when agents are at their shared memory limit, or that they are below it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn set_memory_limit_since(&self, since_epoch_secs: Option<u64>) -> Result<()> {
        self.lock()?.memory_limit_since = since_epoch_secs;
        Ok(())
    }

    /// Asks for a pass as soon as the loop can start one.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn request_pass(&self) -> Result<()> {
        self.lock()?.pass_requested = true;
        Ok(())
    }

    /// Returns whether a requested pass has yet to start.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn pass_requested(&self) -> Result<bool> {
        Ok(self.lock()?.pass_requested)
    }

    /// Marks the requested pass and the requested observation, if any, as started, since a pass observes too.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn start_requested_pass(&self) -> Result<()> {
        let mut inner = self.lock()?;
        inner.pass_requested = false;
        inner.observation = Observation::WhenDue;
        drop(inner);
        Ok(())
    }

    /// Asks for an observation as soon as the loop can start one, for a change that a paused daemon has to read. A pass
    /// request waits until the daemon polls again, and asks a paused one for nothing.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn request_observation(&self) -> Result<()> {
        self.lock()?.observation = Observation::Requested;
        Ok(())
    }

    /// Marks the requested observation, if any, as started, and returns whether there was one.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Ipc`] if the mutex is poisoned.
    pub fn start_requested_observation(&self) -> Result<bool> {
        Ok(mem::take(&mut self.lock()?.observation) == Observation::Requested)
    }
}

impl SwarmRuntimeState for InMemorySwarmState {
    fn load_agent_activity(&self) -> Result<Vec<ActivityMark>> {
        let mut marks = self.lock()?.activity.clone();
        marks.sort_by(|a, b| a.terminal.cmp(&b.terminal));
        Ok(marks)
    }

    fn save_agent_activity(&self, marks: &[ActivityMark]) -> Result<()> {
        self.lock()?.activity = marks.to_vec();
        Ok(())
    }

    fn agent_readings(&self) -> Result<AgentReadings> {
        Ok(self.lock()?.readings.clone())
    }

    fn replace_held_messages(&self, repo: &RepoId, held: &[HeldMessage], at_epoch_secs: u64) -> Result<()> {
        self.lock()?.mailbox.replace(repo, held, at_epoch_secs);
        Ok(())
    }

    fn held_messages(&self, repo: &RepoId) -> Result<Vec<(HeldMessage, u64)>> {
        Ok(self.lock()?.mailbox.for_repo(repo))
    }

    fn is_harness_in_cooldown(&self, harness: &str, now_epoch_secs: u64) -> Result<bool> {
        Ok(self.lock()?.harness_cooldowns.get(harness).is_some_and(|until| *until > now_epoch_secs))
    }

    fn set_harness_cooldown(&self, harness: &str, until_epoch_secs: u64) -> Result<()> {
        self.lock()?.cool_down(&Cooldown { harness: harness.to_owned(), model: None, until: until_epoch_secs });
        Ok(())
    }

    fn is_model_in_cooldown(&self, harness: &str, model: &str, now_epoch_secs: u64) -> Result<bool> {
        Ok(self
            .lock()?
            .model_cooldowns
            .get(&(harness.to_owned(), model.to_owned()))
            .is_some_and(|until| *until > now_epoch_secs))
    }

    fn set_model_cooldown(&self, harness: &str, model: &str, until_epoch_secs: u64) -> Result<()> {
        let model = Some(model.to_owned());
        self.lock()?.cool_down(&Cooldown { harness: harness.to_owned(), model, until: until_epoch_secs });
        Ok(())
    }

    fn cooldowns(&self, now_epoch_secs: u64) -> Result<Vec<Cooldown>> {
        Ok(self.lock()?.running_cooldowns(now_epoch_secs).collect())
    }

    fn end_cooldowns(&self, harness: &str, ended_at_epoch_secs: u64) -> Result<Vec<Cooldown>> {
        let mut inner = self.lock()?;
        let ended: Vec<_> =
            inner.running_cooldowns(ended_at_epoch_secs).filter(|cooldown| cooldown.harness == harness).collect();
        if ended.is_empty() {
            return Ok(ended);
        }
        inner.harness_cooldowns.remove(harness);
        inner.model_cooldowns.retain(|(cooling, _), _| cooling != harness);
        inner.cooldowns_ended_at.insert(harness.to_owned(), ended_at_epoch_secs);
        inner.launch_stop = None;
        inner.aeon_limit.take_if(|limit| limit.harness.as_deref() == Some(harness));
        drop(inner);
        Ok(ended)
    }

    fn set_cooldown_unless_ended(&self, cooldown: &Cooldown, limited_at_epoch_secs: u64) -> Result<bool> {
        let mut inner = self.lock()?;
        let ended = inner.cooldowns_ended_at.get(&cooldown.harness).is_some_and(|at| *at >= limited_at_epoch_secs);
        if !ended {
            inner.cool_down(cooldown);
        }
        drop(inner);
        Ok(!ended)
    }

    fn set_aeon_limit(&self, terminal: &str, harness: Option<&str>, until_epoch_secs: u64) -> Result<()> {
        let limit =
            AeonLimit { terminal: terminal.to_owned(), harness: harness.map(str::to_owned), until: until_epoch_secs };
        self.lock()?.aeon_limit = Some(limit);
        Ok(())
    }

    fn launch_stop(&self, now_epoch_secs: u64) -> Result<Option<u64>> {
        Ok(self.lock()?.launch_stop.filter(|until| *until > now_epoch_secs))
    }

    fn set_launch_stop(&self, until_epoch_secs: Option<u64>) -> Result<()> {
        self.lock()?.launch_stop = until_epoch_secs;
        Ok(())
    }

    fn memory_limit_since(&self) -> Result<Option<u64>> {
        Ok(self.lock()?.memory_limit_since)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;

    use egregore_contracts::time::UndoTime;
    use egregore_contracts::usage::{AllowanceLimit, LimitWindow};
    use egregore_contracts::{
        ActivityMark, Cooldown, DaemonPollingState, Error, HeldMessage, RepoId, SwarmRuntimeState,
    };

    use egregore_harness_core::HarnessKind;
    use proptest::prelude::*;
    use proptest::sample::select;

    use super::{ArchonAct, InMemorySwarmState, MAX_SESSIONS, PollingMark, ReportedSession};

    const UNDO: UndoTime = UndoTime { from_ms: 4_000, length_ms: 5_000 };
    const FIRST_UNDO: UndoTime = UndoTime { from_ms: 0, length_ms: 10 };
    const SECOND_UNDO: UndoTime = UndoTime { from_ms: 10, length_ms: 10 };

    pub(crate) const POLLING_STATES: [DaemonPollingState; 3] =
        [DaemonPollingState::Polling, DaemonPollingState::Paused, DaemonPollingState::Stopped];

    #[derive(Debug, Clone, Copy)]
    enum Step {
        Set(DaemonPollingState),
        Change(DaemonPollingState),
        /// Undoes the change with this id, which may be an old one or none.
        Undo(u64),
        /// Ends the undo time of the change with this id.
        End(u64),
    }

    fn step() -> impl Strategy<Value = Step> {
        prop_oneof![
            select(&POLLING_STATES[..]).prop_map(Step::Set),
            select(&POLLING_STATES[..]).prop_map(Step::Change),
            (0_u64..8).prop_map(Step::Undo),
            (0_u64..8).prop_map(Step::End),
        ]
    }

    proptest! {
        #[test]
        fn polling_starts_only_by_a_set_a_play_whose_time_ended_or_an_undo_back_to_it(
            start in select(&POLLING_STATES[..]),
            steps in prop::collection::vec(step(), 0..24),
        ) {
            // Setup
            let state = InMemorySwarmState::new();
            state.set_polling_state(start).expect("start");

            for step in steps {
                let (before, undo) = state.polling_undo().expect("before");

                // Execute
                match step {
                    Step::Set(to) => state.set_polling_state(to).expect("set"),
                    Step::Change(to) => drop(state.change_polling(to, FIRST_UNDO).expect("change")),
                    Step::Undo(id) => drop(state.undo_polling(id)),
                    Step::End(id) => state.end_polling_undo(id).expect("end"),
                }

                // Assert
                let after = state.polling_state().expect("after");
                let may_start = match step {
                    Step::Set(to) => to == DaemonPollingState::Polling,
                    Step::Change(_) => false,
                    Step::Undo(id) => undo.is_some_and(|undo| undo.id == id && undo.from == DaemonPollingState::Polling),
                    Step::End(id) => undo.is_some_and(|undo| undo.id == id && undo.to == DaemonPollingState::Polling),
                };
                let started = before != DaemonPollingState::Polling && after == DaemonPollingState::Polling;
                prop_assert_eq!(started, may_start && before != DaemonPollingState::Polling, "{:?}", step);
            }
        }
    }

    #[test]
    fn a_stop_replaces_a_waiting_play_and_applies_at_once() {
        // Setup
        let state = InMemorySwarmState::new();
        state.set_polling_state(DaemonPollingState::Paused).expect("pause");
        state.change_polling(DaemonPollingState::Polling, FIRST_UNDO).expect("play").expect("changed");

        // Execute
        let stop = state.change_polling(DaemonPollingState::Stopped, SECOND_UNDO).expect("stop");

        // Assert
        assert!(stop.is_some());
        assert_eq!(state.polling_undo().expect("stopped"), (DaemonPollingState::Stopped, stop));
    }

    #[test]
    fn the_id_of_a_replaced_change_undoes_nothing() {
        // Setup
        let state = InMemorySwarmState::new();
        let pause = state.change_polling(DaemonPollingState::Paused, FIRST_UNDO).expect("pause").expect("changed");
        let stop = state.change_polling(DaemonPollingState::Stopped, FIRST_UNDO).expect("stop");

        // Execute
        let undone = state.undo_polling(pause.id);

        // Assert
        assert!(matches!(undone, Err(Error::Validation(_))), "{undone:?}");
        assert_eq!(state.polling_undo().expect("stopped"), (DaemonPollingState::Stopped, stop));
    }

    #[test]
    fn a_second_play_neither_replaces_nor_extends_the_one_that_waits() {
        // Setup
        let state = InMemorySwarmState::new();
        state.set_polling_state(DaemonPollingState::Paused).expect("pause");
        let play = state.change_polling(DaemonPollingState::Polling, FIRST_UNDO).expect("play");

        // Execute
        let again = state.change_polling(DaemonPollingState::Polling, SECOND_UNDO).expect("play again");

        // Assert
        assert_eq!(again, None);
        assert_eq!(state.polling_undo().expect("waiting"), (DaemonPollingState::Paused, play));
    }

    #[test]
    fn a_change_to_the_state_in_force_drops_a_waiting_play_and_keeps_a_change_that_applied() {
        // Setup
        let (waiting, applied) = (InMemorySwarmState::new(), InMemorySwarmState::new());
        waiting.set_polling_state(DaemonPollingState::Paused).expect("pause");
        waiting.change_polling(DaemonPollingState::Polling, FIRST_UNDO).expect("play").expect("changed");
        let stop = applied.change_polling(DaemonPollingState::Stopped, FIRST_UNDO).expect("stop");

        // Execute
        let answers = [
            waiting.change_polling(DaemonPollingState::Paused, SECOND_UNDO).expect("pause again"),
            applied.change_polling(DaemonPollingState::Stopped, SECOND_UNDO).expect("stop again"),
        ];

        // Assert
        assert_eq!(answers, [None, None]);
        assert_eq!(waiting.polling_undo().expect("waiting"), (DaemonPollingState::Paused, None));
        assert_eq!(applied.polling_undo().expect("applied"), (DaemonPollingState::Stopped, stop));
    }

    #[test]
    fn running_cooldowns_list_harnesses_before_models_and_leave_out_ended_ones() {
        // Setup
        let state = InMemorySwarmState::new();
        state.set_harness_cooldown("pi", 300).expect("pi");
        state.set_harness_cooldown("claude", 200).expect("claude");
        state.set_model_cooldown("claude", "fable", 250).expect("fable");

        // Execute
        let before = state.cooldowns(199).expect("before");
        let at_the_end = state.cooldowns(200).expect("at the end");

        // Assert
        let (pi, fable) = (cooldown("pi", None, 300), cooldown("claude", Some("fable"), 250));
        assert_eq!(before, [cooldown("claude", None, 200), pi.clone(), fable.clone()]);
        assert_eq!(at_the_end, [pi, fable]);
    }

    #[test]
    fn an_allowance_leaves_out_a_limit_that_has_reset_and_keeps_one_without_a_reset_time() {
        // Setup
        let state = InMemorySwarmState::new();
        let limit = |window, resets_at| AllowanceLimit { window, group: None, used_percent: 40, resets_at };
        let (hours, week) = (limit(LimitWindow::FiveHour, Some(200)), limit(LimitWindow::Week, None));
        state.set_allowance("claude", vec![hours.clone(), week.clone()]).expect("set");

        // Execute
        let [before, at_the_reset] = [199, 200].map(|now| state.allowance("claude", now).expect("read"));
        let other = state.allowance("pi", 199).expect("read");

        // Assert
        assert_eq!(before, [hours, week.clone()]);
        assert_eq!(at_the_reset, [week]);
        assert_eq!(other, []);
    }

    #[test]
    fn an_update_keeps_the_limits_that_it_leaves_out_and_a_new_allowance_drops_them() {
        // Setup
        let limit = |window, used_percent| AllowanceLimit { window, group: None, used_percent, resets_at: Some(200) };
        let (spend, week) = (limit(LimitWindow::Spend, 95), limit(LimitWindow::Week, 40));
        let state = InMemorySwarmState::new();
        state.set_allowance("claude", vec![limit(LimitWindow::FiveHour, 50), spend.clone()]).expect("set");
        let lower = limit(LimitWindow::FiveHour, 20);

        // Execute
        state.update_allowance("claude", vec![lower.clone(), week.clone()]).expect("update");
        let updated = state.allowance("claude", 0).expect("read");
        state.set_allowance("claude", vec![week.clone()]).expect("set");
        let replaced = state.allowance("claude", 0).expect("read");

        // Assert
        assert_eq!(updated, [lower, spend, week.clone()]);
        assert_eq!(replaced, [week]);
    }

    #[test]
    fn a_harness_cooldown_keeps_its_later_end() {
        // Setup
        let state = InMemorySwarmState::new();

        // Execute
        let ends = [200, 100, 300].map(|until| {
            state.set_harness_cooldown("claude", until).expect("set");
            state.cooldowns(0).expect("read")[0].until
        });

        // Assert
        assert_eq!(ends, [200, 200, 300]);
    }

    #[test]
    fn the_aeons_limit_holds_for_its_own_terminal_until_it_ends() {
        // Setup
        let state = InMemorySwarmState::new();
        state.set_aeon_limit("t-aeon", Some("claude"), 200).expect("limit");

        // Execute
        let limits = [("t-aeon", 199), ("t-aeon", 200), ("t-other", 199)]
            .map(|(terminal, now)| state.aeon_limit(terminal, now).expect("read"));

        // Assert
        assert_eq!(limits, [Some(200), None, None]);
    }

    fn cooldown(harness: &str, model: Option<&str>, until: u64) -> Cooldown {
        Cooldown { harness: harness.to_owned(), model: model.map(str::to_owned), until }
    }

    #[test]
    fn ending_a_harnesss_cooldown_also_ends_its_models_the_polling_stop_and_the_limit_of_an_aeon_on_it() {
        // Setup
        let aeon_harnesses = [Some("claude"), Some("pi"), None];
        let states = aeon_harnesses.map(|aeon_harness| {
            let state = InMemorySwarmState::new();
            state.set_harness_cooldown("claude", 200).expect("claude");
            state.set_model_cooldown("claude", "fable", 250).expect("fable");
            state.set_model_cooldown("claude", "opus", 100).expect("opus");
            state.set_harness_cooldown("pi", 300).expect("pi");
            state.set_model_cooldown("pi", "qwen", 350).expect("qwen");
            state.set_launch_stop(Some(200)).expect("stop");
            state.set_aeon_limit("t-aeon", aeon_harness, 200).expect("aeon limit");
            state
        });

        // Execute
        let ended = states.each_ref().map(|state| state.end_cooldowns("claude", 100).expect("end"));

        // Assert
        let claudes = [cooldown("claude", None, 200), cooldown("claude", Some("fable"), 250)];
        assert_eq!(ended, [claudes.clone(), claudes.clone(), claudes], "opus had cooled down already");
        for state in &states {
            assert_eq!(
                state.cooldowns(0).expect("left"),
                [cooldown("pi", None, 300), cooldown("pi", Some("qwen"), 350)]
            );
            assert_eq!(state.launch_stop(100).expect("stop"), None);
        }
        let limits = states.each_ref().map(|state| state.aeon_limit("t-aeon", 100).expect("aeon limit"));
        assert_eq!(limits, [None, Some(200), Some(200)]);
    }

    #[test]
    fn ending_the_cooldown_of_a_harness_that_is_not_cooling_down_changes_nothing() {
        // Setup
        let state = InMemorySwarmState::new();
        state.set_harness_cooldown("claude", 100).expect("claude");
        state.set_harness_cooldown("pi", 300).expect("pi");
        state.set_launch_stop(Some(200)).expect("stop");
        state.set_aeon_limit("t-aeon", Some("claude"), 200).expect("aeon limit");

        // Execute
        let ended = ["claude", "codex"].map(|harness| state.end_cooldowns(harness, 100).expect("end"));
        let cools_again = state.set_cooldown_unless_ended(&cooldown("claude", None, 400), 50).expect("cool");

        // Assert
        assert_eq!(ended, [[], []]);
        assert!(cools_again, "no end was kept");
        assert_eq!(state.launch_stop(100).expect("stop"), Some(200));
        assert_eq!(state.aeon_limit("t-aeon", 100).expect("aeon limit"), Some(200));
    }

    #[test]
    fn only_a_limit_that_showed_after_the_end_starts_a_cooldown_again() {
        // Setup
        let state = InMemorySwarmState::new();
        state.set_harness_cooldown("claude", 200).expect("claude");
        state.end_cooldowns("claude", 100).expect("end");
        let (harness, model) = (cooldown("claude", None, 400), cooldown("claude", Some("fable"), 500));
        let other = cooldown("pi", None, 300);

        // Execute
        let old = [99, 100].map(|at| {
            [&harness, &model].map(|cooldown| state.set_cooldown_unless_ended(cooldown, at).expect("old limit"))
        });
        let after_old = state.cooldowns(0).expect("cooldowns");
        let elsewhere = state.set_cooldown_unless_ended(&other, 99).expect("another harness");
        let new = [&harness, &model].map(|cooldown| state.set_cooldown_unless_ended(cooldown, 101).expect("new limit"));

        // Assert
        assert_eq!((old, after_old), ([[false; 2]; 2], Vec::new()));
        assert_eq!((elsewhere, new), (true, [true; 2]));
        assert_eq!(state.cooldowns(0).expect("cooldowns"), [harness, other, model]);
    }

    #[test]
    fn a_recorded_launch_stop_reads_as_none_once_it_ends_or_is_cleared() {
        // Setup
        let state = InMemorySwarmState::new();
        state.set_launch_stop(Some(200)).expect("record");

        // Execute
        let (running, ended) = (state.launch_stop(199).expect("running"), state.launch_stop(200).expect("ended"));
        state.set_launch_stop(None).expect("clear");
        let cleared = state.launch_stop(199).expect("cleared");

        // Assert
        assert_eq!((running, ended, cleared), (Some(200), None, None));
    }

    #[test]
    fn the_shared_memory_limit_reads_since_when_agents_are_at_it_until_they_are_below_it() {
        // Setup
        let state = InMemorySwarmState::new();
        let before = state.memory_limit_since().expect("before");

        // Execute
        state.set_memory_limit_since(Some(900)).expect("at the limit");
        let at_limit = state.memory_limit_since().expect("at the limit");
        state.set_memory_limit_since(None).expect("below it");

        // Assert
        assert_eq!((before, at_limit), (None, Some(900)));
        assert_eq!(state.memory_limit_since().expect("below it"), None);
    }

    #[test]
    fn a_resume_while_already_polling_changes_the_polling_mark() {
        // Setup
        let state = InMemorySwarmState::new();

        // Execute
        let marks = [DaemonPollingState::Polling, DaemonPollingState::Paused].map(|set| {
            state.set_polling_state(set).expect("set");
            state.polling_mark().expect("mark")
        });

        // Assert
        assert_eq!(marks[0], PollingMark { state: DaemonPollingState::Polling, resumes: 1 });
        assert_eq!(marks[1], PollingMark { state: DaemonPollingState::Paused, resumes: 1 });
    }

    #[test]
    fn tracks_activity_cooldowns_polling_and_held_messages_in_memory() {
        // Setup
        let state = InMemorySwarmState::new();
        let mark = ActivityMark {
            terminal: "t1".to_owned(),
            state: "working".to_owned(),
            status_message: Some("Running".to_owned()),
            foreground: None,
            since: 10,
            pressure: Vec::new(),
        };
        let held = HeldMessage { terminal: "t2".to_owned(), about: "CI".to_owned(), reason: "full".to_owned() };
        let repo = RepoId::parse("acme/app").expect("repo");

        // Execute
        state.save_agent_activity(std::slice::from_ref(&mark)).expect("save activity");
        state.set_harness_cooldown("claude", 200).expect("harness cooldown");
        state.set_model_cooldown("pi", "local", 300).expect("model cooldown");
        state.replace_held_messages(&repo, std::slice::from_ref(&held), 50).expect("hold");
        state.set_polling_state(DaemonPollingState::Paused).expect("pause");

        // Assert
        assert_eq!(state.load_agent_activity().expect("load"), [mark]);
        assert!(state.is_harness_in_cooldown("claude", 150).expect("cooling"));
        assert!(!state.is_harness_in_cooldown("claude", 250).expect("expired"));
        assert!(state.is_model_in_cooldown("pi", "local", 250).expect("cooling"));
        assert_eq!(state.held_messages(&repo).expect("held"), [(held, 50)]);
        assert_eq!(state.polling_state().expect("polling"), DaemonPollingState::Paused);
    }

    fn session(session_id: &str) -> ReportedSession {
        let transcript = format!("/transcripts/{session_id}.jsonl").into();
        ReportedSession {
            harness: HarnessKind::Claude,
            session_id: session_id.to_owned(),
            root_session_id: session_id.to_owned(),
            transcript,
        }
    }

    #[test]
    fn the_first_session_that_no_other_one_started_stays_the_agents_own_until_it_is_forgotten() {
        // Setup
        let state = InMemorySwarmState::new();
        let subagent = ReportedSession { root_session_id: "s1".to_owned(), ..session("sub") };
        let own = || {
            let sessions = state.agent_readings().expect("readings").sessions;
            sessions.get("ldthmrgp").map(|session| session.session_id.clone())
        };
        let newest = || state.newest_own_session("ldthmrgp").expect("newest").map(|session| session.session_id);

        // Execute
        let owned = [subagent.clone(), session("s1"), session("s2"), subagent].map(|reported| {
            state.report_session("ldthmrgp", reported).expect("report");
            (own(), newest())
        });
        state.report_session_cost("ldthmrgp", 40).expect("cost");
        let cost = state.session_cost("ldthmrgp").expect("cost");
        let reported = state.reported_sessions().expect("sessions").len();
        state.forget_sessions("ldthmrgp").expect("forget");

        // Assert
        let (first, second) = (Some("s1".to_owned()), Some("s2".to_owned()));
        let expected = [(None, None), (first.clone(), first.clone()), (first.clone(), second.clone()), (first, second)];
        assert_eq!(owned, expected);
        assert_eq!(cost, Some(40));
        assert_eq!(reported, 3, "the activity watch still reads the subagent's transcript");
        assert_eq!((own(), newest(), state.session_cost("ldthmrgp").expect("cost")), (None, None, None));
    }

    #[test]
    fn an_agent_keeps_its_newest_sessions_once_each() {
        // Setup
        let state = InMemorySwarmState::new();
        let ids: Vec<String> = (0..=MAX_SESSIONS).map(|id| id.to_string()).collect();
        let report = |id: &str| state.report_session("ldthmrgp", session(id)).expect("report");

        // Execute
        ids[..MAX_SESSIONS].iter().for_each(|id| report(id));
        report("0");
        report(&ids[MAX_SESSIONS]);

        // Assert
        let kept: Vec<String> =
            state.reported_sessions().expect("sessions").into_iter().map(|(_, kept)| kept.session_id).collect();
        let newest = [&ids[2..MAX_SESSIONS], &["0".to_owned(), ids[MAX_SESSIONS].clone()]].concat();
        assert_eq!(kept, newest);
    }

    #[test]
    fn the_last_entry_only_moves_forward_and_a_forgotten_session_sets_none() {
        // Setup
        let state = InMemorySwarmState::new();
        let last_entry = || state.agent_readings().expect("readings").last_entries.get("ldthmrgp").copied();
        state.report_session("ldthmrgp", session("s1")).expect("report");

        // Execute
        let entries = [50, 40].map(|at| {
            state.record_entry("ldthmrgp", &session("s1"), at).expect("record");
            last_entry()
        });
        state.forget_sessions("ldthmrgp").expect("forget");
        let forgotten = last_entry();
        state.record_entry("ldthmrgp", &session("s1"), 60).expect("record");

        // Assert
        assert_eq!(entries, [Some(50), Some(50)]);
        assert_eq!((forgotten, last_entry()), (None, None));
    }

    #[test]
    fn an_agent_keeps_the_newest_answer_of_each_model_but_none_of_a_subagent_or_a_forgotten_session() {
        // Setup
        let state = InMemorySwarmState::new();
        let subagent = ReportedSession { root_session_id: "s1".to_owned(), ..session("sub") };
        for reported in [session("s1"), subagent.clone()] {
            state.report_session("ldthmrgp", reported).expect("report");
        }
        let answer = |session: &ReportedSession, model: &str, at: u64| {
            state.record_model("ldthmrgp", session, model, at).expect("record");
        };
        let models = || state.agent_readings().expect("readings").models.remove("ldthmrgp");

        // Execute
        for (model, at) in [("claude-opus-5-6", 50), ("claude-sonnet-5-6", 60), ("claude-opus-5-6", 40)] {
            answer(&session("s1"), model, at);
        }
        answer(&subagent, "claude-haiku-5-5", 70);
        let kept = models();
        state.forget_sessions("ldthmrgp").expect("forget");
        let forgotten = models();
        answer(&session("s1"), "claude-opus-5-6", 80);

        // Assert
        let expected = [("claude-opus-5-6", 50), ("claude-sonnet-5-6", 60)].map(|(model, at)| (model.to_owned(), at));
        assert_eq!(kept, Some(BTreeMap::from(expected)));
        assert_eq!((forgotten, models()), (None, None));
    }

    fn dismissal(item: &str) -> ArchonAct {
        ArchonAct::Dismiss { item: item.to_owned() }
    }

    #[test]
    fn an_archon_has_one_wake_that_waits_and_any_number_of_other_changes() {
        // Setup
        let state = InMemorySwarmState::new();
        let add = |agent: &str, act| state.add_archon_change(agent, act, UNDO).expect("state");

        // Execute
        let ids = [
            add("herald", dismissal("item-1")),
            add("herald", ArchonAct::Wake),
            add("herald", ArchonAct::Wake),
            add("scribe", ArchonAct::Wake),
            add("herald", dismissal("item-2")),
        ];

        // Assert
        assert_eq!(ids, [Some(1), Some(2), None, Some(3), Some(4)]);
        let kept = state.archon_changes().expect("state");
        assert_eq!(
            kept.iter().map(|change| (change.id, change.agent.as_str())).collect::<Vec<_>>(),
            [(1, "herald"), (2, "herald"), (3, "scribe"), (4, "herald")]
        );
    }

    #[test]
    fn a_change_of_an_archon_is_taken_once_and_by_its_own_id() {
        // Setup
        let state = InMemorySwarmState::new();
        for item in ["item-1", "item-2"] {
            state.add_archon_change("herald", dismissal(item), UNDO).expect("state");
        }

        // Execute
        let taken =
            [2, 2, 7].map(|id| state.take_archon_change(id).expect("state").map(|(change, act)| (change.id, act)));

        // Assert
        assert_eq!(taken, [Some((2, dismissal("item-2"))), None, None]);
        assert_eq!(state.archon_changes().expect("state").len(), 1);
    }

    #[test]
    fn a_dropped_dismissal_leaves_every_other_change() {
        // Setup
        let state = InMemorySwarmState::new();
        let acts = [ArchonAct::Message { item: "item-1".to_owned() }, dismissal("item-1"), dismissal("item-2")];
        for act in acts {
            state.add_archon_change("herald", act, UNDO).expect("state");
        }

        // Execute
        state.drop_archon_dismissal("item-1").expect("state");

        // Assert
        let kept = state.archon_changes().expect("state");
        assert_eq!(kept.iter().map(|change| change.id).collect::<Vec<_>>(), [1, 3]);
    }
}
