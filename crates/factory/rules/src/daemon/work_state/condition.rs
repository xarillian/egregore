//! What an issue waits for, and who it waits on.

use std::fmt;
use std::path::PathBuf;

pub use egregore_contracts::work::WaitsOn;

use crate::daemon::Stage;
use crate::daemon::implementing_agent::is_errored;
use crate::daemon::roles::Role;
use crate::daemon::slots::{HoldReason, SkippedEntry};
use crate::daemon::world::WorldView;
use crate::fingerprint::Fingerprint;
use crate::ports::{AgentStage, AnswerFrom, ArchonWorktree, RepoId, TerminalInfo};

impl From<AnswerFrom> for WaitsOn {
    fn from(with: AnswerFrom) -> Self {
        match with {
            AnswerFrom::Aeon => Self::Aeon,
            AnswerFrom::Operator => Self::Operator,
        }
    }
}

/// The repair whose attempts ran out: on a pull request's head, or for `SendBack` on the whole pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Repair {
    Ci,
    Conflict,
    /// Answers a review triage that sends the change back.
    SendBack,
}

impl fmt::Display for Repair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Ci => "CI",
            Self::Conflict => "conflict",
            Self::SendBack => "review triage",
        })
    }
}

/// How long the operator keeps agents off a pull request whose agent stalled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeptUntil {
    /// Until its head changes or someone comments on it.
    PullRequestChange,
    /// Until the issue, which the operator sent back, is ready again.
    IssueReady,
}

/// One thing an issue waits for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Condition {
    /// Issue triage asked the operator on the board whether to start the issue.
    StartWithOperator {
        thread: String,
    },
    SpecWithOperator,
    Question {
        id: String,
        with: AnswerFrom,
    },
    FileRequest {
        id: String,
        title: String,
    },
    HeldByReviewTriage {
        reason: String,
    },
    /// The `Lints` status holds the change, or the lints could not judge it.
    HeldByLints {
        reason: String,
    },
    RepairAttemptsUsedUp {
        repair: Repair,
        attempts: u64,
    },
    WritingSpec,
    Implementing,
    FixingCi,
    AnsweringReview,
    /// A review of the change by another agent is due or runs, and the pull request opens after it.
    ReviewingChange,
    /// The review of the change cannot go on, and the daemon asks the operator in `thread` whether to skip it.
    ReviewWithOperator {
        thread: String,
    },
    /// The harness of the reviewer in `terminal` asks something that only a person can answer.
    ReviewerAwaitsOperator {
        terminal: String,
        asked: Option<String>,
    },
    SpecWithAeon,
    OpenBlockers(Vec<String>),
    DefaultBranchRed,
    ProjectFull {
        limit: usize,
    },
    NoFreeSlot {
        role: Role,
        skipped: Vec<SkippedEntry>,
    },
    /// Agents are at their shared memory limit, so none starts.
    AtMemoryLimit,
    Ci,
    ReviewTriage,
    Lints,
    CiRepairDelay {
        /// When the repair starts (Unix epoch seconds).
        starts_at: u64,
    },
    Merge,
    AgentErrored {
        terminal: String,
        with: AnswerFrom,
    },
    NoFingerprint,
    /// The pull request needs a repair, and its issue does not pass `[pickup]` or it has none.
    OutsideFilter,
    /// The pull request needs a repair, and its head is in another repository.
    FromFork,
    /// The pull request needs a repair, and the tracker did not say whether its issue passes `[pickup]`.
    FilterUnread,
    CheckedOutElsewhere {
        branch: String,
        path: PathBuf,
    },
    WorktreeCarriesOther {
        path: PathBuf,
        fingerprint: Fingerprint,
    },
    FingerprintLive {
        terminal: String,
    },
    /// Work is due on a branch whose archon may no longer change the project.
    BarredArchon {
        archon: String,
        repo: RepoId,
    },
    NoLiveAeon,
    NotReady {
        stage: Stage,
    },
    UntrustedReady {
        actor: String,
    },
    /// The issue has work for an agent, and no agent runs it.
    NoAgent {
        with: AnswerFrom,
    },
    AwaitsReapproval,
    MergeByHand,
    MergeBlocked,
    CiInconclusive {
        conclusion: String,
    },
    ResolvingConflict,
    StackedOn {
        base: String,
    },
    /// Work is due for a resting agent that has no slot to do it in.
    AgentWithoutSlot {
        terminal: String,
        reason: HoldReason,
    },
    /// The daemon asks the operator in `thread` what becomes of the work of an agent that kept stalling.
    StalledWithOperator {
        thread: String,
    },
    /// The operator kept a pull request whose agent stalled, or sent its issue back.
    LeftToOperator {
        until: KeptUntil,
    },
    /// Work is due that nothing else holds, and the daemon is not polling.
    PollingPaused,
    /// The operator started the issue. The start waits out its undo time until `until` (Unix epoch seconds), or it is due.
    Starting {
        until: Option<u64>,
    },
    /// The operator started the issue, and the daemon is not polling.
    StartsOnPlay,
    /// The operator added the issue to the queue, and can undo that until `until` (Unix epoch seconds).
    JustAdded {
        until: u64,
    },
    /// The operator paused the issue, so no agent works on it.
    PausedByOperator,
    /// The operator keeps the pull request from merging, or released it and can undo that until `until` (Unix epoch
    /// seconds).
    HeldByOperator {
        until: Option<u64>,
    },
    /// The operator approved the pull request, and can undo that until `until` (Unix epoch seconds). Without a time,
    /// egregore posts the review, or posted it since the last pass.
    Approving {
        until: Option<u64>,
    },
}

/// Returns who handles an agent that stopped or went missing: the aeon while one is live, else the operator.
fn aeon_or_operator(world: &WorldView<'_>) -> AnswerFrom {
    world.active_aeon().map_or(AnswerFrom::Operator, |_| AnswerFrom::Aeon)
}

impl Condition {
    /// Returns the wait on the agent in `terminal`, which stopped on an error.
    #[must_use]
    pub(crate) fn agent_errored(world: &WorldView<'_>, terminal: &TerminalInfo) -> Self {
        Self::AgentErrored { terminal: terminal.address.clone(), with: aeon_or_operator(world) }
    }

    /// Returns the wait on the archon that owns the branch of `owned` and may no longer work on it.
    #[must_use]
    pub(crate) fn barred_archon(owned: &ArchonWorktree) -> Self {
        Self::BarredArchon { archon: owned.archon.clone(), repo: owned.repo.clone() }
    }

    /// Returns what holds the work carrying `fingerprint` from a new agent: one of its live `carriers`, or an open stall.
    /// A carrier that stopped on an error comes first, since someone has to close it.
    #[must_use]
    pub(crate) fn fingerprint_held<'a>(
        world: &WorldView<'_>,
        fingerprint: &Fingerprint,
        carriers: impl IntoIterator<Item = &'a TerminalInfo>,
    ) -> Option<Self> {
        let Some(carrier) = carriers.into_iter().min_by_key(|terminal| !is_errored(terminal)) else {
            return world.stall_hold(fingerprint).map(|stall| stall.condition(world));
        };
        Some(if is_errored(carrier) {
            Self::agent_errored(world, carrier)
        } else {
            Self::FingerprintLive { terminal: carrier.address.clone() }
        })
    }

    /// Returns the wait of a claimed issue that no agent runs.
    #[must_use]
    pub(crate) fn no_agent(world: &WorldView<'_>) -> Self {
        Self::NoAgent { with: aeon_or_operator(world) }
    }

    /// Returns what an agent at `stage` does.
    #[must_use]
    pub(crate) const fn working_at(stage: AgentStage) -> Self {
        match stage {
            AgentStage::Spec => Self::WritingSpec,
            AgentStage::Implement => Self::Implementing,
            AgentStage::Review => Self::ReviewingChange,
            AgentStage::Repair => Self::FixingCi,
        }
    }

    /// Returns who has to act before the wait ends.
    #[must_use]
    pub fn waits_on(&self) -> WaitsOn {
        match self {
            Self::StartWithOperator { .. }
            | Self::SpecWithOperator
            | Self::FileRequest { .. }
            | Self::HeldByReviewTriage { .. }
            | Self::HeldByLints { .. }
            | Self::RepairAttemptsUsedUp { .. }
            | Self::NoFingerprint
            | Self::OutsideFilter
            | Self::FromFork
            | Self::CheckedOutElsewhere { .. }
            | Self::WorktreeCarriesOther { .. }
            | Self::BarredArchon { .. }
            | Self::NotReady { .. }
            | Self::UntrustedReady { .. }
            | Self::AwaitsReapproval
            | Self::MergeByHand
            | Self::MergeBlocked
            | Self::CiInconclusive { .. }
            | Self::StalledWithOperator { .. }
            | Self::ReviewWithOperator { .. }
            | Self::ReviewerAwaitsOperator { .. }
            | Self::LeftToOperator { .. }
            | Self::PollingPaused
            | Self::StartsOnPlay
            | Self::PausedByOperator
            | Self::HeldByOperator { until: None } => WaitsOn::Operator,
            Self::Question { with, .. } | Self::AgentErrored { with, .. } | Self::NoAgent { with } => (*with).into(),
            Self::WritingSpec
            | Self::Implementing
            | Self::FixingCi
            | Self::AnsweringReview
            | Self::ReviewingChange
            | Self::FingerprintLive { .. }
            | Self::ResolvingConflict => WaitsOn::Agent,
            Self::SpecWithAeon | Self::NoLiveAeon => WaitsOn::Aeon,
            Self::OpenBlockers(_)
            | Self::DefaultBranchRed
            | Self::ProjectFull { .. }
            | Self::NoFreeSlot { .. }
            | Self::AtMemoryLimit
            | Self::Ci
            | Self::ReviewTriage
            | Self::Lints
            | Self::CiRepairDelay { .. }
            | Self::Merge
            | Self::FilterUnread
            | Self::StackedOn { .. }
            | Self::AgentWithoutSlot { .. }
            | Self::Starting { .. }
            | Self::JustAdded { .. }
            | Self::Approving { .. }
            | Self::HeldByOperator { until: Some(_) } => WaitsOn::Egregore,
        }
    }

    /// Returns when the wait ends (Unix epoch seconds), or `None` when nothing says when.
    ///
    /// A full role pool ends no sooner than some agent finishes, so only a pool whose every entry cools down has a
    /// known end: the earliest of the cooldowns.
    #[must_use]
    pub fn until(&self) -> Option<u64> {
        match self {
            Self::CiRepairDelay { starts_at } => Some(*starts_at),
            Self::JustAdded { until } => Some(*until),
            Self::Starting { until } | Self::HeldByOperator { until } | Self::Approving { until } => *until,
            Self::NoFreeSlot { skipped, .. } => {
                let ends: Option<Vec<u64>> = skipped.iter().map(|entry| entry.reason.until()).collect();
                ends?.into_iter().min()
            }
            Self::AgentWithoutSlot { reason, .. } => reason.until(),
            Self::StartWithOperator { .. }
            | Self::SpecWithOperator
            | Self::Question { .. }
            | Self::FileRequest { .. }
            | Self::HeldByReviewTriage { .. }
            | Self::HeldByLints { .. }
            | Self::RepairAttemptsUsedUp { .. }
            | Self::WritingSpec
            | Self::Implementing
            | Self::FixingCi
            | Self::AnsweringReview
            | Self::ReviewingChange
            | Self::ReviewWithOperator { .. }
            | Self::ReviewerAwaitsOperator { .. }
            | Self::SpecWithAeon
            | Self::OpenBlockers(_)
            | Self::DefaultBranchRed
            | Self::ProjectFull { .. }
            | Self::AtMemoryLimit
            | Self::Ci
            | Self::ReviewTriage
            | Self::Lints
            | Self::Merge
            | Self::AgentErrored { .. }
            | Self::NoFingerprint
            | Self::OutsideFilter
            | Self::FromFork
            | Self::FilterUnread
            | Self::CheckedOutElsewhere { .. }
            | Self::WorktreeCarriesOther { .. }
            | Self::FingerprintLive { .. }
            | Self::BarredArchon { .. }
            | Self::NoLiveAeon
            | Self::NotReady { .. }
            | Self::UntrustedReady { .. }
            | Self::NoAgent { .. }
            | Self::AwaitsReapproval
            | Self::MergeByHand
            | Self::MergeBlocked
            | Self::CiInconclusive { .. }
            | Self::ResolvingConflict
            | Self::StackedOn { .. }
            | Self::StalledWithOperator { .. }
            | Self::LeftToOperator { .. }
            | Self::PollingPaused
            | Self::StartsOnPlay
            | Self::PausedByOperator => None,
        }
    }

    /// Returns the stable name the `waits` table keys the condition by.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::StartWithOperator { .. } => "start_with_operator",
            Self::SpecWithOperator => "spec_with_operator",
            Self::Question { .. } => "question",
            Self::FileRequest { .. } => "file_request",
            Self::HeldByReviewTriage { .. } => "held_by_review_triage",
            Self::HeldByLints { .. } => "held_by_lints",
            Self::RepairAttemptsUsedUp { .. } => "repair_attempts_used_up",
            Self::WritingSpec => "writing_spec",
            Self::Implementing => "implementing",
            Self::FixingCi => "fixing_ci",
            Self::AnsweringReview => "answering_review",
            Self::ReviewingChange => "reviewing_change",
            Self::ReviewWithOperator { .. } => "review_with_operator",
            Self::ReviewerAwaitsOperator { .. } => "reviewer_awaits_operator",
            Self::SpecWithAeon => "spec_with_aeon",
            Self::OpenBlockers(_) => "open_blockers",
            Self::DefaultBranchRed => "default_branch_red",
            Self::ProjectFull { .. } => "project_full",
            Self::NoFreeSlot { .. } => "no_free_slot",
            Self::AtMemoryLimit => "at_memory_limit",
            Self::Ci => "ci",
            Self::ReviewTriage => "review_triage",
            Self::Lints => "lints",
            Self::CiRepairDelay { .. } => "ci_repair_delay",
            Self::Merge => "merge",
            Self::AgentErrored { .. } => "agent_errored",
            Self::NoFingerprint => "no_fingerprint",
            Self::OutsideFilter => "outside_filter",
            Self::FromFork => "from_fork",
            Self::FilterUnread => "filter_unread",
            Self::CheckedOutElsewhere { .. } => "checked_out_elsewhere",
            Self::WorktreeCarriesOther { .. } => "worktree_carries_other",
            Self::FingerprintLive { .. } => "fingerprint_live",
            Self::BarredArchon { .. } => "barred_archon",
            Self::NoLiveAeon => "no_live_aeon",
            Self::NotReady { stage: Stage::UnderSpecified } => "under_specified",
            Self::NotReady { .. } => "not_ready",
            Self::UntrustedReady { .. } => "untrusted_ready",
            Self::NoAgent { .. } => "no_agent",
            Self::AwaitsReapproval => "awaits_reapproval",
            Self::MergeByHand => "merge_by_hand",
            Self::MergeBlocked => "merge_blocked",
            Self::CiInconclusive { .. } => "ci_inconclusive",
            Self::ResolvingConflict => "resolving_conflict",
            Self::StackedOn { .. } => "stacked_on",
            Self::AgentWithoutSlot { .. } => "agent_without_slot",
            Self::StalledWithOperator { .. } => "stalled_with_operator",
            Self::LeftToOperator { .. } => "left_to_operator",
            Self::PollingPaused => "polling_paused",
            Self::Starting { .. } => "starting",
            Self::StartsOnPlay => "starts_on_play",
            Self::JustAdded { .. } => "just_added",
            Self::PausedByOperator => "paused_by_operator",
            Self::HeldByOperator { .. } => "held_by_operator",
            Self::Approving { .. } => "approving",
        }
    }

    /// Returns whether the `waits` table keeps a row for the condition.
    ///
    /// The `runs` table already says what agents do, `pull_requests` holds CI and review triage, which every change
    /// passes through, and a message that waits for a slot has a row of its own. Starts, additions, and approvals are over
    /// within a pass or two of their undo time. Only reads of a daemon that is not
    /// polling see [`Condition::PollingPaused`], and they write no rows.
    #[must_use]
    pub fn is_recorded(&self) -> bool {
        match self {
            Self::Ci
            | Self::ReviewTriage
            | Self::Lints
            | Self::Merge
            | Self::AgentWithoutSlot { .. }
            | Self::PollingPaused
            | Self::Starting { .. }
            | Self::StartsOnPlay
            | Self::JustAdded { .. }
            | Self::Approving { .. } => false,
            Self::StartWithOperator { .. }
            | Self::SpecWithOperator
            | Self::Question { .. }
            | Self::FileRequest { .. }
            | Self::HeldByReviewTriage { .. }
            | Self::HeldByLints { .. }
            | Self::RepairAttemptsUsedUp { .. }
            | Self::WritingSpec
            | Self::Implementing
            | Self::FixingCi
            | Self::AnsweringReview
            | Self::ReviewingChange
            | Self::ReviewWithOperator { .. }
            | Self::ReviewerAwaitsOperator { .. }
            | Self::SpecWithAeon
            | Self::OpenBlockers(_)
            | Self::DefaultBranchRed
            | Self::ProjectFull { .. }
            | Self::NoFreeSlot { .. }
            | Self::AtMemoryLimit
            | Self::CiRepairDelay { .. }
            | Self::AgentErrored { .. }
            | Self::NoFingerprint
            | Self::OutsideFilter
            | Self::FromFork
            | Self::FilterUnread
            | Self::CheckedOutElsewhere { .. }
            | Self::WorktreeCarriesOther { .. }
            | Self::FingerprintLive { .. }
            | Self::BarredArchon { .. }
            | Self::NoLiveAeon
            | Self::NotReady { .. }
            | Self::UntrustedReady { .. }
            | Self::NoAgent { .. }
            | Self::AwaitsReapproval
            | Self::MergeByHand
            | Self::MergeBlocked
            | Self::CiInconclusive { .. }
            | Self::ResolvingConflict
            | Self::StackedOn { .. }
            | Self::StalledWithOperator { .. }
            | Self::LeftToOperator { .. }
            | Self::PausedByOperator
            | Self::HeldByOperator { .. } => self.waits_on() != WaitsOn::Agent,
        }
    }
}

impl fmt::Display for Condition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StartWithOperator { thread } => {
                write!(f, "issue triage asks the operator in {thread} whether to start it")
            }
            Self::SpecWithOperator => f.write_str("its spec waits for the operator's verdict"),
            Self::Question { id, .. } => write!(f, "question {id}"),
            Self::FileRequest { id, title } => write!(f, "file request {id}: {title}"),
            Self::HeldByReviewTriage { reason } if reason.is_empty() => f.write_str("review triage holds it"),
            Self::HeldByReviewTriage { reason } => write!(f, "review triage holds it: {reason}"),
            Self::HeldByLints { reason } => write!(f, "the lints hold it: {reason}"),
            Self::RepairAttemptsUsedUp { repair, attempts } => {
                write!(f, "its {repair} repair attempts are used up ({attempts})")
            }
            Self::WritingSpec => f.write_str("writing the spec"),
            Self::Implementing => f.write_str("implementing"),
            Self::FixingCi => f.write_str("fixing CI"),
            Self::AnsweringReview => f.write_str("answering review"),
            Self::ReviewingChange => f.write_str("another agent reviews its change"),
            Self::ReviewWithOperator { thread } => {
                write!(f, "egregore asks the operator in {thread} how the review of its change goes on")
            }
            Self::ReviewerAwaitsOperator { terminal, asked } => {
                write!(f, "the reviewer of its change waits for the operator in {terminal}")?;
                asked.as_ref().map_or(Ok(()), |asked| write!(f, ": {asked}"))
            }
            Self::SpecWithAeon => f.write_str("its spec waits for the aeon's review"),
            Self::OpenBlockers(blockers) => write!(f, "blocked by {}", blockers.join(", ")),
            Self::DefaultBranchRed => f.write_str("default branch CI is red"),
            Self::ProjectFull { limit } => write!(f, "project already runs its max_concurrent of {limit}"),
            Self::NoFreeSlot { role, skipped } => no_free_slot(f, role, skipped),
            Self::AtMemoryLimit => HoldReason::AtMemoryLimit.fmt(f),
            Self::Ci => f.write_str("CI"),
            Self::ReviewTriage => f.write_str("review triage"),
            Self::Lints => f.write_str("Lints"),
            Self::CiRepairDelay { .. } => f.write_str("the delay before a CI repair"),
            Self::Merge => f.write_str("the merge"),
            Self::AgentErrored { terminal, .. } => {
                write!(f, "agent {terminal} carries its fingerprint and stopped on an error. Close it to free the work")
            }
            Self::NoFingerprint => f.write_str("it has no fingerprint egregore knows, so no agent takes it over"),
            Self::OutsideFilter => f.write_str("it does not pass [pickup], so no agent repairs its pull request"),
            Self::FromFork => f.write_str("its pull request comes from a fork, so no agent repairs it"),
            Self::FilterUnread => f.write_str("the tracker did not say whether it passes [pickup]"),
            Self::CheckedOutElsewhere { branch, path } => {
                write!(
                    f,
                    "its branch {branch} is checked out in {}, which does not carry its fingerprint",
                    path.display()
                )
            }
            Self::WorktreeCarriesOther { path, fingerprint } => {
                write!(f, "its worktree {} carries fingerprint {fingerprint} of other work", path.display())
            }
            Self::FingerprintLive { terminal } => write!(f, "agent {terminal} already carries its fingerprint"),
            Self::BarredArchon { archon, repo } => {
                write!(f, "archon {archon} owns its branch, and `implement_in` of archon {archon} does not name {repo}")
            }
            Self::NoLiveAeon => f.write_str("its spec waits for an aeon to start and review it"),
            Self::NotReady { stage } => write!(f, "it is not ready for pickup at stage {}", stage.as_str()),
            Self::UntrustedReady { actor } => write!(f, "{actor} marked it ready, and only the maintainer may"),
            Self::NoAgent { .. } => f.write_str("no agent runs it"),
            Self::AwaitsReapproval => f.write_str("its updated head needs a fresh approval"),
            Self::MergeByHand => f.write_str("auto_merge is off, so it merges by hand"),
            Self::MergeBlocked => f.write_str("the forge blocks the merge"),
            Self::CiInconclusive { conclusion } => write!(f, "CI ended in {conclusion}"),
            Self::ResolvingConflict => f.write_str("resolving its conflict"),
            Self::StackedOn { base } => write!(f, "it is stacked on {base}"),
            Self::AgentWithoutSlot { terminal, reason } => write!(f, "agent {terminal} has no slot: {reason}"),
            Self::StalledWithOperator { thread } => {
                write!(f, "its agent kept stalling, and egregore asks the operator in {thread} how the work goes on")
            }
            Self::LeftToOperator { until: KeptUntil::PullRequestChange } => f.write_str(
                "its agent kept stalling, and the operator keeps it until its head changes or someone comments",
            ),
            Self::LeftToOperator { until: KeptUntil::IssueReady } => {
                f.write_str("its agent kept stalling, and the operator sent its issue back until it is ready again")
            }
            Self::PollingPaused => {
                f.write_str("the daemon is not polling, and egregore acts on it once the operator resumes")
            }
            Self::Starting { .. } => f.write_str("the operator started it, and egregore starts it next"),
            Self::StartsOnPlay => f.write_str("the operator started it, and it starts on Play"),
            Self::JustAdded { .. } => f.write_str("the operator added it to the queue"),
            Self::PausedByOperator => f.write_str("the operator paused it"),
            Self::HeldByOperator { until: None } => f.write_str("the operator holds its pull request for review"),
            Self::HeldByOperator { until: Some(_) } => {
                f.write_str("the operator released its pull request, and it merges once the undo time ends")
            }
            Self::Approving { .. } => {
                f.write_str("the operator approved its pull request, and egregore posts the review on the forge")
            }
        }
    }
}

fn no_free_slot(f: &mut fmt::Formatter<'_>, role: &Role, skipped: &[SkippedEntry]) -> fmt::Result {
    if skipped.is_empty() {
        return write!(f, "no free {role} slot, because its pool has no entries");
    }
    let skipped: Vec<String> = skipped.iter().map(ToString::to_string).collect();
    write!(f, "no free {role} slot: {}", skipped.join("; "))
}
