//! Factory state the daemon observes and the changes to it, which the daemon log prints and the aeon queries.

use std::collections::BTreeMap;

use crate::daemon::work_state::{Step, WaitsOn};
use crate::error::Result;
use crate::fingerprint::Fingerprint;

use super::{AgentSession, AgentStage, IssueId, RepoId, TerminalInfo, TrackedIssue};

/// One committed change to the factory's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub id: u64,
    /// When the daemon saw or made the change (Unix epoch seconds).
    pub at: u64,
    pub entry: ChangeEntry,
}

/// What changed, from which value to which, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeEntry {
    /// `None` for the daemon itself.
    pub repo: Option<RepoId>,
    /// The agent (`#42/ldthmrgp`), pull request (`PR 51`), or work the change is about.
    pub subject: String,
    pub field: String,
    pub old: Option<String>,
    pub new: Option<String>,
    pub reason: Option<String>,
}

/// An agent terminal as one pass saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentObservation {
    pub repo: RepoId,
    pub work: RunWork,
    pub stage: AgentStage,
    /// The agent's sigil, or its terminal address when it has none.
    pub agent: String,
    pub terminal: String,
    pub harness: String,
    /// `None`, like the effort and branch, for an agent the daemon did not launch.
    pub model: Option<String>,
    pub effort: Option<String>,
    pub worktree: String,
    pub branch: Option<String>,
    pub state: String,
    pub status_message: Option<String>,
    /// The fingerprint of the work, or `None` for a run that started before runs had one.
    pub fingerprint: Option<Fingerprint>,
    /// The session the agent started in, or `None` until the agent reports it.
    pub session: Option<AgentSession>,
}

/// What the daemon saw of a stalled agent when it stopped it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StallRecord {
    /// The stall in one line, such as `idle 31m with no open pull request`.
    pub reason: String,
    /// The step the nudge asked the agent to take.
    pub next_step: String,
    /// The state of the agent and its branch as a Markdown list.
    pub report: String,
    /// The last message the agent wrote, or `None` when none could be read.
    pub last_message: Option<String>,
    /// The head of the pull request on the agent's branch, or of the branch while it has none.
    pub head_sha: Option<String>,
}

/// One stall of a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionStall {
    /// When the daemon stopped the agent (Unix epoch seconds).
    pub at: u64,
    pub reason: String,
}

/// A run that the daemon stopped for a stall and whose work it has yet to give to an agent or to the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StalledRun {
    /// The ledger's id of the run.
    pub id: u64,
    pub run: AgentObservation,
    pub stall: StallRecord,
    /// Every stall of the run's session, oldest first, with this one last. A run without a session has only its own.
    pub session_stalls: Vec<SessionStall>,
    /// How many stalls in a row on this fingerprint and stage ended in a new agent without the operator's answer,
    /// counting this one.
    pub unanswered_replacements: usize,
    /// How many times the session did not start working in time when the daemon resumed it.
    pub resume_timeouts: u32,
    /// Why the daemon gave the session up, once the harness could not continue it.
    pub resume_failure: Option<String>,
    /// The board thread that asks the operator about the stall.
    pub thread: Option<String>,
    /// Whether the operator sent the issue back. The stall stays open and keeps agents off the open pull request of the
    /// issue.
    pub is_sent_back: bool,
}

impl StalledRun {
    /// Returns whether `terminal` is the one that the daemon stopped. A resumed session can get the same address back, and
    /// its terminal started after the stall.
    #[must_use]
    pub fn ran_in(&self, terminal: &TerminalInfo) -> bool {
        let stalled_at = self.session_stalls.last().map(|stall| stall.at);
        let started_later =
            terminal.activity.started_at_epoch_secs.zip(stalled_at).is_some_and(|(start, at)| start > at);
        terminal.address == self.run.terminal && !started_later
    }
}

/// How a stall ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StallOutcome {
    /// The session went on in a new terminal.
    Resumed,
    /// A new agent took the work over.
    Replaced,
    /// The operator sent the issue back.
    SentBack,
    /// The work no longer needed the agent.
    Withdrawn,
}

impl StallOutcome {
    /// Returns the outcome as the ledger stores it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Resumed => "resumed",
            Self::Replaced => "replaced",
            Self::SentBack => "sent_back",
            Self::Withdrawn => "withdrawn",
        }
    }
}

/// The issue or pull request a run works on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunWork {
    /// An issue in its display form, such as `#42` or `OPS-7`.
    Issue(String),
    PullRequest(u64),
}

/// An open pull request as one pass saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestObservation {
    pub number: u64,
    pub issue: Option<IssueId>,
    pub title: String,
    /// Unix epoch seconds, or `None` when the forge gave no time.
    pub opened_at: Option<u64>,
    pub head_sha: String,
    pub ci: String,
    /// The failed workflow and its run's URL.
    pub ci_run: Option<String>,
    pub review: Option<String>,
}

/// A pull request that closed since the last pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedObservation {
    pub number: u64,
    pub ending: PullRequestEnding,
    pub title: String,
    pub url: String,
    pub ended_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullRequestEnding {
    Merged,
    Closed,
}

/// Work that cannot start or go on yet, and one thing it waits for. A repository holds one per `work` and `condition`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitObservation {
    pub work: String,
    /// Stable name of what `work` waits for, such as `spec_with_aeon`.
    pub condition: String,
    pub waits_on: WaitsOn,
    pub reason: String,
    /// When the wait ends (Unix epoch seconds), where that time is known.
    pub until: Option<u64>,
}

/// An agent terminal that is gone, and when its process finished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishedTerminal {
    pub terminal: String,
    /// Unix epoch seconds.
    pub finished_at: u64,
}

/// The step one pass saw an issue at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepObservation {
    /// The issue in its display form, such as `#42` or `OPS-7`.
    pub issue: String,
    pub step: Step,
    /// Who the issue waits on first, or `None` when it has no condition.
    pub waits_on: Option<WaitsOn>,
}

/// A harness that reached its usage limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageLimitObservation {
    pub harness: String,
    /// When the harness said the limit resets (Unix epoch seconds), `None` when it did not say.
    pub resets_at: Option<u64>,
}

/// A pull request the ledger holds as open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordedPullRequest {
    pub number: u64,
    /// Epoch seconds at which its record last changed, when it was still open.
    pub recorded_at: u64,
}

/// Models that answered each agent, by agent name and model ID, mapped to the newest request time (Unix epoch seconds).
pub type ObservedModels = BTreeMap<String, BTreeMap<String, u64>>;

/// Stores the factory's state. Each method compares what the daemon saw with the stored rows, writes the difference
/// and its changes in one transaction, and returns the changes it committed.
pub trait StateStore {
    /// Records the live agents and the models that answered them. A terminal with no open run gets one, which keeps the
    /// first fingerprint and the first session observed of it. An open run whose terminal is missing ends at its time in
    /// `finished`. It ends at `at` when `finished` has no time for it, or one before the run started or after `at`.
    ///
    /// Each model in `models` for an open or newly started run is recorded once when its request time falls within the
    /// run (on or after `started_at`, and on or before `ended_at` for a run ending in this pass).
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure, after which nothing was written.
    fn observe_agents(
        &self,
        agents: &[AgentObservation],
        finished: &[FinishedTerminal],
        models: &ObservedModels,
        at: u64,
    ) -> Result<Vec<Change>>;

    /// Lists the terminals of the runs that have not ended.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn open_run_terminals(&self) -> Result<Vec<String>>;

    /// Records the step of each issue in `steps`, and one step change for each issue that is new or at another step
    /// than the last one stored. A change names who the issue waited on in the step it left. An issue that `steps`
    /// leaves out keeps its stored step.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure, after which nothing was written.
    fn observe_steps(&self, repo: &RepoId, steps: &[StepObservation], at: u64) -> Result<()>;

    /// Records `limit`. A harness keeps one row for each reset time, and one for each limit that names none.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn record_usage_limit(&self, limit: &UsageLimitObservation, at: u64) -> Result<()>;

    /// Records the run of an agent the daemon launched.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure, after which nothing was written.
    fn record_run_start(&self, agent: &AgentObservation, at: u64) -> Result<Change>;

    /// Ends the open run in `terminal` with `outcome`, returning `None` when it has no open run.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure, after which nothing was written.
    fn end_run(&self, terminal: &str, outcome: &str, at: u64) -> Result<Option<Change>>;

    /// Returns the session of the open run in `terminal`, or `None` while the run has none.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn run_session(&self, terminal: &str) -> Result<Option<AgentSession>>;

    /// Records that the open run in `terminal` stalled. A run keeps its first stall, and a terminal without an open run
    /// gets none.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn record_stall(&self, terminal: &str, stall: &StallRecord, at: u64) -> Result<()>;

    /// Lists the stalls that have not ended, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn open_stalls(&self) -> Result<Vec<StalledRun>>;

    /// Counts one more time that the session of stalled run `id` did not start working in time.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn record_resume_timeout(&self, id: u64) -> Result<()>;

    /// Records why the session of stalled run `id` cannot be resumed.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn record_resume_failure(&self, id: u64, reason: &str) -> Result<()>;

    /// Records that board thread `thread` asks the operator about stalled run `id`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn record_stall_question(&self, id: u64, thread: &str) -> Result<()>;

    /// Records that the operator sent the issue of stalled run `id` back, which leaves the stall open.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn record_sent_back(&self, id: u64) -> Result<()>;

    /// Ends the stall of run `id`, unless it already ended. A stall whose issue was sent back keeps that as its outcome.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn end_stall(&self, id: u64, outcome: StallOutcome, at: u64) -> Result<()>;

    /// Records the open and newly closed pull requests of `repo`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure, after which nothing was written.
    fn observe_pull_requests(
        &self,
        repo: &RepoId,
        open: &[PullRequestObservation],
        closed: &[ClosedObservation],
        at: u64,
    ) -> Result<Vec<Change>>;

    /// Records `issues` as the tracker of `repo` holds them, read from `source`. An issue it recorded before keeps one
    /// row.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure, after which nothing was written.
    fn observe_issues(&self, repo: &RepoId, source: &str, issues: &[TrackedIssue]) -> Result<()>;

    /// Returns the newest update time (Unix epoch seconds) among the recorded issues of `repo`, or `None` before the
    /// first one and when the last read had another `source`, whose times say nothing about this one.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn issues_read_until(&self, repo: &RepoId, source: &str) -> Result<Option<u64>>;

    /// Lists the pull requests of `repo` recorded as open, which includes any that ended while no daemon ran.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn recorded_open_pull_requests(&self, repo: &RepoId) -> Result<Vec<RecordedPullRequest>>;

    /// Replaces what waits in `repo`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure, after which nothing was written.
    fn observe_waits(&self, repo: &RepoId, waits: &[WaitObservation], at: u64) -> Result<Vec<Change>>;

    /// Lists what waited in `repo` when the daemon last looked.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn waits(&self, repo: &RepoId) -> Result<Vec<WaitObservation>>;

    /// Records that `call` failed with `error`. Only a new fault or a new error is a change.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure, after which nothing was written.
    fn record_fault(&self, repo: Option<&RepoId>, call: &str, error: &str, at: u64) -> Result<Option<Change>>;

    /// Clears every open fault last seen before `since`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure, after which nothing was written.
    fn clear_faults(&self, since: u64, at: u64) -> Result<Vec<Change>>;

    /// Returns the name of the agent whose last run was in `terminal`, such as `#42/ldthmrgp`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn agent_in(&self, terminal: &str) -> Result<Option<String>>;

    /// Records a change the daemon made that no other table holds.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn record_change(&self, entry: &ChangeEntry, at: u64) -> Result<Change>;

    /// Returns the changes after `id`, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure.
    fn changes_after(&self, id: u64) -> Result<Vec<Change>>;
}
