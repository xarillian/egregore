//! Decoupled agent terminal, worktree, sleep-inhibitor, and runtime-state contracts shared across `swarm`, `factory`,
//! and `interface`.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::context_limit::ContextLimit;
use crate::declared_env::{DeclaredEnvironment, EmbeddedSkill};
use crate::error::Result;
use crate::fingerprint::Fingerprint;
use crate::git::CommitMessage;
use crate::ids::RepoId;
use crate::usage_limit::UsageLimit;

/// Terminal label marking the harness running inside an agent terminal.
pub const HARNESS_LABEL: &str = "egregore.harness";
/// Terminal label naming the repository of an agent launched by the daemon.
pub const REPO_LABEL: &str = "egregore.repo";
/// Terminal label naming an agent's stage: `spec`, `implement`, or `repair`.
pub const STAGE_LABEL: &str = "egregore.stage";
/// Terminal label naming the model of an agent launched by the daemon.
pub const MODEL_LABEL: &str = "egregore.model";
/// Terminal label carrying the fingerprint of an agent's work.
pub const FINGERPRINT_LABEL: &str = "egregore.fingerprint";
/// Terminal label naming the worktree a servitor works in. Only the daemon sets it, since a sandboxed servitor has no
/// Herdr, so the daemon trusts it to say where an approved change goes.
pub const WORKTREE_LABEL: &str = "egregore.worktree";

/// Fixed terminal name for the long-lived aeon agent.
pub const AEON_TERMINAL_NAME: &str = "aeon";
/// Previous aeon terminal name kept for recognizing already-running terminals during upgrade.
pub const LEGACY_AEON_TERMINAL_NAME: &str = "egregore-aeon";
/// Previous terminal name kept for recognizing already-running terminals during upgrade.
pub const LEGACY_DEMIURGE_TERMINAL_NAME: &str = "egregore-demiurge";
/// Terminal name for the daemon that bare `egregore` starts in Herdr when run outside it.
pub const DAEMON_TERMINAL_NAME: &str = "egregore";

/// Terminal label key marking the aeon or daemon role without claiming a harness slot.
pub const AEON_ROLE_LABEL: &str = "egregore.role";
/// Terminal label value marking the aeon role.
pub const AEON_ROLE_VALUE: &str = "aeon";
/// Previous role label value kept for recognizing already-running terminals during upgrade.
pub const LEGACY_DEMIURGE_ROLE_VALUE: &str = "demiurge";
/// Value of [`AEON_ROLE_LABEL`] that bare `egregore` puts on the terminal its daemon runs in.
pub const DAEMON_ROLE_VALUE: &str = "daemon";

/// Terminal label naming the harness the aeon runs on. It is not [`HARNESS_LABEL`], because that label claims a harness
/// slot and the aeon holds none.
pub const AEON_HARNESS_LABEL: &str = "egregore.aeon-harness";

/// Terminal label naming the archon that runs in the terminal. An archon's terminal has no [`HARNESS_LABEL`], because
/// that label claims a harness slot and an archon holds none.
pub const ARCHON_LABEL: &str = "egregore.archon";
/// Terminal label naming the harness that an archon runs on.
pub const ARCHON_HARNESS_LABEL: &str = "egregore.archon-harness";
/// Terminal label carrying a hash of the command that an archon's terminal started with, without its session and its
/// first message. The daemon replaces a terminal whose hash is out of date.
pub const ARCHON_LAUNCH_LABEL: &str = "egregore.archon-launch";
/// How long the daemon takes at most to open the terminal of an archon. The server of a local model starts the slowest.
pub const OPEN_TERMINAL_TIMEOUT: Duration = Duration::from_secs(300);
/// How long the daemon waits at most for one answer of a tracker or a forge.
pub const FORGE_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Whether the daemon works, stands by, or stands by and has asked the servitors to stop.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DaemonPollingState {
    #[default]
    Polling,
    Paused,
    Stopped,
}

impl DaemonPollingState {
    /// Returns whether the daemon stands by, as it does while paused or stopped.
    #[must_use]
    pub const fn stands_by(self) -> bool {
        matches!(self, Self::Paused | Self::Stopped)
    }
}

/// The newest change of the polling state that can still be undone. A change to [`DaemonPollingState::Polling`] waits
/// until the undo time ends, and any other change is already in force.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PollingUndo {
    pub id: u64,
    pub from: DaemonPollingState,
    pub to: DaemonPollingState,
    /// When the undo time ends, in milliseconds since the epoch.
    pub undo_until_ms: u64,
    /// The full undo time, in milliseconds.
    pub undo_ms: u64,
}

impl PollingUndo {
    /// Returns whether the change is not in force yet.
    #[must_use]
    pub const fn waits(&self) -> bool {
        matches!(self.to, DaemonPollingState::Polling)
    }
}

/// A request to the agent in `terminal` to finish its step and end its turn. It is open until the agent is told to
/// continue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopRequest {
    pub terminal: String,
    /// The agent's terminal name, or its address when the terminal has none.
    pub agent: String,
    /// Unix epoch seconds.
    pub asked_at: u64,
    /// When the operator resumed this agent alone (Unix epoch seconds). The ledger keeps a resumed request until the
    /// polling state is next set, so the daemon does not ask that agent again.
    pub resumed_at: Option<u64>,
}

impl StopRequest {
    /// Returns an open request to the agent in `terminal`, asked at `asked_at`.
    #[must_use]
    pub fn of(terminal: &TerminalInfo, asked_at: u64) -> Self {
        let agent = terminal.name_or_address().to_owned();
        Self { terminal: terminal.address.clone(), agent, asked_at, resumed_at: None }
    }

    /// Returns whether the agent has yet to be told to continue.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.resumed_at.is_none()
    }

    /// Returns whether this request was made to the agent in `terminal`. Herdr may give a closed terminal's address to
    /// a new agent, so the agent name has to match too.
    #[must_use]
    pub fn is_for(&self, terminal: &TerminalInfo) -> bool {
        self.terminal == terminal.address && self.agent == terminal.name_or_address()
    }

    /// Returns whether `agent` is this request's terminal address or agent name.
    #[must_use]
    pub fn names(&self, agent: &str) -> bool {
        self.terminal == agent || self.agent == agent
    }
}

/// How far an agent that was asked to stop has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopProgress {
    /// The agent is still on its step.
    Stopping,
    Stopped,
}

impl StopProgress {
    /// Returns how far the agent in `terminal` has got, or `None` when no open request in `requests` is for it.
    #[must_use]
    pub fn of(requests: &[StopRequest], terminal: &TerminalInfo) -> Option<Self> {
        let asked = requests.iter().any(|request| request.is_open() && request.is_for(terminal));
        let busy = is_busy_status(&terminal.status_state);
        asked.then_some(if busy { Self::Stopping } else { Self::Stopped })
    }

    /// Returns the word `status` and the ledger's `runs` rows show in place of the agent's state.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stopping => "stopping",
            Self::Stopped => "stopped",
        }
    }
}

/// Opaque reference tying a `swarm` agent launch to higher-level work (such as a factory issue or pull request).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkRef {
    pub kind: String,
    pub key: String,
    pub labels: Vec<(String, String)>,
}

/// Message for an idle agent that waits because its harness has no slot to give.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldMessage {
    pub terminal: String,
    /// What the message is about, such as `CI repair for pull request #145`.
    pub about: String,
    pub reason: String,
}

/// Activity timing and status message reported for a live terminal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalActivity {
    pub started_at_epoch_secs: Option<u64>,
    pub status_since_epoch_secs: Option<u64>,
    pub status_message: Option<String>,
    /// Command line of the process in the terminal's foreground, in full.
    pub foreground: Option<String>,
    /// The usage-limit notice on the screen. Only resting agent terminals carry one.
    pub usage_limit: Option<UsageLimit>,
}

/// Time in which the kernel held every running process of an agent back for lack of memory (Unix epoch seconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PressureSpan {
    pub from: u64,
    pub until: u64,
}

/// A session of a harness, by which the harness can open it again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSession {
    pub harness: String,
    pub session_id: String,
    /// The absolute path of the session's transcript.
    pub transcript: PathBuf,
}

/// What the daemon last read about each agent outside its terminal, by terminal name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentReadings {
    /// The time of the newest tool call, tool result, or message in the agent's transcripts (Unix epoch seconds).
    pub last_entries: BTreeMap<String, u64>,
    pub pressure: BTreeMap<String, Vec<PressureSpan>>,
    /// The session that each agent started in. Subagents run in others.
    pub sessions: BTreeMap<String, AgentSession>,
    /// The models that answered each agent, by the IDs in its transcripts, with the time of the newest request to each
    /// (Unix epoch seconds). Those of its subagents are left out.
    pub models: BTreeMap<String, BTreeMap<String, u64>>,
}

/// What an agent terminal showed when the daemon last saw the agent act.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityMark {
    pub terminal: String,
    pub state: String,
    pub status_message: Option<String>,
    pub foreground: Option<String>,
    /// When the terminal last changed or the agent's transcript last got an entry, whichever is later (Unix epoch
    /// seconds).
    pub since: u64,
    /// The memory pressure on the agent that lasted beyond `since`.
    pub pressure: Vec<PressureSpan>,
}

/// A harness, or one model on it, that takes no new agent until `until` (Unix epoch seconds).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cooldown {
    pub harness: String,
    /// The model that cools down, or `None` when the whole harness does.
    pub model: Option<String>,
    pub until: u64,
}

/// Terminal handle reported by [`HarnessLauncher`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalInfo {
    pub address: String,
    pub name: Option<String>,
    pub cwd: PathBuf,
    pub status_state: String,
    pub labels: BTreeMap<String, String>,
    pub activity: TerminalActivity,
}

impl TerminalInfo {
    /// Returns the terminal's name, or its address when it has none.
    #[must_use]
    pub fn name_or_address(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.address)
    }
}

/// Summary counts of active swarm agents reported over `SwarmObserver`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentCounts {
    pub working: usize,
    pub waiting: usize,
    pub aeon: String,
    /// The `working` agents that were asked to stop.
    pub stopping: usize,
    /// The `waiting` agents that were asked to stop.
    pub stopped: usize,
}

impl AgentCounts {
    /// Counts working and waiting agent terminals (those carrying [`HARNESS_LABEL`]), counts those among them that
    /// `requests` asks to stop, and identifies the aeon address.
    #[must_use]
    pub fn from_terminals(terminals: &[TerminalInfo], requests: &[StopRequest]) -> Self {
        let mut counts = Self::default();
        for terminal in terminals {
            if is_aeon_terminal(terminal) && counts.aeon.is_empty() {
                counts.aeon.clone_from(&terminal.address);
            }
            if !terminal.labels.contains_key(HARNESS_LABEL) {
                continue;
            }
            if is_busy_status(&terminal.status_state) {
                counts.working += 1;
            } else {
                counts.waiting += 1;
            }
            match StopProgress::of(requests, terminal) {
                Some(StopProgress::Stopping) => counts.stopping += 1,
                Some(StopProgress::Stopped) => counts.stopped += 1,
                None => {}
            }
        }
        counts
    }
}

/// Herdr's agent states in which the agent is mid-turn: `working`, or `blocked` on a permission, question, or sign-in
/// prompt.
const BUSY_STATES: [&str; 2] = ["working", BLOCKED];

const BLOCKED: &str = "blocked";

/// Herdr's agent states in which the agent rests, plus `""` for a terminal whose program never reported a state, such
/// as a plain shell.
const RESTING_STATES: [&str; 4] = ["", "idle", "done", "error"];

/// Returns whether a terminal in Herdr state `state` is mid-turn. A state Herdr does not document counts as resting.
#[must_use]
pub fn is_busy_status(state: &str) -> bool {
    BUSY_STATES.contains(&state)
}

/// Returns whether an agent in Herdr state `state` waits for a person, at a permission, question, or sign-in prompt.
#[must_use]
pub fn is_blocked_status(state: &str) -> bool {
    state == BLOCKED
}

/// Returns whether `state` is one of the agent states Herdr documents (`hc schema`), or the empty state of a terminal
/// whose program never reported one.
#[must_use]
pub fn is_known_status(state: &str) -> bool {
    BUSY_STATES.contains(&state) || RESTING_STATES.contains(&state)
}

/// Returns whether `name` is a terminal name the aeon runs under, legacy names included.
#[must_use]
pub fn is_aeon_name(name: &str) -> bool {
    matches!(name, AEON_TERMINAL_NAME | LEGACY_AEON_TERMINAL_NAME | LEGACY_DEMIURGE_TERMINAL_NAME)
}

/// Returns whether `terminal` is the long-lived aeon (or legacy `demiurge`) terminal.
#[must_use]
pub fn is_aeon_terminal(terminal: &TerminalInfo) -> bool {
    let by_name = terminal.name.as_deref().is_some_and(is_aeon_name);
    let by_label = matches!(
        terminal.labels.get(AEON_ROLE_LABEL).map(String::as_str),
        Some(AEON_ROLE_VALUE | LEGACY_DEMIURGE_ROLE_VALUE)
    );
    by_name || by_label
}

/// Returns the archon that runs in `terminal`. The label decides, because Herdr's name for the terminal can be shortened.
#[must_use]
pub fn archon_in(terminal: &TerminalInfo) -> Option<&str> {
    terminal.labels.get(ARCHON_LABEL).map(String::as_str)
}

/// Returns the name the agent in `terminal` goes by on the board: `aeon` for the aeon, whatever its terminal is called,
/// and its terminal's name for an agent the daemon launched.
#[must_use]
pub fn board_name(terminal: &TerminalInfo) -> Option<&str> {
    if is_aeon_terminal(terminal) {
        return Some(AEON_TERMINAL_NAME);
    }
    terminal.name.as_deref().filter(|_| terminal.labels.contains_key(HARNESS_LABEL))
}

/// Returns whether `terminal` is the terminal running the egregore daemon.
#[must_use]
pub fn is_daemon_terminal(terminal: &TerminalInfo) -> bool {
    terminal.name.as_deref() == Some(DAEMON_TERMINAL_NAME)
        || terminal.labels.get(AEON_ROLE_LABEL).map(String::as_str) == Some(DAEMON_ROLE_VALUE)
}

/// Advances `stored` marks to what `terminals` show and `readings` hold at `now`, covering only agent terminals.
///
/// A terminal showing what its stored mark shows keeps the mark's `since`, or moves it forward to the agent's last
/// transcript entry. Any other agent terminal is marked at `now`, and marks of terminals that no longer exist drop out.
/// A mark keeps its stored pressure while `readings` have none for its agent.
#[must_use]
pub fn advance_activity(
    stored: &[ActivityMark],
    terminals: &[TerminalInfo],
    readings: &AgentReadings,
    now: u64,
) -> Vec<ActivityMark> {
    terminals
        .iter()
        .filter(|terminal| terminal.labels.contains_key(HARNESS_LABEL))
        .map(|terminal| {
            let name = terminal.name.as_deref().unwrap_or_default();
            let prior = stored.iter().find(|mark| mark.terminal == terminal.address);
            let mut mark = ActivityMark {
                terminal: terminal.address.clone(),
                state: terminal.status_state.clone(),
                status_message: terminal.activity.status_message.clone(),
                foreground: terminal.activity.foreground.clone(),
                since: now,
                pressure: Vec::new(),
            };
            if let Some(prior) = prior.filter(|prior| shows_the_same(prior, &mark)) {
                let last_entry = readings.last_entries.get(name).copied().unwrap_or(0);
                mark.since = prior.since.max(last_entry).min(now);
            }
            let pressure = readings.pressure.get(name).or_else(|| prior.map(|prior| &prior.pressure));
            mark.pressure = pressure.into_iter().flatten().filter(|span| span.until > mark.since).copied().collect();
            mark
        })
        .collect()
}

fn shows_the_same(prior: &ActivityMark, seen: &ActivityMark) -> bool {
    prior.state == seen.state && prior.status_message == seen.status_message && prior.foreground == seen.foreground
}

/// Which harness hook set an agent receives at launch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HookProfile {
    /// Full task-branch hook set (`Start`, `Guard`, `Secrets`, `Filter`, `Stop`) for coding servitors.
    #[default]
    TaskBranch,
    /// Hook set of a reviewer (`Start`, `Secrets`, `Filter`). It cannot write a file of the project and has no change to
    /// verify, so it goes without `Guard` and `Stop`.
    Reviewer,
    /// Hook set of an archon (`Start`, `Secrets`, `Filter`), without the guard and stop gates of a task branch. `Start`
    /// only reports the session, so that the daemon can resume one whose turns called no tool.
    Archon,
    /// Hook set of the aeon (`Secrets`, `Filter`). `Start` would set `core.hooksPath` in the operator's own checkout.
    Aeon,
}

/// Whether an agent receives Herdr subagent orchestration instructions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SubagentAccess {
    /// Agent may spawn and coordinate Herdr subagents.
    Herdr,
    /// Subagents are unavailable to this agent.
    #[default]
    Unavailable,
}

/// Ordered domain section appended to a persistent agent's standing prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptSection {
    pub id: String,
    pub order: u32,
    pub body: String,
}

/// Role-agnostic environment data passed from `factory` or `swarm` into [`HarnessCommandBuilder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvironmentBundle {
    pub scope_label: String,
    pub profile_label: String,
    pub repo_root: Option<PathBuf>,
    pub declared: DeclaredEnvironment,
    pub baseline_skills: Vec<EmbeddedSkill>,
    pub include_code_intelligence: bool,
    pub hook_profile: HookProfile,
    pub subagent_access: SubagentAccess,
    pub claude_disallowed_tools: Vec<String>,
    pub pi_excluded_tools: Vec<String>,
}

/// The sandbox that a launched agent works in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LaunchRoom {
    /// The agent writes its worktree and reaches the forge.
    #[default]
    Servitor,
    /// The agent reads a copy of a change, and has neither the worktree nor a credential for the forge.
    Reviewer,
}

/// Parameters required to spawn an agent in a worktree.
#[derive(Debug, Clone)]
pub struct AgentLaunchSpec {
    pub name: String,
    pub title: String,
    pub heading: String,
    pub repo: RepoId,
    pub harness: String,
    pub model: String,
    pub effort: String,
    pub context_limit: ContextLimit,
    pub work: WorkRef,
    pub worktree: PathBuf,
    pub branch: String,
    pub prompt: String,
    /// The directory through which the project's worktrees share compiled dependencies, or `None` when they share none.
    pub shared_target_dir: Option<PathBuf>,
    pub environment: EnvironmentBundle,
    /// The fingerprint of the agent's work, or `None` for a reviewer, because a terminal with the fingerprint of a change
    /// counts as its implementing agent.
    pub fingerprint: Option<Fingerprint>,
    /// The issue the agent works on, such as `#42`, or `None` for a pull request that belongs to no issue.
    pub issue: Option<String>,
    /// The session that the agent continues, with `prompt` as the next message in it, or `None` for a new session.
    pub resume: Option<AgentSession>,
    pub room: LaunchRoom,
}

impl AgentLaunchSpec {
    /// Returns the terminal labels naming the agent's work reference and its fingerprint.
    #[must_use]
    pub fn work_labels(&self) -> Vec<(String, String)> {
        let mut labels = self.work.labels.clone();
        labels
            .extend(self.fingerprint.iter().map(|fingerprint| (FINGERPRINT_LABEL.to_owned(), fingerprint.to_string())));
        labels
    }
}

/// Parameters required to spawn the long-lived aeon terminal without a worktree or branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AeonLaunchSpec {
    pub name: String,
    pub heading: String,
    pub harness: String,
    pub model: String,
    pub mode: Option<String>,
    pub effort: String,
    pub context_limit: ContextLimit,
    pub cwd: PathBuf,
    pub prompt: String,
    pub environment: EnvironmentBundle,
}

/// Builds harness command lines and reads harness rate/usage limits without coupling runtime adapters directly to
/// `crates/harness/*` implementation crates.
pub trait HarnessCommandBuilder: fmt::Debug + Send + Sync {
    /// Runs any identity preflight check before launching a terminal.
    ///
    /// # Errors
    ///
    /// Returns an error if the preflight fails.
    fn preflight(&self) -> Result<()>;

    /// Builds the argv that starts an agent terminal for `spec`.
    ///
    /// # Errors
    ///
    /// Returns an error if preparing the environment or wrapping the identity fails.
    fn build_agent_command(&self, spec: &AgentLaunchSpec) -> Result<Vec<String>>;

    /// Builds the argv that starts an aeon terminal for `spec`.
    ///
    /// # Errors
    ///
    /// Returns an error if preparing the environment or wrapping the identity fails.
    fn build_aeon_command(&self, spec: &AeonLaunchSpec) -> Result<Vec<String>>;

    /// Returns whether launch output or a launch error names a rate or usage limit.
    fn looks_rate_limited(&self, text: &str) -> bool;

    /// Returns any usage-limit notice shown at the bottom of a resting agent's `screen`.
    fn usage_limit_on_screen(&self, screen: &str, rested_at: u64) -> Option<UsageLimit>;

    /// Returns the last message that the agent wrote in `session`, or `None` when its transcript holds none.
    ///
    /// # Errors
    ///
    /// Returns an error if the transcript cannot be read.
    fn last_message(&self, session: &AgentSession) -> Result<Option<String>>;
}

/// Outcome of launching an agent via [`HarnessLauncher`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchOutcome {
    Launched {
        terminal_address: String,
        tab: TabNaming,
    },
    /// The harness said it is at a usage or rate limit.
    RateLimited {
        reason: String,
    },
    /// A new agent did not start working in time. No terminal of the launch is left.
    NotStarted {
        reason: String,
    },
    /// The harness could not continue the session that the launch names. No terminal of the launch is left.
    NotResumed {
        reason: String,
        cause: NotResumedCause,
    },
}

/// Why a launch did not continue its session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotResumedCause {
    /// The harness ended, or the transcript of the session is gone.
    SessionLost,
    /// The session did not start working in time. A machine under load can cause this, so another try can work.
    StartTimeout,
}

/// How naming an agent's Herdr tab went at launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabNaming {
    Named,
    Pending { reason: String },
}

/// Herdr tab that [`HarnessLauncher::name_pending_tabs`] named after its agent terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedTab {
    pub address: String,
    pub name: String,
}

/// Terminal launcher and process orchestrator port (implemented via Herdr `hc`).
pub trait HarnessLauncher: Sync {
    /// Lists live terminals currently managed by the swarm.
    ///
    /// # Errors
    ///
    /// Returns an error on query failure.
    fn list_terminals(&self) -> Result<Vec<TerminalInfo>>;

    /// Spawns a coding agent inside `spec.worktree` and waits until it starts working.
    ///
    /// # Errors
    ///
    /// Returns an error if launching fails unexpectedly.
    fn launch(&self, spec: &AgentLaunchSpec) -> Result<LaunchOutcome>;

    /// Spawns the long-lived aeon terminal in `spec.cwd` without `egregore.harness`.
    ///
    /// # Errors
    ///
    /// Returns an error if launching fails or times out.
    fn launch_aeon(&self, spec: &AeonLaunchSpec) -> Result<LaunchOutcome>;

    /// Submits `text` to the terminal at `address` as if typed.
    ///
    /// # Errors
    ///
    /// Returns an error if the terminal does not take the text.
    fn send(&self, address: &str, text: &str) -> Result<()>;

    /// Terminates and removes terminal `address`.
    ///
    /// # Errors
    ///
    /// Returns an error on failure.
    fn kill_and_remove(&self, address: &str) -> Result<()>;

    /// Returns when the process of terminal `address` finished (Unix epoch seconds), or `None` while it runs or once
    /// the launcher no longer knows the terminal.
    ///
    /// # Errors
    ///
    /// Returns an error when the terminal cannot be asked about.
    fn finished_at(&self, address: &str) -> Result<Option<u64>>;

    /// Returns the last message that the agent wrote in `session`, or `None` when its transcript holds none.
    ///
    /// # Errors
    ///
    /// Returns an error if the transcript cannot be read.
    fn last_message(&self, session: &AgentSession) -> Result<Option<String>>;

    /// Names the Herdr tab of each agent terminal in `terminals` whose tab still has Herdr's positional name.
    ///
    /// # Errors
    ///
    /// Returns an error when the Herdr app answers with something unreadable.
    fn name_pending_tabs(&self, terminals: &[TerminalInfo]) -> Result<Vec<NamedTab>>;
}

/// Herdr window pane manager.
pub trait PaneManager {
    /// Focuses the pane holding `terminal_address`.
    ///
    /// # Errors
    ///
    /// Returns an error when the window refuses focus.
    fn focus_terminal(&self, terminal_address: &str) -> Result<()>;
}

/// Git checkout of a branch: the main checkout or a linked worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkout {
    pub path: PathBuf,
    pub branch: String,
    pub head: String,
    /// The fingerprint the daemon wrote into the checkout's git directory, `None` for a checkout it did not make.
    pub fingerprint: Option<Fingerprint>,
}

/// What bringing the default branch's guarded files into a worktree did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardedFiles {
    /// The paths written or removed, possibly none.
    Brought(Vec<String>),
    /// A running sandbox does not mount these paths read-only, so nothing was written.
    NeedsNewSandbox(Vec<String>),
}

/// Git worktree lifecycle manager port.
pub trait WorktreeManager: Sync {
    /// Lists worktrees currently checked out under `<repo_path>/.agents/worktrees/`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] on git worktree inspection failure.
    fn list_managed(&self, repo_path: &Path) -> Result<Vec<Checkout>>;

    /// Lists every checkout of `repo_path` that has a branch, the main checkout included.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] on git worktree inspection failure.
    fn list_checkouts(&self, repo_path: &Path) -> Result<Vec<Checkout>>;

    /// Opens or reuses a worktree at `<repo_path>/.agents/worktrees/<slug>` off `origin/<default_branch>`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] if git worktree creation fails.
    fn open_or_reuse(&self, repo_path: &Path, default_branch: &str, slug: &str, branch: &str) -> Result<PathBuf>;

    /// Opens or reuses a worktree at `<repo_path>/.agents/worktrees/<slug>` holding the head of `origin/<head_ref>`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] if the fetch or worktree creation fails.
    fn open_for_pull_request(&self, repo_path: &Path, slug: &str, head_ref: &str) -> Result<PathBuf>;

    /// Writes `fingerprint` into the git directory of `worktree`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] if the git directory cannot be found or written.
    fn write_fingerprint(&self, worktree: &Path, fingerprint: &Fingerprint) -> Result<()>;

    /// Reads the fingerprint in the git directory of `worktree`, `None` when there is none or it does not parse.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] if the git directory cannot be found or the file cannot be read.
    fn read_fingerprint(&self, worktree: &Path) -> Result<Option<Fingerprint>>;

    /// Returns whether `worktree` has uncommitted modifications.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] if git status fails.
    fn is_dirty(&self, worktree: &Path) -> Result<bool>;

    /// Lists commits checked out in `worktree` that no remote-tracking branch holds, newest first.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] if `git log` fails.
    fn unpushed_commits(&self, worktree: &Path) -> Result<Vec<CommitMessage>>;

    /// Returns whether `worktree`'s `HEAD` has commits that `base` does not, pushed or not.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] if `git rev-list` fails.
    fn has_commits_beyond(&self, worktree: &Path, base: &str) -> Result<bool>;

    /// Runs the project's teardown `command` in `worktree`, stopping it if it runs too long.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::RuleCommand`] when the command cannot start, fails, or runs too long.
    fn tear_down(&self, worktree: &Path, command: &[String]) -> Result<()>;

    /// Removes `worktree` and deletes its local `branch`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] if removal fails.
    fn remove_worktree(&self, repo_path: &Path, worktree: &Path, branch: &str) -> Result<()>;

    /// Creates the directory through which the worktrees of `repo_path` share compiled dependencies, and returns it.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] or [`crate::error::Error::Io`] if the main checkout cannot be found or
    /// the directory cannot be created.
    fn shared_target_dir(&self, repo_path: &Path) -> Result<PathBuf>;

    /// Writes into `worktree` the version at `tip` of each guarded file that the default branch changed and the
    /// worktree's branch did not, so a sandboxed agent can merge `tip`. Nothing is written while a merge is under way or
    /// when the branch already holds `tip`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] when `tip` cannot be fetched or compared, and
    /// [`crate::error::Error::Validation`] when a file cannot be written.
    fn bring_guarded_files(&self, worktree: &Path, default_branch: &str, tip: &str) -> Result<GuardedFiles>;

    /// Checks `commit` of `repo_path` out into a repository of its own at `copy`, in place of what is there. Returns the
    /// commit at which its history left `origin/<default_branch>`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Git`] when `repo_path` does not hold `commit` or the default branch, and
    /// [`crate::error::Error::Io`] when `copy` cannot be written.
    fn copy_commit(&self, repo_path: &Path, commit: &str, default_branch: &str, copy: &Path) -> Result<String>;

    /// Returns the folder that holds the copy of each commit under review.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Config`] when the machine has no state directory.
    fn review_copies_dir(&self) -> Result<PathBuf>;

    /// Removes the repository at `copy`, if there is one.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Io`] when it cannot be removed.
    fn remove_copy(&self, copy: &Path) -> Result<()>;
}

/// What the sleep inhibitor keeps awake while coding agents work, set by `keep_awake` in the machine configuration.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum KeepAwake {
    /// The computer sleeps and locks as usual.
    Off,
    /// The computer stays awake, and the screen can turn off and lock.
    #[default]
    Computer,
    /// The computer and the screen stay on.
    Screen,
}

/// OS power-management inhibitor keeping the machine awake while coding agents are active.
pub trait SleepInhibitor {
    /// Acquires (or keeps holding) the sleep inhibitor for `keep_awake` with human-readable `reason`. A different
    /// `keep_awake` replaces what is held, and [`KeepAwake::Off`] releases it.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Io`] if the platform inhibitor command fails to spawn, leaving what was held.
    fn acquire(&mut self, keep_awake: KeepAwake, reason: &str) -> Result<()>;

    /// Releases the sleep inhibitor if currently held.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Io`] if releasing or reaping the inhibitor fails.
    fn release(&mut self) -> Result<()>;

    /// Returns whether the sleep inhibitor is currently active.
    fn is_active(&self) -> bool;
}

/// How a sleep handed to [`Controller::rest`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slept {
    /// The whole duration passed.
    Through,
    /// The operator paused, stopped, or resumed polling first, so the rest should end now.
    Interrupted,
}

/// Whether a pass may follow a call to [`Controller::rest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rested {
    /// The next pass is due.
    Due,
    /// No pass may run yet, so the loop calls [`Controller::rest`] again unless it was asked to stop.
    Held,
}

/// Work the swarm supervision loop hosts, such as the factory. The loop decides when the controller may work. The
/// controller decides what one pass does and how long to rest after it.
pub trait Controller {
    /// Runs one pass, holding `inhibitor` while the work it started is still running.
    fn tick(&mut self, inhibitor: &mut dyn SleepInhibitor);

    /// Waits until the next pass is due through `sleep`, returning early when new work can start sooner or when
    /// `sleep` reports [`Slept::Interrupted`]. Returns [`Rested::Held`] after one short sleep while no pass may run.
    fn rest(
        &mut self,
        inhibitor: &mut dyn SleepInhibitor,
        sleep: &mut dyn FnMut(std::time::Duration) -> Slept,
    ) -> Rested;

    /// Reacts to the maintainer pausing, stopping, or resuming polling. A paused or stopped controller should let the
    /// machine sleep.
    fn polling_changed(&mut self, state: DaemonPollingState, inhibitor: &mut dyn SleepInhibitor);

    /// Does what is due while the work stands by. It reads and records what the work sees, and while polling is
    /// stopped it asks working agents to stop. It changes nothing else outside egregore's own records. The loop calls
    /// it at each standby step while polling is paused or stopped.
    fn stand_by(&mut self);

    /// Makes the next [`Controller::stand_by`] read what the work sees, whenever that would be due.
    fn observe_next(&mut self);
}

/// Pure-RAM swarm runtime state served by the daemon over Cap'n Proto RPC (never stored in SQLite).
pub trait SwarmRuntimeState: Sync {
    /// Returns the activity mark of each agent terminal the daemon last saw.
    ///
    /// # Errors
    ///
    /// Returns an error if the backing store or RPC fails.
    fn load_agent_activity(&self) -> Result<Vec<ActivityMark>>;

    /// Replaces the stored activity marks with `marks`.
    ///
    /// # Errors
    ///
    /// Returns an error if the backing store or RPC fails.
    fn save_agent_activity(&self, marks: &[ActivityMark]) -> Result<()>;

    /// Returns what the daemon last read about each agent. Outside the daemon it is empty, because the activity marks
    /// already hold it.
    ///
    /// # Errors
    ///
    /// Returns an error if the backing store or RPC fails.
    fn agent_readings(&self) -> Result<AgentReadings>;

    /// Replaces the messages held for `repo`, keeping the earliest `held_at` time for unchanged entries.
    ///
    /// # Errors
    ///
    /// Returns an error if the backing store or RPC fails.
    fn replace_held_messages(&self, repo: &RepoId, held: &[HeldMessage], at_epoch_secs: u64) -> Result<()>;

    /// Returns the messages held for `repo`, each paired with the epoch second it was first held.
    ///
    /// # Errors
    ///
    /// Returns an error if the backing store or RPC fails.
    fn held_messages(&self, repo: &RepoId) -> Result<Vec<(HeldMessage, u64)>>;

    /// Returns whether `harness` is currently in rate-limit cooldown at `now_epoch_secs`.
    ///
    /// # Errors
    ///
    /// Returns an error if the backing store or RPC fails.
    fn is_harness_in_cooldown(&self, harness: &str, now_epoch_secs: u64) -> Result<bool>;

    /// Places `harness` into cooldown until `until_epoch_secs`, for a limit that a launch met just now. For a limit seen
    /// earlier, use [`Self::set_cooldown_unless_ended`].
    ///
    /// # Errors
    ///
    /// Returns an error if the backing store or RPC fails.
    fn set_harness_cooldown(&self, harness: &str, until_epoch_secs: u64) -> Result<()>;

    /// Returns whether `(harness, model)` is currently in cooldown at `now_epoch_secs`.
    ///
    /// # Errors
    ///
    /// Returns an error if the backing store or RPC fails.
    fn is_model_in_cooldown(&self, harness: &str, model: &str, now_epoch_secs: u64) -> Result<bool>;

    /// Places `(harness, model)` into cooldown until `until_epoch_secs`, for a limit that a launch met just now. For a
    /// limit seen earlier, use [`Self::set_cooldown_unless_ended`].
    ///
    /// # Errors
    ///
    /// Returns an error if the backing store or RPC fails.
    fn set_model_cooldown(&self, harness: &str, model: &str, until_epoch_secs: u64) -> Result<()>;

    /// Returns the cooldowns still running at `now_epoch_secs`: whole harnesses first, then models, each in name order.
    ///
    /// # Errors
    ///
    /// Returns an error if the backing store or RPC fails.
    fn cooldowns(&self, now_epoch_secs: u64) -> Result<Vec<Cooldown>>;

    /// Ends the cooldowns of `harness` and of every model on it, and returns those still running at
    /// `ended_at_epoch_secs`.
    ///
    /// When it ends any, it also clears the recorded polling stop, and the aeon's limit if the aeon runs on `harness`.
    ///
    /// # Errors
    ///
    /// Returns an error if the backing store or RPC fails.
    fn end_cooldowns(&self, harness: &str, ended_at_epoch_secs: u64) -> Result<Vec<Cooldown>>;

    /// Starts `cooldown` for a limit that showed at `limited_at_epoch_secs`, and returns whether it did.
    ///
    /// It starts nothing when [`Self::end_cooldowns`] ended a cooldown of the harness at or after that time.
    ///
    /// # Errors
    ///
    /// Returns an error if the backing store or RPC fails.
    fn set_cooldown_unless_ended(&self, cooldown: &Cooldown, limited_at_epoch_secs: u64) -> Result<bool>;

    /// Records that the aeon in `terminal` rests at its usage limit until `until_epoch_secs`. `harness` is the one it
    /// runs on, or `None` when that is unknown.
    ///
    /// # Errors
    ///
    /// Returns an error if the backing store or RPC fails.
    fn set_aeon_limit(&self, terminal: &str, harness: Option<&str>, until_epoch_secs: u64) -> Result<()>;

    /// Returns when the recorded polling stop ends, or `None` when none is recorded or it has ended by
    /// `now_epoch_secs`.
    ///
    /// # Errors
    ///
    /// Returns an error if the backing store or RPC fails.
    fn launch_stop(&self, now_epoch_secs: u64) -> Result<Option<u64>>;

    /// Records when polling starts again after every harness reached its usage limit, or clears the record.
    ///
    /// # Errors
    ///
    /// Returns an error if the backing store or RPC fails.
    fn set_launch_stop(&self, until_epoch_secs: Option<u64>) -> Result<()>;

    /// Returns since when agents are at their shared memory limit (Unix epoch seconds), or `None` while they are below
    /// it. No agent starts at the limit.
    ///
    /// # Errors
    ///
    /// Returns an error if the backing store or RPC fails.
    fn memory_limit_since(&self) -> Result<Option<u64>>;
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use proptest::prelude::*;

    use super::{
        AEON_ROLE_LABEL, AEON_ROLE_VALUE, ARCHON_LABEL, ActivityMark, AgentCounts, AgentLaunchSpec, AgentReadings,
        ContextLimit, DaemonPollingState, DeclaredEnvironment, EnvironmentBundle, FINGERPRINT_LABEL, Fingerprint,
        HARNESS_LABEL, HookProfile, LaunchRoom, PollingUndo, PressureSpan, RepoId, StopProgress, StopRequest,
        SubagentAccess, TerminalActivity, TerminalInfo, WorkRef, advance_activity, archon_in, board_name,
        is_blocked_status, is_busy_status, is_known_status,
    };

    fn terminal(address: &str, name: Option<&str>, status: &str) -> TerminalInfo {
        TerminalInfo {
            address: address.to_owned(),
            name: name.map(str::to_owned),
            cwd: PathBuf::from("/work"),
            status_state: status.to_owned(),
            labels: BTreeMap::new(),
            activity: TerminalActivity::default(),
        }
    }

    const NOW: u64 = 1_000;

    fn agent() -> TerminalInfo {
        let labels = BTreeMap::from([(HARNESS_LABEL.to_owned(), "claude".to_owned())]);
        TerminalInfo { labels, ..terminal("t1", Some("ldthmrgp"), "working") }
    }

    /// Returns the mark of [`agent`] since 500, with memory pressure around that time.
    fn stored_mark() -> ActivityMark {
        ActivityMark {
            terminal: "t1".to_owned(),
            state: "working".to_owned(),
            status_message: None,
            foreground: None,
            since: 500,
            pressure: vec![PressureSpan { from: 400, until: 500 }, PressureSpan { from: 490, until: 600 }],
        }
    }

    #[test]
    fn only_an_agent_that_waits_for_a_person_is_blocked() {
        assert_eq!(["blocked", "working", "idle", ""].map(is_blocked_status), [true, false, false, false]);
    }

    #[test]
    fn the_label_of_a_terminal_names_its_archon_even_when_herdr_shortened_the_terminals_name() {
        // Setup
        let labels = BTreeMap::from([(ARCHON_LABEL.to_owned(), "acme-app-herald".to_owned())]);
        let labelled = TerminalInfo { labels, ..terminal("t1", Some("herald-1a2b3c"), "done") };
        let named_alike = terminal("t2", Some("acme-app-herald"), "done");

        // Execute
        let archons = [&labelled, &named_alike].map(archon_in);

        // Assert
        assert_eq!(archons, [Some("acme-app-herald"), None]);
    }

    #[test]
    fn a_newer_transcript_entry_moves_the_mark_forward_and_never_back_or_past_now() {
        // Setup
        let entries = [("ldthmrgp", 700), ("ldthmrgp", 300), ("ldthmrgp", 9_000), ("other", 700)];

        // Execute
        let since = entries.map(|(name, at)| {
            let last_entries = BTreeMap::from([(name.to_owned(), at)]);
            let readings = AgentReadings { last_entries, ..AgentReadings::default() };
            advance_activity(&[stored_mark()], &[agent()], &readings, NOW)[0].since
        });

        // Assert
        assert_eq!(since, [700, 500, NOW, 500]);
    }

    #[test]
    fn a_changed_terminal_is_marked_now_whatever_its_last_entry() {
        // Setup
        let readings =
            AgentReadings { last_entries: BTreeMap::from([("ldthmrgp".to_owned(), 700)]), ..AgentReadings::default() };
        let rested = TerminalInfo { status_state: "idle".to_owned(), ..agent() };

        // Execute
        let marks = advance_activity(&[stored_mark()], &[rested], &readings, NOW);

        // Assert
        assert_eq!((marks[0].since, marks[0].pressure.as_slice()), (NOW, &[][..]));
    }

    #[test]
    fn a_mark_takes_the_pressure_read_or_keeps_its_own_and_drops_what_ended_by_its_time() {
        // Setup
        let read = vec![PressureSpan { from: 100, until: 200 }, PressureSpan { from: 800, until: 900 }];
        let readings =
            AgentReadings { pressure: BTreeMap::from([("ldthmrgp".to_owned(), read)]), ..AgentReadings::default() };

        // Execute
        let [kept, taken] = [&AgentReadings::default(), &readings]
            .map(|readings| advance_activity(&[stored_mark()], &[agent()], readings, NOW)[0].pressure.clone());

        // Assert
        assert_eq!(kept, [PressureSpan { from: 490, until: 600 }]);
        assert_eq!(taken, [PressureSpan { from: 800, until: 900 }]);
    }

    #[test]
    fn only_a_terminal_that_runs_an_agent_has_a_board_name() {
        // Setup
        let shell = TerminalInfo {
            address: "t1".to_owned(),
            name: Some("ldthmrgp".to_owned()),
            cwd: PathBuf::from("/work"),
            status_state: "idle".to_owned(),
            labels: BTreeMap::new(),
            activity: TerminalActivity::default(),
        };
        let labels = BTreeMap::from([(HARNESS_LABEL.to_owned(), "claude".to_owned())]);
        let agent = TerminalInfo { labels, ..shell.clone() };

        // Execute
        let names = [&shell, &agent].map(board_name);

        // Assert
        assert_eq!(names, [None, Some("ldthmrgp")]);
    }

    #[test]
    fn working_and_blocked_agents_are_busy_and_resting_ones_are_not() {
        let busy = ["working", "blocked"].map(is_busy_status);
        let resting = ["", "idle", "done", "error"].map(is_busy_status);

        assert_eq!(busy, [true, true]);
        assert_eq!(resting, [false; 4]);
    }

    #[test]
    fn a_state_herdr_does_not_document_is_unknown_and_not_busy() {
        let thinking = ("thinking", is_known_status("thinking"), is_busy_status("thinking"));
        let blocked = ("blocked", is_known_status("blocked"), is_busy_status("blocked"));

        assert_eq!(thinking, ("thinking", false, false));
        assert_eq!(blocked, ("blocked", true, true));
    }

    proptest! {
        #[test]
        fn stopping_agents_are_among_the_working_and_stopped_ones_among_the_waiting(
            agents in prop::collection::vec(
                (prop::sample::select(vec!["working", "blocked", "idle", "done", ""]), any::<Option<Option<u64>>>()),
                0..8,
            ),
        ) {
            let mut requests = Vec::new();
            let terminals: Vec<TerminalInfo> = agents
                .iter()
                .enumerate()
                .map(|(number, (state, request))| {
                    let terminal = TerminalInfo {
                        address: format!("t{number}"),
                        name: None,
                        cwd: PathBuf::from("/work"),
                        status_state: (*state).to_owned(),
                        labels: BTreeMap::from([(HARNESS_LABEL.to_owned(), "claude".to_owned())]),
                        activity: TerminalActivity::default(),
                    };
                    if let Some(resumed_at) = *request {
                        requests.push(StopRequest { resumed_at, ..StopRequest::of(&terminal, 100) });
                    }
                    terminal
                })
                .collect();

            let counts = AgentCounts::from_terminals(&terminals, &requests);

            prop_assert!(counts.stopping <= counts.working);
            prop_assert!(counts.stopped <= counts.waiting);
            prop_assert_eq!(counts.stopping + counts.stopped, requests.iter().filter(|r| r.is_open()).count());
        }
    }

    #[test]
    fn only_a_paused_or_stopped_daemon_stands_by() {
        // Setup
        let states = [DaemonPollingState::Polling, DaemonPollingState::Paused, DaemonPollingState::Stopped];

        // Execute
        let standing_by = states.map(DaemonPollingState::stands_by);

        // Assert
        assert_eq!(standing_by, [false, true, true]);
    }

    #[test]
    fn only_a_change_to_polling_waits_for_the_undo_time() {
        // Setup
        let from = DaemonPollingState::Paused;
        let change = |to| PollingUndo { id: 1, from, to, undo_until_ms: 10, undo_ms: 10 };
        let states = [DaemonPollingState::Polling, DaemonPollingState::Paused, DaemonPollingState::Stopped];

        // Execute
        let waiting = states.map(|to| change(to).waits());

        // Assert
        assert_eq!(waiting, [true, false, false]);
    }

    #[test]
    fn a_stop_request_is_for_the_agent_it_asked_at_its_address_and_is_named_by_either() {
        // Setup
        let asked = terminal("t1", Some("herald"), "working");
        let unnamed = terminal("t1", None, "working");

        // Execute
        let request = StopRequest::of(&asked, 100);
        let resumed = StopRequest { resumed_at: Some(120), ..request.clone() };

        // Assert
        let others =
            [terminal("t1", Some("scout"), "working"), terminal("t2", Some("herald"), "working"), unnamed.clone()];
        assert!(request.is_for(&asked));
        assert_eq!(others.map(|other| request.is_for(&other)), [false; 3]);
        assert_eq!(["t1", "herald", "scout"].map(|agent| request.names(agent)), [true, true, false]);
        assert_eq!([request.is_open(), resumed.is_open()], [true, false]);
        assert_eq!([asked.name_or_address(), unnamed.name_or_address()], ["herald", "t1"]);
    }

    #[test]
    fn an_asked_agent_shows_as_stopping_while_mid_turn_and_as_stopped_once_it_rests() {
        // Setup
        let asked = [StopRequest::of(&terminal("t1", None, "idle"), 100)];
        let resumed = [StopRequest { resumed_at: Some(120), ..asked[0].clone() }];
        let shown = |requests: &[StopRequest], address: &str, status: &str| {
            StopProgress::of(requests, &terminal(address, None, status)).map(StopProgress::as_str)
        };

        // Execute
        let states = [
            shown(&asked, "t1", "working"),
            shown(&asked, "t1", "idle"),
            shown(&asked, "t2", "working"),
            shown(&resumed, "t1", "working"),
        ];

        // Assert
        assert_eq!(states, [Some("stopping"), Some("stopped"), None, None]);
    }

    #[test]
    fn agent_counts_name_the_aeon_by_its_first_terminal_and_no_other() {
        // Setup
        let aeon = |address: &str| {
            let mut aeon = terminal(address, None, "idle");
            aeon.labels.insert(AEON_ROLE_LABEL.to_owned(), AEON_ROLE_VALUE.to_owned());
            aeon
        };
        let terminals = [terminal("t1", None, "working"), aeon("t2"), terminal("t3", None, "working"), aeon("t4")];

        // Execute
        let counts = AgentCounts::from_terminals(&terminals, &[]);

        // Assert
        assert_eq!(counts.aeon, "t2");
    }

    #[test]
    fn work_labels_include_work_ref_labels_and_optional_fingerprint() {
        // Setup
        let repo = RepoId::parse("acme/app").expect("repo id");
        let fingerprint = Fingerprint::mint(&repo, &"#42", "Fix launch labels");
        let spec = AgentLaunchSpec {
            name: "herald".to_owned(),
            title: "Fix launch labels".to_owned(),
            heading: "#42".to_owned(),
            repo,
            harness: "claude".to_owned(),
            model: "sonnet".to_owned(),
            effort: "medium".to_owned(),
            context_limit: ContextLimit::Default,
            work: WorkRef {
                kind: "issue".to_owned(),
                key: "#42".to_owned(),
                labels: vec![("egregore.issue".to_owned(), "#42".to_owned())],
            },
            worktree: PathBuf::from("/work"),
            branch: "egregore/issue-42".to_owned(),
            prompt: String::new(),
            shared_target_dir: None,
            environment: EnvironmentBundle {
                scope_label: "acme/app".to_owned(),
                profile_label: "implement".to_owned(),
                repo_root: None,
                declared: DeclaredEnvironment::default(),
                baseline_skills: Vec::new(),
                include_code_intelligence: false,
                hook_profile: HookProfile::TaskBranch,
                subagent_access: SubagentAccess::Unavailable,
                claude_disallowed_tools: Vec::new(),
                pi_excluded_tools: Vec::new(),
            },
            fingerprint: Some(fingerprint.clone()),
            issue: Some("#42".to_owned()),
            resume: None,
            room: LaunchRoom::Servitor,
        };
        let reviewer = AgentLaunchSpec { fingerprint: None, room: LaunchRoom::Reviewer, ..spec.clone() };

        // Execute
        let with_fingerprint = spec.work_labels();
        let without_fingerprint = reviewer.work_labels();

        // Assert
        assert_eq!(
            with_fingerprint,
            vec![
                ("egregore.issue".to_owned(), "#42".to_owned()),
                (FINGERPRINT_LABEL.to_owned(), fingerprint.to_string()),
            ]
        );
        assert_eq!(without_fingerprint, vec![("egregore.issue".to_owned(), "#42".to_owned())]);
    }
}
