//! Structured events recorded to `daemon.log` as one timestamped line per event.

mod format;
mod structured;

pub use structured::{DaemonLog, StructuredDaemonLog, verb_and_tone};

#[cfg(test)]
mod tests;

use std::path::Path;

use crate::config::{MergeMethod, TriageOnFail};
use crate::daemon::WaitReason;
use crate::daemon::comment_handover::{CommentBatch, SkipReason};
use crate::daemon::conflict_handover::ConflictRepair;
use crate::daemon::effect::{PullRequestEvent, SpecReviewBypass};
use crate::daemon::merge_queue::BranchUpdateNotice;
use crate::daemon::roles::Role;
use crate::daemon::stall::{StallNotice, StallReport, UsageLimitPause};
use crate::daemon::world::{AgentStatusChange, LabelChange, PrCiChange, PrHeadMoved, PrOpened};
use crate::error::Error;
use crate::labels::Priority;
use crate::ports::MergeBasis;
use crate::ports::{
    AgentStage, FailedTriageRun, ForgeComment, HeldMessage, IssueId, IssueTransition, OpenPullRequest, RepoId,
    SpecReviewOutcome, Stage, StatusVerdict,
};
use crate::triage::IssueTriageOutcome;

#[derive(Debug)]
pub enum DaemonEvent<'a> {
    PassStarted {
        projects: &'a [RepoId],
    },
    PassFinished {
        tally: PassTally,
        took_secs: u64,
        next_pass_at: Option<u64>,
        /// Sentences naming what is queued and in flight once the pass ends.
        outlook: &'a [String],
    },
    PassFailed {
        took_secs: u64,
        next_pass_at: Option<u64>,
    },
    AgentLaunched {
        repo: &'a RepoId,
        issue_id: &'a IssueId,
        title: &'a str,
        priority: Priority,
        stage: AgentStage,
        agent: &'a AgentTerminal,
    },
    SpecHandedOver {
        repo: &'a RepoId,
        issue_id: &'a IssueId,
        closed: &'a [String],
        agent: &'a AgentTerminal,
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
    RepairLaunched {
        repo: &'a RepoId,
        pr_number: u64,
        failed_run_url: &'a str,
        agent: &'a AgentTerminal,
    },
    RepairMessaged {
        repo: &'a RepoId,
        pr_number: u64,
        terminal: &'a str,
        workflow_name: &'a str,
        failed_run_url: &'a str,
    },
    VerdictHandedOver {
        repo: &'a RepoId,
        pr_number: u64,
        terminal: &'a str,
        verdict: &'a StatusVerdict,
    },
    MessageHeld {
        repo: &'a RepoId,
        held: &'a HeldMessage,
    },
    AgentNudged {
        notice: &'a StallNotice,
    },
    AgentStopped {
        report: &'a StallReport,
    },
    AgentPausedAtUsageLimit {
        pause: &'a UsageLimitPause,
        /// When the harness's cooldown ends: the reset time, or the default cooldown when the screen shows none.
        cooldown_ends_at: u64,
    },
    TabNotNamed {
        agent: &'a AgentTerminal,
        reason: &'a str,
    },
    TabNamed {
        address: &'a str,
        name: &'a str,
    },
    /// The project's dependency graph changed, so the daemon wrote its drawing again.
    DependencyGraphRebuilt {
        repo: &'a RepoId,
        drawing: &'a Path,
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
    CommentsLaunched {
        batch: &'a CommentBatch,
        agent: &'a AgentTerminal,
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
    MergeDeferred {
        repo: &'a RepoId,
        pr_number: u64,
        head_sha: &'a str,
        step: QueueStep,
    },
    BranchUpdateMessaged {
        notice: &'a BranchUpdateNotice,
        terminal: &'a str,
    },
    ConflictMessaged {
        conflict: &'a ConflictRepair,
        terminal: &'a str,
    },
    ConflictLaunched {
        conflict: &'a ConflictRepair,
        agent: &'a AgentTerminal,
    },
    WorktreeRemoved {
        worktree: &'a Path,
        branch: &'a str,
        reason: CleanupReason,
        closed: &'a [ClosedTerminal],
    },
    WorktreeTeardownFailed {
        worktree: &'a Path,
        error: &'a Error,
    },
    TerminalCloseFailed {
        terminal: &'a ClosedTerminal,
        worktree: &'a Path,
        /// Terminals closed earlier in the same cleanup, which stay closed.
        closed: &'a [ClosedTerminal],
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
    IssueTriaged {
        repo: &'a RepoId,
        issue_id: &'a IssueId,
        outcome: &'a IssueTriageOutcome,
        on_fail: TriageOnFail,
    },
    IssueWaiting {
        repo: &'a RepoId,
        issue_id: &'a IssueId,
        title: &'a str,
        reason: &'a WaitReason,
    },
    /// A launch for work with no live agent, such as a CI repair or a spec hand-over, waits for a slot.
    LaunchWaiting {
        repo: &'a RepoId,
        work: &'a str,
        reason: &'a WaitReason,
    },
    ProjectPaused {
        repo: &'a RepoId,
        failed_run_url: &'a str,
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
    /// A reply or verdict on a board thread reached the agent that started the thread.
    BoardEventRelayed {
        agent: &'a str,
        thread: &'a str,
        about: &'a str,
    },
    /// A reply or verdict on a board thread could not reach the agent that started the thread.
    BoardEventUndelivered {
        agent: &'a str,
        thread: &'a str,
        about: &'a str,
        error: &'a Error,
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
    PrOpened {
        opened: &'a PrOpened,
    },
    PrHeadMoved {
        moved: &'a PrHeadMoved,
    },
    CiChanged {
        repo: &'a RepoId,
        change: &'a PrCiChange,
        /// The CI summary key of the same head in the previous pass; `None` when the head moved.
        previous: Option<&'a str>,
    },
    TriageChanged {
        repo: &'a RepoId,
        pr_number: u64,
        verdict: &'a StatusVerdict,
    },
    AgentStateChanged {
        change: &'a AgentStatusChange,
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
    AeonUnavailable {
        reason: &'a str,
    },
    /// The daemon stopped a Strata server that egregore started.
    StrataServerStopped {
        model: &'a str,
        reason: &'a str,
    },
    /// The daemon is stopping and leaves a Strata server that egregore started running.
    StrataServerLeftRunning {
        model: &'a str,
        reason: &'a str,
    },
    StrataServerStopFailed {
        model: &'a str,
        error: &'a str,
    },
    /// An agent is about to launch with the baseline alone because its role has no `[agents.<role>]` configuration.
    RoleWithoutContext {
        /// The project whose manifest lacks the table, or `None` for an aeon outside every project.
        repo: Option<&'a RepoId>,
        role: Role,
    },
    AeonWatchPrompted {
        address: &'a str,
        watch: u64,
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
    },
    SpecHandoverBypassedReview {
        repo: &'a RepoId,
        issue_id: &'a IssueId,
        bypass: SpecReviewBypass,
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
    /// A decision, approval, or spec review began waiting on the maintainer, as the daemon's interface saw it.
    AwaitingMaintainer {
        ask: MaintainerAsk,
        repo: &'a str,
        issue: &'a str,
        title: &'a str,
    },
    DecisionAnsweredFromChannel {
        id: u64,
        repo: &'a RepoId,
        issue_id: &'a IssueId,
        channel: &'a str,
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
    /// Daemon entered standby/paused mode and will not poll until resumed.
    DaemonPaused,
    /// Daemon resumed polling after being paused.
    DaemonResumed,
}

/// What waits on the maintainer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaintainerAsk {
    Decision,
    Approval,
    SpecReview,
}

impl MaintainerAsk {
    /// Returns the ask as a noun, as `spec review`.
    #[must_use]
    pub const fn noun(self) -> &'static str {
        match self {
            Self::Decision => "decision",
            Self::Approval => "approval",
            Self::SpecReview => "spec review",
        }
    }
}

/// Counts of what one pass did, closing the pass in the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PassTally {
    pub launched: usize,
    pub repaired: usize,
    pub cleaned: usize,
    pub paused: usize,
    pub rate_limited: usize,
    pub active: usize,
}

/// Terminal and harness settings of an agent the daemon launched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentTerminal {
    pub address: String,
    pub name: String,
    pub harness: String,
    pub model: String,
    pub effort: String,
    pub branch: String,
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
