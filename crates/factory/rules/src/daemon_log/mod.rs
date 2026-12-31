//! Structured events recorded to `daemon.log` as one timestamped line per event.

mod change;
mod recorded;
mod structured;

pub use change::ChangeLine;
pub use recorded::{LedgerLog, Notice, Recorded, Wording};
pub use structured::{DaemonLog, StructuredDaemonLog};

#[cfg(test)]
mod tests;

use std::path::Path;

use crate::adversarial_review::ReviewId;
use crate::aeon_pause::AeonPause;
use crate::config::{MergeMethod, TriageOnFail};
use crate::daemon::comment_handover::{CommentBatch, SkipReason};
use crate::daemon::conflict_handover::ConflictRepair;
use crate::daemon::effect::{MessagePurpose, PullRequestEvent, SpecDenial};
use crate::daemon::mentions::MentionNotice;
use crate::daemon::merge_queue::BranchUpdateNotice;
use crate::daemon::reconciler::WaitingRepair;
use crate::daemon::roles::Role;
use crate::daemon::stall::{LabelledAgent, StallNotice, StallReport, UsageLimitPause};
use crate::daemon::world::LabelChange;
use crate::error::Error;
use crate::ports::Change;
use crate::ports::MergeBasis;
use crate::ports::{
    FailedTriageRun, ForgeComment, IssueId, IssueTransition, Letter, OpenPullRequest, RepoId, SpecReviewOutcome, Stage,
    StallOutcome, StatusVerdict,
};
use crate::triage::IssueTriageOutcome;

/// What the daemon does with a project's archons after it refuses their files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusedArchons {
    /// The archons from before the change run on.
    Kept,
    /// None runs, because the machine config no longer allows the ones from before the change either.
    Stopped,
    /// None runs, because the daemon never read a valid set, such as from a project that a reload adds.
    NotStarted,
}

#[derive(Debug)]
pub enum DaemonEvent<'a> {
    /// A change to the factory's state was committed to the ledger.
    Changed {
        change: &'a Change,
    },
    PassStarted {
        projects: &'a [RepoId],
    },
    PassFinished {
        took_secs: u64,
        next_pass_at: Option<u64>,
        /// Sentences naming what is queued and in flight once the pass ends.
        outlook: &'a [String],
    },
    PassFailed {
        took_secs: u64,
        next_pass_at: Option<u64>,
    },
    SpecSubmitted {
        repo: &'a RepoId,
        issue_id: &'a IssueId,
        episode: u64,
        commit: &'a str,
    },
    SpecBlocked {
        repo: &'a RepoId,
        issue_id: &'a IssueId,
        reason: &'a str,
    },
    IssueResolved {
        repo: &'a RepoId,
        issue_id: &'a IssueId,
        episode: u64,
    },
    RepairMessaged {
        repo: &'a RepoId,
        pr_number: u64,
        terminal: &'a str,
        workflow_name: &'a str,
        failed_run_url: &'a str,
    },
    /// Work on a pull request was queued for the archon that owns its branch.
    ArchonMailed {
        archon: &'a str,
        pr_number: u64,
        purpose: &'a MessagePurpose,
    },
    /// An archon's process was stopped because its sandbox does not mount paths the merge needs guarded.
    ArchonSandboxReplaced {
        conflict: &'a ConflictRepair,
        archon: &'a str,
        paths: &'a [String],
    },
    /// A CI repair waits out the project's repair delay.
    RepairWaiting {
        repair: &'a WaitingRepair,
    },
    VerdictHandedOver {
        repo: &'a RepoId,
        pr_number: u64,
        terminal: &'a str,
        verdict: &'a StatusVerdict,
    },
    /// An agent got a pull request that the operator sent back.
    SendBackHandedOver {
        repo: &'a RepoId,
        pr_number: u64,
        terminal: &'a str,
    },
    AgentNudged {
        notice: &'a StallNotice,
    },
    AgentStopped {
        report: &'a StallReport,
    },
    /// The harness did not continue the session of a stalled agent. A new agent takes the work over, or after a first
    /// timeout the next pass resumes the session once more.
    SessionNotResumed {
        agent: &'a LabelledAgent,
        reason: &'a str,
    },
    /// The daemon asked the operator on the board what becomes of a stalled agent's work.
    StallAsked {
        agent: &'a LabelledAgent,
        thread: &'a str,
    },
    /// The work of a stalled agent went on, or no longer needs the agent.
    StallEnded {
        agent: &'a LabelledAgent,
        outcome: StallOutcome,
    },
    /// A review of a change moved on, such as `asked the operator`.
    ReviewMoved {
        id: &'a ReviewId,
        event: &'a str,
        why: String,
    },
    /// The implementing agent heard how a review of its change ended.
    ReviewOutcomeMessaged {
        id: &'a ReviewId,
        terminal: &'a str,
    },
    /// The daemon or the operator's `daemon stop` asked a working agent to finish its step and end its turn.
    AgentAskedToStop {
        agent: &'a LabelledAgent,
    },
    /// An agent that was asked to stop was told to continue.
    AgentToldToContinue {
        agent: &'a LabelledAgent,
    },
    AgentPausedAtUsageLimit {
        pause: &'a UsageLimitPause,
        /// When the harness's cooldown ends: the reset time, or the default cooldown when the screen shows none.
        cooldown_ends_at: u64,
    },
    PullRequestBaseChanged {
        repo: &'a RepoId,
        pr_number: u64,
        underneath: u64,
        from: &'a str,
        to: &'a str,
    },
    StackedBaseMessaged {
        repo: &'a RepoId,
        pr_number: u64,
        underneath: u64,
        terminal: &'a str,
        /// Merge commit SHA of the pull request underneath, or `None` when it closed without merging.
        merged: Option<&'a str>,
    },
    CommentsMessaged {
        batch: &'a CommentBatch,
        terminal: &'a str,
    },
    CommentSkipped {
        repo: &'a RepoId,
        comment: &'a ForgeComment,
        reason: SkipReason,
    },
    PullRequestMerged {
        repo: &'a RepoId,
        pr_number: u64,
        head_sha: &'a str,
        method: MergeMethod,
        basis: MergeBasis,
        default_branch: &'a str,
    },
    BranchUpdated {
        repo: &'a RepoId,
        pr_number: u64,
        head_sha: &'a str,
        default_branch: &'a str,
        default_tip: &'a str,
    },
    BranchUpdateMessaged {
        notice: &'a BranchUpdateNotice,
        terminal: &'a str,
    },
    ConflictMessaged {
        conflict: &'a ConflictRepair,
        terminal: &'a str,
    },
    /// The default branch's guarded files were written into the worktree that is about to merge it.
    GuardedFilesBrought {
        conflict: &'a ConflictRepair,
        paths: &'a [String],
    },
    /// An agent was closed because its sandbox does not mount paths the merge needs guarded.
    SandboxReplaced {
        conflict: &'a ConflictRepair,
        terminal: &'a str,
        paths: &'a [String],
    },
    WorktreeRemoved {
        repo: &'a RepoId,
        branch: &'a str,
        reason: CleanupReason,
    },
    WorktreeTeardownFailed {
        worktree: &'a Path,
        error: &'a Error,
    },
    TerminalCloseFailed {
        terminal: &'a ClosedTerminal,
        error: &'a Error,
    },
    IssueClaimed {
        repo: &'a RepoId,
        issue_id: &'a IssueId,
        transition: &'a IssueTransition,
    },
    IssueReleased {
        repo: &'a RepoId,
        issue_id: &'a IssueId,
        removed: &'a [String],
    },
    IssueMoved {
        repo: &'a RepoId,
        issue_id: &'a IssueId,
        pr_number: u64,
        cause: PullRequestEvent,
        transition: &'a IssueTransition,
    },
    /// The daemon moved an issue that the operator added or started to the triage stage.
    IssueOffered {
        repo: &'a RepoId,
        issue_id: &'a IssueId,
        transition: &'a IssueTransition,
    },
    IssueTriaged {
        repo: &'a RepoId,
        issue_id: &'a IssueId,
        outcome: &'a IssueTriageOutcome,
        on_fail: TriageOnFail,
    },
    /// The daemon judged a pull request head and stored the verdict.
    ReviewJudged {
        repo: &'a RepoId,
        pr_number: u64,
        verdict: &'a StatusVerdict,
    },
    ProjectPaused {
        repo: &'a RepoId,
        failed_run_url: &'a str,
    },
    LintHoldPosted {
        repo: &'a RepoId,
        pr_number: u64,
        description: &'a str,
    },
    MentionNoticePosted {
        notice: &'a MentionNotice,
    },
    IssueSkipped {
        repo: &'a RepoId,
        issue_id: &'a IssueId,
        marked_ready_by: &'a str,
    },
    IssueStageReverted {
        repo: &'a RepoId,
        issue_id: &'a IssueId,
        actor: &'a str,
        target: Stage,
    },
    ReapprovalNotified {
        repo: &'a RepoId,
        pr_number: u64,
        new_head_sha: &'a str,
    },
    HarnessRateLimited {
        harness: &'a str,
        cooldown_ends_at: u64,
        reason: &'a str,
    },
    /// An agent heard news from the board: a servitor of `repo`, or the aeon when `repo` is `None`.
    LetterDelivered {
        repo: Option<&'a RepoId>,
        terminal: &'a str,
        letter: &'a Letter,
    },
    /// A reply or an answer the daemon held is not on the board, and nothing adds it unless the operator sends it again.
    AnswerNotApplied {
        thread: &'a str,
        reason: &'a str,
    },
    CallFailed {
        repo: Option<&'a RepoId>,
        call: &'a str,
        error: &'a Error,
    },
    ReconcilerSkipped {
        reconciler: &'a str,
        repo: Option<&'a RepoId>,
        call: &'a str,
        error: &'a Error,
    },
    SourceFailed {
        repo: &'a RepoId,
        call: &'a str,
        error: &'a str,
    },
    LabelChanged {
        repo: &'a RepoId,
        change: &'a LabelChange,
    },
    IssueUnlisted {
        repo: &'a RepoId,
        /// The issue's display form, such as `#12` or `OPS-7`.
        issue: &'a str,
    },
    TriageRunFailed {
        repo: &'a RepoId,
        run: &'a FailedTriageRun,
        pr: &'a OpenPullRequest,
        /// First error line of the run's log, when the forge provides one.
        error: Option<&'a str>,
        /// `Review triage` status already on the head the run judged.
        verdict: Option<&'a StatusVerdict>,
    },
    TriageRunsUnsupported {
        repo: &'a RepoId,
    },
    AeonLaunched {
        address: &'a str,
        harness: &'a str,
        model: &'a str,
        effort: &'a str,
    },
    AeonModelRateLimited {
        harness: &'a str,
        model: &'a str,
        cooldown_ends_at: u64,
        reason: &'a str,
    },
    AeonPausedAtUsageLimit {
        pause: &'a AeonPause,
        /// When the aeon's harness can start agents again: the reset time, or the default cooldown without one.
        cooldown_ends_at: u64,
    },
    /// The operator ended the cooldowns of a harness and its models.
    CooldownEnded {
        harness: &'a str,
    },
    AeonUnavailable {
        reason: &'a str,
    },
    /// An agent is about to launch with the baseline alone because its role has no `[agents.<role>]` configuration.
    RoleWithoutContext {
        /// The project whose manifest lacks the table, or `None` for an aeon outside every project.
        repo: Option<&'a RepoId>,
        role: &'a Role,
    },
    SpecReviewRequested {
        repo: &'a RepoId,
        issue_id: &'a IssueId,
        episode: u64,
        terminal: &'a str,
    },
    SpecReviewed {
        repo: &'a RepoId,
        issue_id: &'a IssueId,
        episode: u64,
        outcome: SpecReviewOutcome,
        /// Why a denied spec was denied.
        reason: Option<&'a str>,
    },
    /// A spec went on the board for the operator to approve, from the daemon or after the aeon approved it.
    SpecSentToOperator {
        repo: &'a RepoId,
        issue_id: &'a IssueId,
    },
    SpecDenialMessaged {
        denial: &'a SpecDenial,
        terminal: &'a str,
    },
    /// A startup step of the daemon's interface finished, saying what it found.
    StartupStep {
        step: &'a str,
        outcome: &'a str,
    },
    /// Startup found something the maintainer should know, and went on.
    StartupWarning {
        warning: &'a str,
    },
    /// Herdr reported a terminal in a state egregore does not know, which counts as not busy. The daemon logs it once
    /// per state and terminal, so an orchestrator can file an issue to teach egregore the state.
    UnknownAgentState {
        address: &'a str,
        state: &'a str,
    },
    /// A project's manifest changed between passes, and the daemon now runs the project by it.
    ManifestReloaded {
        repo: &'a RepoId,
        manifest: &'a Path,
    },
    /// A project's manifest changed to one the daemon cannot run, so it keeps running the project by the last valid one.
    ManifestRefused {
        repo: &'a RepoId,
        manifest: &'a Path,
        error: &'a Error,
    },
    /// A changed manifest is in force, but something it turns on cannot work.
    ManifestWarning {
        repo: &'a RepoId,
        warning: &'a str,
    },
    /// The machine config changed between passes, and the daemon now runs by it.
    MachineConfigReloaded {
        config: &'a Path,
    },
    /// A changed machine config is in force, but something it turns on cannot work.
    MachineConfigWarning {
        warning: &'a str,
    },
    /// The machine config changed to one that does not load or cannot be put in force, so the daemon keeps running by
    /// the last valid one.
    MachineConfigRefused {
        config: &'a Path,
        error: &'a Error,
    },
    /// A key changed between passes, and the daemon now uses it.
    KeysReloaded,
    /// The keys changed to ones that cannot be read or do not connect every project, so the daemon keeps running by the
    /// earlier ones.
    KeysRefused {
        error: &'a Error,
    },
    /// No pass runs over a project until a key it needs arrives.
    ProjectWaits {
        /// The project and the key, as [`Self::StartupWarning`] says them at startup.
        warning: &'a str,
    },
    /// The key that a project waited for arrived.
    ProjectConnected {
        repo: &'a RepoId,
    },
    /// The archon files of a project changed between passes, and the daemon now runs the archons they define.
    ProjectArchonsReloaded {
        repo: &'a str,
        folder: &'a Path,
    },
    /// The archon files of a project do not load, or ask for more than the machine config approves.
    ProjectArchonsRefused {
        repo: &'a str,
        error: &'a Error,
        archons: RefusedArchons,
    },
    /// Daemon entered standby/paused mode and will not poll until resumed.
    DaemonPaused,
    /// The operator set the daemon to Stop: it does not poll, and asks working agents to stop.
    DaemonSetToStop,
    /// Daemon resumed polling after being paused or stopped.
    DaemonResumed,
    /// Every harness with slots is cooling down, so the daemon runs no pass until one can start an agent.
    PollingStopped {
        until: u64,
    },
    /// Daemon polls again after [`DaemonEvent::PollingStopped`].
    PollingRestarted,
}

/// Forge write of the merge queue that a moved branch put off to a later pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueStep {
    Merge,
    BranchUpdate,
}

/// Why the daemon removed a worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupReason {
    PullRequestMerged,
    PullRequestClosed,
    IssueResolved,
}

/// An agent terminal that worktree cleanup closes, as the world view showed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedTerminal {
    pub address: String,
    /// The servitor sigil, when the terminal has a name.
    pub sigil: Option<String>,
    /// The agent stage label, when the terminal carries one.
    pub stage: Option<String>,
}

impl QueueStep {
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::BranchUpdate => "branch update",
        }
    }
}

impl CleanupReason {
    /// Returns the outcome of a run that this cleanup ends.
    #[must_use]
    pub const fn outcome(self) -> &'static str {
        match self {
            Self::PullRequestMerged => "merged",
            Self::PullRequestClosed => "closed",
            Self::IssueResolved => "already solved",
        }
    }
}
