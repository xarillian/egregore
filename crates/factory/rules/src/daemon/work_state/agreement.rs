//! Checks that [`state_of`] allows every action a reconciler plans for an issue, over generated one-project worlds.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use egregore_contracts::is_busy_status;
use egregore_contracts::issue_control::{IssueChangeState, IssueTriageGate, SlotGate};
use proptest::prelude::*;
use proptest::sample::select;

use super::{Condition, PullRequestHold, Repair, Step, WaitsOn, WorkState, pull_requests_held_for_operator, state_of};
use crate::adversarial_review::{
    AgentModel, ChangeReview, ClaimedChange, ReviewCase, ReviewId, ReviewQuestion, ReviewState,
};
use crate::aeon::{AEON_ROLE_LABEL, AEON_ROLE_VALUE, AEON_TERMINAL_NAME};
use crate::config::{
    AdversarialReviewConfig, AutoMergeMode, CiConfig, ForgeKind, ReviewRuns, SpecApproval, TrackerKind,
};
use crate::daemon::effect::{Effect, LaunchIntent, MessagePurpose};
use crate::daemon::implementing_agent::ImplementingAgent;
use crate::daemon::merge_queue::MergeQueue;
use crate::daemon::operator_send_back::{operator_sent_back, send_back_refusal};
use crate::daemon::reconciler::{DEFAULT_RECONCILERS, Reconciler};
use crate::daemon::world::testing::{ci_verdict, empty_project, queued_issue};
use crate::daemon::world::{
    FINGERPRINT_LABEL, HARNESS_LABEL, HeadReview, HoldRelease, ISSUE_LABEL, LedgerSnapshot, LintRequirement,
    MergeState, Observed, PassOverlay, ProjectWorld, REPO_LABEL, STAGE_LABEL, SourceFailure, SubmittedSpec,
    WorktreeState, WorldDiff, WorldSnapshot, WorldView,
};
use crate::daemon::{CiRepairCandidate, DaemonConfig, QueuedIssue, RepairCause, Stage};
use crate::fingerprint::{Fingerprint, with_marker};
use crate::labels::Priority;
use crate::ports::{
    AgentObservation, AgentSession, AgentStage, AnswerFrom, Approval, ArchonWorktree, AskedQuestion, Checkout,
    ChosenIssue, CiFailure, CommentKind, CommentTarget, CommitStatus, DaemonPollingState, ForgeComment, HeadCi,
    IssueAction, IssueChange, IssueChoice, IssueId, Mergeability, OpenIssueQuestion, OpenPullRequest, OpenRequest,
    PullRequestAction, PullRequestBranchState, PullRequestChange, PullRequestChangeState, PullRequestOrigin,
    QueueChoice, RepoId, RequestKind, ReviewAnswer, RunWork, SessionStall, ShownPullRequest, SpecReview, SpecRuling,
    SpecVerdict, StallAnswer, StallRecord, StalledRun, StartChoice, StopRequest, TerminalActivity, TerminalInfo,
};
use crate::triage::review_rules::is_sent_back;

const NOW: u64 = 10_000;
/// Added to an issue's number to number its pull request.
const PULL_REQUEST: u64 = 100;
/// A failed verdict that sends the change back to its agent.
const SENT_BACK: &str = "sent back";

/// What a reconciler plans to do about an issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Action {
    Claim,
    HandOver,
    ReturnDenied,
    AskReview,
    PutLintHoldOnBoard,
    RepairCi,
    AnswerSendBack,
    /// Hands an agent the pull request that the operator sent back.
    AnswerOperator,
    ResolveConflict,
    Merge,
    DispatchTriage,
    JudgeReview,
    RevertReady,
    AnswerComments,
    /// Resumes the session of a stalled agent, or starts a new agent in its place.
    GoOnAfterStall,
    StartReviewer,
    /// Tells the implementing agent how a review ended, or starts a new one that goes on after it.
    TellReviewOutcome,
}

impl Action {
    fn of_repair(candidate: &CiRepairCandidate) -> Self {
        match candidate.cause {
            RepairCause::Check(_) => Self::RepairCi,
            RepairCause::SentBack(_) => Self::AnswerSendBack,
            RepairCause::SentBackByOperator(_) => Self::AnswerOperator,
        }
    }

    fn is_allowed_by(self, state: &WorkState) -> bool {
        let holds = |condition: &Condition| state.conditions.contains(condition);
        // An open question or file request shows beside whatever else the issue waits for, and holds no launch.
        // A start shows until its claim, and holds nothing.
        let mut held = state.conditions.iter().filter(|condition| {
            !matches!(
                condition,
                Condition::Question { .. } | Condition::FileRequest { .. } | Condition::Starting { .. }
            )
        });
        // An issue is at implementation while its agent changes the pull request that the operator sent back.
        let is_sent_back = state.step == Step::Implementation && state.pull_request.is_some();
        let has_pull_request = state.step == Step::PullRequest || is_sent_back;
        match self {
            Self::Claim => state.step == Step::Queued && held.next().is_none(),
            Self::HandOver => match state.step {
                Step::SpecReview => held.next().is_none(),
                Step::Implementation if !is_sent_back => false,
                // The pull request can have `AgentErrored` or `NoFingerprint` of its own while the hand-over goes ahead.
                Step::PullRequest | Step::Implementation => !held.any(|condition| {
                    matches!(
                        condition,
                        Condition::SpecWithAeon
                            | Condition::SpecWithOperator
                            | Condition::NoLiveAeon
                            | Condition::WritingSpec
                            | Condition::FingerprintLive { .. }
                            | Condition::NoFreeSlot { .. }
                    )
                }),
                Step::Queued | Step::Spec | Step::Merged => false,
            },
            Self::ReturnDenied => match state.step {
                Step::Spec => held.all(|condition| condition.waits_on() != WaitsOn::Operator),
                Step::Implementation if !is_sent_back => false,
                Step::PullRequest | Step::Implementation => {
                    !held.any(|condition| matches!(condition, Condition::FingerprintLive { .. }))
                }
                Step::Queued | Step::SpecReview | Step::Merged => false,
            },
            Self::AskReview => {
                (state.step == Step::SpecReview || has_pull_request)
                    && (holds(&Condition::SpecWithAeon)
                        || holds(&Condition::SpecWithOperator)
                        // The agent that a pause keeps from its next turn hides who rules on its spec.
                        || holds(&Condition::PausedByOperator))
            }
            Self::PutLintHoldOnBoard => {
                has_pull_request && held.any(|condition| matches!(condition, Condition::HeldByLints { .. }))
            }
            Self::RepairCi => {
                has_pull_request
                    && holds(&Condition::FixingCi)
                    && !held.any(|condition| {
                        matches!(
                            condition,
                            Condition::Ci
                                | Condition::CiRepairDelay { .. }
                                | Condition::RepairAttemptsUsedUp { repair: Repair::Ci, .. }
                        )
                    })
            }
            Self::AnswerSendBack => {
                state.step == Step::PullRequest
                    && holds(&Condition::AnsweringReview)
                    && !held.any(|condition| {
                        matches!(
                            condition,
                            Condition::HeldByReviewTriage { .. }
                                | Condition::RepairAttemptsUsedUp { repair: Repair::SendBack, .. }
                        )
                    })
            }
            Self::AnswerOperator => {
                is_sent_back
                    && holds(&Condition::Implementing)
                    && !held.any(|condition| {
                        matches!(condition, Condition::HeldByReviewTriage { .. } | Condition::AwaitsReapproval)
                    })
            }
            Self::ResolveConflict => has_pull_request && holds(&Condition::ResolvingConflict),
            Self::Merge => has_pull_request && holds(&Condition::Merge),
            Self::DispatchTriage => has_pull_request && !holds(&Condition::Ci),
            Self::JudgeReview => {
                has_pull_request && !held.any(|condition| matches!(condition, Condition::HeldByReviewTriage { .. }))
            }
            // Reverting the marker on an issue whose pull request is open changes no step.
            Self::RevertReady => {
                has_pull_request
                    || (state.step == Step::Queued
                        && held.any(|condition| matches!(condition, Condition::UntrustedReady { .. })))
            }
            Self::AnswerComments => state.step != Step::SpecReview,
            Self::GoOnAfterStall => !held.any(|condition| {
                matches!(
                    condition,
                    Condition::StalledWithOperator { .. }
                        | Condition::LeftToOperator { .. }
                        | Condition::NoAgent { .. }
                )
            }),
            Self::StartReviewer => {
                matches!(state.step, Step::Implementation | Step::PullRequest) && holds(&Condition::ReviewingChange)
            }
            // The conditions of a pull request from another branch say nothing about the change in review.
            Self::TellReviewOutcome => {
                state.step == Step::PullRequest
                    || (state.step == Step::Implementation
                        && !held.any(|condition| {
                            matches!(
                                condition,
                                Condition::ReviewingChange
                                    | Condition::ReviewWithOperator { .. }
                                    | Condition::ReviewerAwaitsOperator { .. }
                                    | Condition::StalledWithOperator { .. }
                                    | Condition::FingerprintLive { .. }
                                    | Condition::NoFreeSlot { .. }
                            )
                        }))
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Spec {
    Absent,
    Unwritten,
    WithAeon,
    WithOperator,
    Approved,
    Denied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Agent {
    Absent,
    Spec(&'static str),
    Implement(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ci {
    Unfinished,
    Passed,
    Failed,
    Superseded,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Threads {
    Resolved,
    Unresolved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Base {
    Default,
    Stacked,
}

/// Whether the head already contains the default branch tip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tip {
    Contained,
    Behind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Attempts {
    Left,
    /// An agent already took over the current head once.
    HeadTaken,
    UsedUp,
}

/// The `Lints` status on the head.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lints {
    Unposted,
    Passed,
    Failed,
    Held,
}

impl Lints {
    fn status(self) -> Option<CommitStatus> {
        let (state, description) = match self {
            Self::Unposted => return None,
            Self::Passed => ("success", "Lints pass"),
            Self::Failed => ("failure", "Lints failed: comments"),
            Self::Held => ("pending", "Held for the operator: comments"),
        };
        let verdict = ci_verdict(state, description);
        Some(CommitStatus { verdict, target_url: "https://ci.example/2".to_owned(), created_at_epoch_secs: 100 })
    }
}

/// The fingerprint marker in the pull request's body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Body {
    Own,
    Missing,
    Unknown,
}

/// Whether the issue passes `[pickup]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pickup {
    Passes,
    Fails,
}

/// Whether the tracker said which issues pass `[pickup]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FilterQuery {
    Answered,
    Failed,
}

#[derive(Debug, Clone, Copy)]
struct Pull {
    ci: Ci,
    failed_at: u64,
    /// When the failures in a row began, when the pass read it.
    failing_since: Option<u64>,
    /// The state of the `Review triage` status, or [`SENT_BACK`].
    verdict: Option<&'static str>,
    approval: Approval,
    threads: Threads,
    mergeable: Mergeability,
    base: Base,
    tip: Tip,
    attempts: Attempts,
    lints: Lints,
    /// How the maintainer released the head, which only a project that runs review triage in the daemon observes.
    release: Option<HoldRelease>,
    body: Body,
    origin: PullRequestOrigin,
    operator: Option<OperatorChange>,
}

/// The version that a change of a pull request is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Head {
    Current,
    Earlier,
}

/// Whether an agent got the change of the operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HandOver {
    Due,
    Taken,
}

/// The operator's last change of a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OperatorChange {
    action: PullRequestAction,
    /// When the daemon applied it, or `None` while it waits.
    applied_at: Option<u64>,
    head: Head,
    hand_over: HandOver,
}

impl OperatorChange {
    fn of_issue(self, number: u64) -> PullRequestChange {
        let head = if self.head == Head::Current { "sha" } else { "old" };
        PullRequestChange {
            id: number,
            pull_request: ShownPullRequest {
                repo: repo(),
                number: PULL_REQUEST + number,
                head_sha: format!("{head}-{number}"),
                issue: None,
            },
            action: self.action,
            undo_until_ms: (NOW + 5) * 1_000,
            undo_ms: 10_000,
            applied_at: self.applied_at,
            state: match self.applied_at {
                Some(_) => PullRequestChangeState::Applied,
                None => PullRequestChangeState::Waiting,
            },
        }
    }
}

impl Default for Pull {
    fn default() -> Self {
        Self {
            ci: Ci::Passed,
            failed_at: 100,
            failing_since: None,
            verdict: Some("success"),
            approval: Approval::None,
            threads: Threads::Resolved,
            mergeable: Mergeability::Clean,
            base: Base::Default,
            tip: Tip::Contained,
            attempts: Attempts::Left,
            lints: Lints::Passed,
            release: None,
            body: Body::Own,
            origin: PullRequestOrigin::SameRepository,
            operator: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Marker {
    Maintainer,
    Stranger,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Worktree {
    Factory,
    Foreign,
    Gone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stored {
    Fingerprint,
    Nothing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Waiting {
    Nothing,
    Comment,
    Question,
    Blocker,
}

/// Whether the agent of an issue was asked to stop and has not been told to continue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    NotAsked,
    Asked,
}

/// How far the follow-up of an agent's stall got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FollowUp {
    Resumable,
    NotResumed,
    AtLimit,
    Asked,
    StartAgent,
    /// The operator answered at this time that no agent goes on.
    HandBack(u64),
    /// The daemon sent the issue back after that answer.
    SentBack,
}

/// An open stall of an agent at `stage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OpenStall {
    stage: AgentStage,
    follow_up: FollowUp,
}

impl OpenStall {
    fn of_issue(self, number: u64) -> StalledRun {
        let session = AgentSession {
            harness: "claude".to_owned(),
            session_id: format!("session-{number}"),
            transcript: PathBuf::from("/transcripts/session.jsonl"),
        };
        let stall = SessionStall { at: 300, reason: "idle 31m".to_owned() };
        let stalls = if self.follow_up == FollowUp::AtLimit { 2 } else { 1 };
        StalledRun {
            id: number,
            run: AgentObservation {
                repo: repo(),
                work: match self.stage {
                    AgentStage::Repair => RunWork::PullRequest(PULL_REQUEST + number),
                    AgentStage::Spec | AgentStage::Implement | AgentStage::Review => {
                        RunWork::Issue(format!("#{number}"))
                    }
                },
                stage: self.stage,
                agent: format!("issue-{number}"),
                terminal: format!("stalled-{number}"),
                harness: "claude".to_owned(),
                model: None,
                effort: None,
                worktree: worktree_path(number).display().to_string(),
                branch: None,
                state: "idle".to_owned(),
                status_message: None,
                fingerprint: Some(fingerprint(number)),
                session: Some(session),
            },
            stall: StallRecord {
                reason: stall.reason.clone(),
                next_step: String::new(),
                report: String::new(),
                last_message: None,
                head_sha: Some(format!("sha-{number}")),
            },
            session_stalls: vec![stall; stalls],
            unanswered_replacements: 1,
            resume_timeouts: 0,
            resume_failure: (self.follow_up == FollowUp::NotResumed).then(|| "it never worked".to_owned()),
            thread: self.answer().map(|_| format!("thr-stall-{number}")),
            is_sent_back: self.follow_up == FollowUp::SentBack,
        }
    }

    /// Returns where the question about the stall stands, once the operator was asked.
    fn answer(self) -> Option<StallAnswer> {
        match self.follow_up {
            FollowUp::Resumable | FollowUp::NotResumed | FollowUp::AtLimit => None,
            FollowUp::Asked => Some(StallAnswer::Unanswered),
            FollowUp::StartAgent => Some(StallAnswer::StartAgent { note: String::new() }),
            FollowUp::HandBack(at) => Some(StallAnswer::HandBack { note: String::new(), at }),
            FollowUp::SentBack => Some(StallAnswer::HandBack { note: String::new(), at: 400 }),
        }
    }
}

/// A review of the change for an issue, which the implementing agent has not heard the end of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Review {
    state: ReviewState,
    /// The status of the reviewer's terminal, or `None` when it is gone.
    reviewer: Option<&'static str>,
    /// The harness of the implementing agent. Only the reviewer of `antigravity` has slots.
    author: &'static str,
    failed_starts: u32,
    question: Option<(ReviewCase, ReviewAnswer)>,
    /// How often the issue was claimed. The review belongs to the first claim.
    claims: u64,
}

impl Review {
    const REQUESTED: Self = Self {
        state: ReviewState::Requested,
        reviewer: None,
        author: "antigravity",
        failed_starts: 0,
        question: None,
        claims: 1,
    };

    fn of_issue(self, number: u64, issue: &IssueId, branch: String) -> ChangeReview {
        let has_started = !matches!(self.state, ReviewState::Requested | ReviewState::Skipped);
        ChangeReview {
            id: ReviewId { change: ClaimedChange { repo: repo(), issue: issue.clone(), episode: 0 }, number: 1 },
            branch,
            commit: format!("sha-{number}"),
            author: AgentModel { harness: self.author.to_owned(), model: None },
            reviewer: has_started.then(|| AgentModel { harness: "claude".to_owned(), model: None }),
            terminal: has_started.then(|| format!("r{number}")),
            state: self.state,
            failed_starts: self.failed_starts,
            question: self.question.map(|(case, _)| ReviewQuestion { thread: format!("thr-review-{number}"), case }),
            answered_case: None,
            delivered_at: None,
            closed_at: None,
            findings: Vec::new(),
        }
    }

    fn terminal(self, number: u64) -> Option<TerminalInfo> {
        Some(TerminalInfo {
            address: format!("r{number}"),
            name: Some(format!("issue-{number}-review-1")),
            cwd: PathBuf::from(format!("/reviews/{number}")),
            status_state: self.reviewer?.to_owned(),
            labels: BTreeMap::from([
                (HARNESS_LABEL.to_owned(), "claude".to_owned()),
                (REPO_LABEL.to_owned(), repo().to_string()),
                (ISSUE_LABEL.to_owned(), format!("#{number}")),
                (STAGE_LABEL.to_owned(), "review".to_owned()),
            ]),
            activity: TerminalActivity::default(),
        })
    }
}

/// The change of an issue whose undo time still runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenChange {
    None,
    JustAdded,
    Releasing,
    Starting(StartChoice),
}

/// What the operator chose about an issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Chosen {
    choice: IssueChoice,
    change: OpenChange,
}

impl Chosen {
    const NOTHING: Self = Self {
        choice: IssueChoice {
            queue: None,
            paused_at: None,
            held_at: None,
            start: None,
            handover_slots: SlotGate::Respected,
        },
        change: OpenChange::None,
    };

    fn of(self, issue: &IssueId) -> ChosenIssue {
        let (action, state) = match self.change {
            OpenChange::None => return ChosenIssue { choice: self.choice, change: None },
            OpenChange::JustAdded => (IssueAction::AddToQueue, IssueChangeState::Applied),
            OpenChange::Releasing => (IssueAction::Release, IssueChangeState::Applied),
            OpenChange::Starting(start) => (IssueAction::Start(start), IssueChangeState::Waiting),
        };
        let change = IssueChange {
            id: 1,
            repo: repo(),
            issue: issue.clone(),
            action,
            before: IssueChoice::default(),
            undo_until_ms: (NOW + 5) * 1_000,
            undo_ms: 10_000,
            state,
        };
        ChosenIssue { choice: self.choice, change: Some(change) }
    }

    fn keeps_from_merging(self) -> bool {
        self.choice.held_at.is_some() || self.change == OpenChange::Releasing
    }
}

/// Whether the tracker has an added issue at a stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Staged {
    Yes,
    No,
}

#[derive(Debug, Clone, Copy)]
struct Case {
    stage: Stage,
    marker: Marker,
    spec: Spec,
    agent: Agent,
    worktree: Worktree,
    stored: Stored,
    waiting: Waiting,
    pull: Option<Pull>,
    stop: Stop,
    pickup: Pickup,
    start: Start,
    stall: Option<OpenStall>,
    chosen: Chosen,
    staged: Staged,
    review: Option<Review>,
}

/// Whether issue triage asked the operator to say if the issue starts, and has no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Start {
    Settled,
    Asked,
}

impl Default for Case {
    fn default() -> Self {
        Self {
            stage: Stage::InProgress,
            marker: Marker::Maintainer,
            spec: Spec::Absent,
            agent: Agent::Absent,
            worktree: Worktree::Factory,
            stored: Stored::Fingerprint,
            waiting: Waiting::Nothing,
            pull: None,
            stop: Stop::NotAsked,
            pickup: Pickup::Passes,
            start: Start::Settled,
            stall: None,
            chosen: Chosen::NOTHING,
            staged: Staged::Yes,
            review: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Aeon {
    Unconfigured,
    Absent,
    Live,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Branch {
    Green,
    Red,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpecStage {
    Off,
    On,
}

/// Whether agents are at their shared memory limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Memory {
    Free,
    AtLimit,
}

#[derive(Debug, Clone)]
struct Setting {
    tracker: TrackerKind,
    forge: ForgeKind,
    auto_merge: AutoMergeMode,
    review_runs: ReviewRuns,
    branch: Branch,
    spec_stage: SpecStage,
    spec_approval: SpecApproval,
    aeon: Aeon,
    slots: usize,
    max_concurrent: usize,
    delay_minutes: u64,
    filter_query: FilterQuery,
    memory: Memory,
    adversarial_review: ReviewStep,
    cases: Vec<Case>,
}

/// Whether the project has changes reviewed before their pull requests open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReviewStep {
    Off,
    On,
}

impl Default for Setting {
    fn default() -> Self {
        Self {
            tracker: TrackerKind::GitHub,
            forge: ForgeKind::GitHub,
            auto_merge: AutoMergeMode::Squash,
            review_runs: ReviewRuns::Ci,
            branch: Branch::Green,
            spec_stage: SpecStage::Off,
            spec_approval: SpecApproval::Aeon,
            aeon: Aeon::Unconfigured,
            slots: 4,
            max_concurrent: 4,
            delay_minutes: 0,
            filter_query: FilterQuery::Answered,
            memory: Memory::Free,
            adversarial_review: ReviewStep::On,
            cases: Vec::new(),
        }
    }
}

fn repo() -> RepoId {
    RepoId::parse("acme/app").expect("repo")
}

fn fingerprint(number: u64) -> Fingerprint {
    Fingerprint::parse(&format!("i{number}-aaaaaa")).expect("fingerprint")
}

fn worktree_path(number: u64) -> PathBuf {
    PathBuf::from(format!("/repo/.agents/worktrees/issue-{number}"))
}

impl Case {
    /// Returns whether the pass lists the issue. `read_issues` leaves out an unclaimed one that the operator removed.
    fn is_listed(&self) -> bool {
        self.stage.is_claimed() || !self.chosen.of(&IssueId::GitHub(1)).is_left_out()
    }

    /// Returns whether the issue is claimed and has a spec that no implementing agent has taken over.
    fn has_submitted_spec(&self) -> bool {
        self.stage.is_claimed() && !matches!(self.spec, Spec::Absent | Spec::Unwritten)
    }

    /// Returns whether the issue has an agent that was asked to stop and has ended its turn, and no reviewer, which was
    /// not asked.
    fn has_rested_after_stop_request(&self) -> bool {
        let resting = match self.agent {
            Agent::Absent => false,
            Agent::Spec(status) | Agent::Implement(status) => !is_busy_status(status),
        };
        let has_reviewer = self.review.is_some_and(|review| review.reviewer.is_some());
        resting && self.stop == Stop::Asked && !has_reviewer
    }

    /// Returns whether the pull request was opened by hand for an issue no one has claimed: its body carries no marker
    /// the ledger stores, and no worktree holds its branch. Its merge and review triage change no step of the issue.
    fn has_hand_opened_pull_request(&self) -> bool {
        let carries_stored_marker = self.stored == Stored::Fingerprint
            && self.pull.is_some_and(|pull| pull.body == Body::Own && pull.origin == PullRequestOrigin::SameRepository);
        !self.stage.is_claimed() && !carries_stored_marker && self.worktree == Worktree::Gone
    }

    fn queued(&self, id: IssueId, number: u64) -> QueuedIssue {
        QueuedIssue {
            title: format!("Issue {number}"),
            priority: Priority::Position(2),
            open_blockers: (self.waiting == Waiting::Blocker).then(|| "#99".to_owned()).into_iter().collect(),
            stage_actor: (self.marker == Marker::Stranger).then(|| "mallory".to_owned()),
            previous_stage: Some(Stage::Triage),
            ..queued_issue(repo(), id, self.stage)
        }
    }

    fn terminal(&self, number: u64) -> Option<TerminalInfo> {
        let (stage, status) = match self.agent {
            Agent::Absent => return None,
            Agent::Spec(status) => ("spec", status),
            Agent::Implement(status) => ("implement", status),
        };
        Some(TerminalInfo {
            address: format!("t{number}"),
            name: Some(format!("issue-{number}")),
            cwd: worktree_path(number),
            status_state: status.to_owned(),
            labels: BTreeMap::from([
                (HARNESS_LABEL.to_owned(), "claude".to_owned()),
                (REPO_LABEL.to_owned(), repo().to_string()),
                (ISSUE_LABEL.to_owned(), format!("#{number}")),
                (STAGE_LABEL.to_owned(), stage.to_owned()),
                (FINGERPRINT_LABEL.to_owned(), fingerprint(number).to_string()),
            ]),
            activity: TerminalActivity::default(),
        })
    }
}

fn open_pull_request(pull: Pull, number: u64, head_ref: String) -> OpenPullRequest {
    let failure = |has_newer_run| {
        HeadCi::Failed(CiFailure {
            workflow_name: "CI".to_owned(),
            run_url: "https://ci.example/1".to_owned(),
            run_id: None,
            failed_at_epoch_secs: pull.failed_at,
            has_newer_run,
        })
    };
    OpenPullRequest {
        opened_at: None,
        number: PULL_REQUEST + number,
        title: format!("Fix {number}"),
        head_sha: format!("sha-{number}"),
        head_ref,
        base_ref: if pull.base == Base::Default { "main".to_owned() } else { "egregore/issue-99".to_owned() },
        labels: Vec::new(),
        ci: match pull.ci {
            Ci::Unfinished => HeadCi::Unfinished,
            Ci::Passed => HeadCi::Passed,
            Ci::Failed => failure(false),
            Ci::Superseded => failure(true),
            Ci::Cancelled => HeadCi::Other("cancelled".to_owned()),
        },
        review_triage: pull.verdict.map(|verdict| match verdict {
            SENT_BACK => ci_verdict("failure", "Sent back to the agent: diff (different)"),
            state => ci_verdict(state, "Classifier held diff"),
        }),
        body: match pull.body {
            Body::Own => with_marker("", &fingerprint(number)),
            Body::Missing => String::new(),
            Body::Unknown => with_marker("", &fingerprint(PULL_REQUEST + number)),
        },
        origin: pull.origin,
        label_actors: Vec::new(),
        mergeable: pull.mergeable,
        approval: pull.approval,
        unresolved_threads: pull.threads == Threads::Unresolved,
        lints: pull.lints.status(),
    }
}

fn comment(number: u64, target: CommentTarget) -> ForgeComment {
    ForgeComment {
        id: number,
        kind: CommentKind::Comment,
        target,
        author: "acme".to_owned(),
        author_can_write: true,
        body: "Please rename this.".to_owned(),
        url: String::new(),
        location: None,
        created_at_epoch_secs: 500,
    }
}

/// The inputs of one pass over the world a [`Setting`] describes.
struct Built {
    config: DaemonConfig,
    snapshot: WorldSnapshot,
    ledger: LedgerSnapshot,
    numbers: Vec<(u64, IssueId)>,
}

impl Setting {
    fn id(&self, number: u64) -> IssueId {
        IssueId::from_number(self.tracker, number).expect("issue number")
    }

    fn config(&self) -> DaemonConfig {
        let aeon = if self.aeon == Aeon::Unconfigured { "" } else { "[aeon]\n\n" };
        let Self { slots, max_concurrent, .. } = self;
        DaemonConfig::parse(&format!(
            "{aeon}[projects.\"acme/app\"]\npath = \"/repo\"\nmax_concurrent = {max_concurrent}\n\n\
             [harnesses.claude]\ndaytime_slots = {slots}\nnighttime_slots = {slots}\ndefault_model = \"sonnet\"\n"
        ))
        .expect("config")
    }

    fn project(&self) -> ProjectWorld {
        let red = (self.branch == Branch::Red).then(|| "https://ci.example/9".to_owned());
        let mut adversarial_review = AdversarialReviewConfig::default();
        adversarial_review.enabled = self.adversarial_review == ReviewStep::On;
        ProjectWorld {
            adversarial_review,
            spec_enabled: self.spec_stage == SpecStage::On,
            spec_approval: self.spec_approval,
            ci: CiConfig { repair_delay_minutes: self.delay_minutes, ..CiConfig::default() },
            auto_merge: self.auto_merge,
            forge: self.forge,
            tracker: self.tracker,
            default_branch_failure: Observed::Fresh(red),
            lints: LintRequirement::Required,
            lint_reports: Observed::Skipped,
            review_runs: self.review_runs,
            head_reviews: match self.review_runs {
                ReviewRuns::Daemon => Observed::Fresh(self.head_reviews()),
                ReviewRuns::Ci => Observed::Skipped,
            },
            ..empty_project(repo())
        }
    }

    /// Returns what the forge shows of each pull request, where the daemon has posted no verdict.
    fn head_reviews(&self) -> BTreeMap<u64, HeadReview> {
        let pulls = (1..).zip(&self.cases).filter_map(|(number, case)| Some((number, case.pull?)));
        pulls
            .map(|(number, pull)| (PULL_REQUEST + number, HeadReview { posted: None, release: pull.release }))
            .collect()
    }

    fn build(&self) -> Built {
        let memory_limit_since = (self.memory == Memory::AtLimit).then_some(NOW);
        let mut ledger = LedgerSnapshot { memory_limit_since, ..LedgerSnapshot::default() };
        let mut terminals = Vec::new();
        let (mut issues, mut open_prs, mut comments) = (Vec::new(), Vec::new(), Vec::new());
        let (mut checkouts, mut worktrees, mut current) = (Vec::new(), Vec::new(), BTreeSet::new());
        let mut reports = BTreeMap::new();
        let mut failing_since = BTreeMap::new();
        let mut passing = BTreeSet::new();
        let mut unstaged = BTreeSet::new();
        let numbers: Vec<(u64, IssueId)> = (1..).zip(&self.cases).map(|(n, _)| (n, self.id(n))).collect();
        for ((number, id), case) in numbers.iter().cloned().zip(&self.cases) {
            let key = (repo(), id.clone());
            if case.pickup == Pickup::Passes {
                passing.insert(id.clone());
            }
            if case.chosen != Chosen::NOTHING {
                ledger.issue_choices.insert(key.clone(), case.chosen.of(&id));
            }
            // `FoundIssues` reads an issue at no stage as one at the triage stage.
            if case.staged == Staged::No && case.stage == Stage::Triage && case.chosen.choice.is_added() {
                unstaged.insert(id.clone());
            }
            let issue = case.queued(id, number);
            let pull = case.pull;
            if case.stored == Stored::Fingerprint {
                ledger.fingerprints.insert(key.clone(), fingerprint(number));
            }
            if case.stage.is_claimed() {
                self.submit(case, key, &mut ledger);
            }
            if case.worktree != Worktree::Gone && (case.stage.is_claimed() || pull.is_some()) {
                let checkout = Checkout {
                    path: worktree_path(number),
                    branch: issue.branch(),
                    head: format!("sha-{number}"),
                    fingerprint: (case.worktree == Worktree::Factory).then(|| fingerprint(number)),
                };
                let pull_request =
                    if pull.is_some() { PullRequestBranchState::Open } else { PullRequestBranchState::None };
                checkouts.push(checkout.clone());
                worktrees.push(WorktreeState { worktree: checkout, pull_request, dirty: false });
            }
            if case.waiting == Waiting::Comment {
                let target =
                    pull.map_or(CommentTarget::Issue(number), |_| CommentTarget::PullRequest(PULL_REQUEST + number));
                comments.push(comment(number, target));
            }
            if case.start == Start::Asked {
                ledger.issue_questions.push(OpenIssueQuestion {
                    thread: format!("thr-{number}"),
                    repo: repo().to_string(),
                    issue: format!("#{number}"),
                });
            }
            if let Some(stall) = case.stall {
                let stalled = stall.of_issue(number);
                ledger.stall_answers.extend(stalled.thread.clone().zip(stall.answer()));
                if stall.stage == AgentStage::Repair {
                    ledger.pull_request_fingerprints.insert((repo(), PULL_REQUEST + number), fingerprint(number));
                }
                ledger.stalled_runs.push(stalled);
            }
            if let Some(review) = case.review {
                let stored = review.of_issue(number, &issue.issue_id, issue.branch());
                let thread = stored.question.as_ref().map(|question| question.thread.clone());
                ledger.review_answers.extend(thread.zip(review.question.map(|(_, answer)| answer)));
                ledger.claim_episodes.insert((repo(), issue.issue_id.clone()), review.claims);
                ledger.change_reviews.push(stored);
                terminals.extend(review.terminal(number));
            }
            if case.waiting == Waiting::Question {
                ledger.open_requests.push(question(number));
            }
            if let Some(pull) = pull {
                reports.insert(PULL_REQUEST + number, None);
                failing_since.extend(pull.failing_since.map(|since| (PULL_REQUEST + number, since)));
                record_attempts(&mut ledger, pull.attempts, number);
                record_operator_change(&mut ledger, pull.operator, number);
                if pull.tip == Tip::Contained {
                    current.insert(PULL_REQUEST + number);
                }
                open_prs.push(open_pull_request(pull, number, issue.branch()));
            }
            // Only a live terminal has a stop request, so an issue with no agent has none.
            if let Some(terminal) = case.terminal(number) {
                if case.stop == Stop::Asked {
                    ledger.stop_requests.push(StopRequest::of(&terminal, 500));
                }
                terminals.push(terminal);
            }
            if case.is_listed() {
                issues.push(issue);
            }
        }
        if self.aeon == Aeon::Live {
            terminals.push(aeon_terminal());
        }
        let project = ProjectWorld {
            issues: Observed::Fresh(issues),
            unstaged,
            pickup_issues: match self.filter_query {
                FilterQuery::Answered => Observed::Fresh(passing),
                FilterQuery::Failed => Observed::Failed(SourceFailure { call: "pickup", message: String::new() }),
            },
            open_prs: Observed::Fresh(open_prs),
            lint_reports: Observed::Fresh(reports),
            failing_since: Observed::Fresh(failing_since),
            worktrees: Observed::Fresh(worktrees),
            checkouts: Observed::Fresh(checkouts),
            comments: Observed::Fresh(comments),
            merge_state: Observed::Fresh(MergeState { default_tip: "tip".to_owned(), current }),
            ..self.project()
        };
        let snapshot = WorldSnapshot { projects: vec![project], terminals, current_hour: 14, now_epoch_secs: NOW };
        Built { config: self.config(), snapshot, ledger, numbers }
    }

    /// Records what the spec stage holds about a claimed issue.
    fn submit(&self, case: &Case, key: (RepoId, IssueId), ledger: &mut LedgerSnapshot) {
        let ruled =
            |verdict| SpecReview::Ruled(SpecRuling { verdict, by: "aeon".to_owned(), reason: String::new(), at: 900 });
        let review = match case.spec {
            Spec::Absent => return,
            Spec::Unwritten => {
                ledger.unspecced.insert(key, 1);
                return;
            }
            Spec::WithAeon => SpecReview::WithAeon,
            Spec::WithOperator => SpecReview::WithOperator,
            Spec::Approved => ruled(SpecVerdict::Approved),
            Spec::Denied => ruled(SpecVerdict::Denied),
        };
        let spec = SubmittedSpec { episode: 1, revision: 1, review, delivered: BTreeSet::new() };
        ledger.awaiting_handover.insert(key, spec);
    }
}

fn question(number: u64) -> OpenRequest {
    OpenRequest {
        id: format!("q-{number}"),
        agent: format!("issue-{number}"),
        asked_at: 500,
        kind: RequestKind::Question(AskedQuestion {
            repo: "acme/app".to_owned(),
            issue: number.to_string(),
            question: "Which one?".to_owned(),
            why: "Two fit.".to_owned(),
            with: AnswerFrom::Operator,
        }),
    }
}

fn aeon_terminal() -> TerminalInfo {
    TerminalInfo {
        address: "t-aeon".to_owned(),
        name: Some(AEON_TERMINAL_NAME.to_owned()),
        cwd: PathBuf::from("/repo"),
        status_state: "working".to_owned(),
        labels: BTreeMap::from([(AEON_ROLE_LABEL.to_owned(), AEON_ROLE_VALUE.to_owned())]),
        activity: TerminalActivity::default(),
    }
}

impl Built {
    /// Returns the number of the issue `effect` acts on and what it does about it, or `None` for cleanup, bookkeeping,
    /// and messages that change no step.
    fn action(&self, effect: &Effect) -> Option<(u64, Action)> {
        let number = |id: &IssueId| {
            self.numbers.iter().find(|(_, known)| known == id).map(|(number, _)| *number).expect("a generated issue")
        };
        let issue_of = |pr: u64| pr - PULL_REQUEST;
        match effect {
            Effect::LaunchAgent(launch) => Some(match launch.as_ref() {
                LaunchIntent::Spec(plan) | LaunchIntent::Implement(plan) => {
                    (number(&plan.issue.issue_id), Action::Claim)
                }
                LaunchIntent::HandOver { plan, .. } => (number(&plan.issue.issue_id), Action::HandOver),
                LaunchIntent::Respec { plan, .. } => (number(&plan.issue.issue_id), Action::ReturnDenied),
                LaunchIntent::CiRepair { candidate, .. } => {
                    (issue_of(candidate.pr_number), Action::of_repair(candidate))
                }
                LaunchIntent::Comments { batch, .. } => {
                    (issue_of(batch.comments[0].id + PULL_REQUEST), { Action::AnswerComments })
                }
                LaunchIntent::ConflictRepair { conflict, .. } => {
                    (issue_of(conflict.pr_number), Action::ResolveConflict)
                }
                LaunchIntent::Resume { stalled, .. } => (stalled.id, Action::GoOnAfterStall),
                LaunchIntent::Replace(replacement) => (replacement.stalled.id, Action::GoOnAfterStall),
                LaunchIntent::Review(launch) => (number(&launch.review.id.change.issue), Action::StartReviewer),
                LaunchIntent::AfterReview { plan, .. } => (number(&plan.issue.issue_id), Action::TellReviewOutcome),
            }),
            Effect::MessageAgent { purpose, .. } | Effect::MailArchon { purpose, .. } => match purpose {
                MessagePurpose::CiRepair { candidate, .. } => {
                    Some((issue_of(candidate.pr_number), Action::of_repair(candidate)))
                }
                MessagePurpose::Conflict(conflict) => Some((issue_of(conflict.pr_number), Action::ResolveConflict)),
                MessagePurpose::SpecReview(request) => Some((number(&request.issue_id), Action::AskReview)),
                MessagePurpose::SpecDenied(denial) => Some((number(&denial.issue_id), Action::ReturnDenied)),
                MessagePurpose::Comments { batch, .. } => Some((batch.comments[0].id, Action::AnswerComments)),
                MessagePurpose::ReviewOutcome(outcome) => {
                    Some((number(&outcome.review.id.change.issue), Action::TellReviewOutcome))
                }
                MessagePurpose::Nudge(_)
                | MessagePurpose::StackSettled(_)
                | MessagePurpose::BranchUpdated(_)
                | MessagePurpose::Verdict(_)
                | MessagePurpose::BoardMail(_)
                | MessagePurpose::Continue(_) => None,
            },
            Effect::ClaimIssue { issue_id } | Effect::TriageIssue { issue_id } => {
                Some((number(issue_id), Action::Claim))
            }
            Effect::PostLintHold { pr_number, .. } => Some((issue_of(*pr_number), Action::PutLintHoldOnBoard)),
            Effect::RevertReadyStage { issue_id, .. } => Some((number(issue_id), Action::RevertReady)),
            Effect::SendSpecToOperator { issue_id } => Some((number(issue_id), Action::AskReview)),
            Effect::MergePullRequest { pr_number, .. } | Effect::UpdatePullRequestBranch { pr_number, .. } => {
                Some((issue_of(*pr_number), Action::Merge))
            }
            // A superseded run has concluded, so review triage starts while the CI repair waits for the newer one.
            Effect::DispatchTriage { pr_number, .. } => {
                (!self.is_superseded(*pr_number)).then(|| (issue_of(*pr_number), Action::DispatchTriage))
            }
            Effect::JudgeReview { pr_number, .. } => Some((issue_of(*pr_number), Action::JudgeReview)),
            Effect::RemoveWorktree { .. }
            | Effect::RecheckIssueQuestion { .. }
            | Effect::WithdrawIssueQuestion { .. }
            | Effect::WithdrawSpec { .. }
            | Effect::PostReviewVerdict { .. }
            | Effect::RemoveIssueLabels { .. }
            | Effect::MoveIssueStage(_)
            | Effect::OfferIssue { .. }
            | Effect::RecordPause { .. }
            | Effect::PostMentionNotice(_)
            | Effect::MailLetter { .. }
            | Effect::RecordStackedBase { .. }
            | Effect::ChangePullRequestBase { .. }
            | Effect::ConcludeHandover
            | Effect::SkipComment { .. }
            | Effect::NotifyReapprovalNeeded { .. }
            | Effect::HoldMessage(_)
            | Effect::StopAgent(_)
            | Effect::AskAboutStall { .. }
            | Effect::EndStall(_)
            | Effect::SendBackStalled { .. }
            | Effect::AdvanceReview(_)
            | Effect::CloseStrayReviewer { .. }
            | Effect::RecordUsageLimit(_) => None,
        }
    }

    /// Returns the number of the issue whose agent `effect` starts or messages.
    fn issue_with_new_agent_work(&self, effect: &Effect) -> Option<u64> {
        if let Effect::MessageAgent { terminal, .. } = effect {
            // The aeon's terminal has no number, since it works on no issue.
            return terminal.strip_prefix('t')?.parse().ok();
        }
        matches!(effect, Effect::LaunchAgent(_)).then(|| self.action(effect)).flatten().map(|(number, _)| number)
    }

    fn is_superseded(&self, pr_number: u64) -> bool {
        let mut open =
            self.snapshot.projects.iter().flat_map(|project| project.open_prs.as_ref().into_iter().flatten());
        open.any(|pr| pr.number == pr_number && matches!(&pr.ci, HeadCi::Failed(failure) if failure.has_newer_run))
    }

    fn view<'a>(&'a self, diff: &'a WorldDiff, overlay: &'a PassOverlay) -> WorldView<'a> {
        WorldView { config: &self.config, snapshot: &self.snapshot, diff, ledger: &self.ledger, overlay }
    }

    /// Returns the state of each issue the world shows.
    fn states(&self) -> Vec<(u64, Option<WorkState>)> {
        let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
        let view = self.view(&diff, &overlay);
        self.numbers.iter().map(|(number, id)| (*number, state_of(&view, &repo(), id))).collect()
    }

    /// Runs `reconciler` and returns each action it plans, with the state of the issue it plans it for.
    fn planned(&self, reconciler: &dyn Reconciler) -> Vec<Planned> {
        let mut overlay = PassOverlay::default();
        // Dispatch launches a GitHub issue only after issue triage passed it.
        if reconciler.name() == "dispatch" {
            for (_, id) in &self.numbers {
                overlay.pass_triage(&repo(), id);
            }
        }
        let diff = WorldDiff::default();
        let view = self.view(&diff, &overlay);
        reconciler
            .reconcile(&view)
            .iter()
            .filter_map(|intent| self.action(&intent.effect))
            .filter_map(|(number, action)| {
                let id = &self.numbers[usize::try_from(number - 1).expect("index")].1;
                let state = state_of(&view, &repo(), id);
                // An agent can outlast the listing of an issue that the operator removed, as it does that of a closed one.
                let is_removed = view.chosen(&repo(), id).is_some_and(ChosenIssue::is_left_out);
                assert!(state.is_some() || is_removed, "#{number} has {action:?} planned and no state");
                let mut state = state?;
                let skips_slots =
                    view.chosen(&repo(), id).is_some_and(|chosen| chosen.choice.handover_slots == SlotGate::Skipped);
                if action == Action::HandOver && skips_slots {
                    // A repair or an answer on the pull request beside the spec still waits for a slot.
                    state.conditions.retain(|condition| !matches!(condition, Condition::NoFreeSlot { .. }));
                }
                Some(Planned { number, action, state })
            })
            .collect()
    }
}

/// An action a reconciler plans for an issue, and the state of the issue it plans it for.
#[derive(Debug)]
struct Planned {
    number: u64,
    action: Action,
    state: WorkState,
}

impl Planned {
    /// Returns whether the state allows the action while the daemon polls, and says it waits for a resume while the
    /// daemon is paused or stopped. Putting a lint hold on the board only tells the operator of it, so the issue
    /// waits for no resume.
    fn agrees(&self) -> bool {
        // What a resume does for a paused issue shows as the pause.
        let says_so = |condition: &Condition| {
            matches!(condition, Condition::PollingPaused | Condition::StartsOnPlay | Condition::PausedByOperator)
        };
        let waits_for_resume = |polling| self.state.conditions_while(polling).iter().any(says_so);
        let only_tells = self.action == Action::PutLintHoldOnBoard;
        self.action.is_allowed_by(&self.state)
            && (only_tells
                || [DaemonPollingState::Paused, DaemonPollingState::Stopped].into_iter().all(waits_for_resume))
    }
}

/// Returns every action the reconcilers plan in the world `setting` describes, with the state of its issue.
fn planned(setting: &Setting) -> Vec<Planned> {
    let built = setting.build();
    let changes_no_step = |planned: &Planned| {
        let case = &setting.cases[usize::try_from(planned.number - 1).expect("index")];
        let about_the_pull_request = matches!(
            planned.action,
            Action::Merge | Action::DispatchTriage | Action::JudgeReview | Action::PutLintHoldOnBoard
        );
        about_the_pull_request && case.has_hand_opened_pull_request()
    };
    let planned = DEFAULT_RECONCILERS.into_iter().flat_map(|reconciler| built.planned(reconciler));
    planned.filter(|planned| !changes_no_step(planned)).collect()
}

fn status() -> impl Strategy<Value = &'static str> {
    select(vec!["working", "idle", "done", "error", ""])
}

fn pull() -> impl Strategy<Value = Pull> {
    (
        select(vec![Ci::Unfinished, Ci::Passed, Ci::Failed, Ci::Superseded, Ci::Cancelled]),
        // Nest the pair, because a strategy takes at most twelve elements.
        (select(vec![100, NOW - 60]), select(vec![None, Some(50), Some(NOW - 90)])),
        select(vec![None, Some("pending"), Some("success"), Some("failure"), Some(SENT_BACK)]),
        select(vec![Approval::None, Approval::Maintainer]),
        select(vec![Threads::Resolved, Threads::Unresolved]),
        select(vec![Mergeability::Clean, Mergeability::Conflicting, Mergeability::Blocked, Mergeability::Unknown]),
        select(vec![Base::Default, Base::Stacked]),
        select(vec![Tip::Contained, Tip::Behind]),
        select(vec![Attempts::Left, Attempts::HeadTaken, Attempts::UsedUp]),
        select(vec![Lints::Unposted, Lints::Passed, Lints::Failed, Lints::Held]),
        (
            select(vec![Body::Own, Body::Missing, Body::Unknown]),
            select(vec![PullRequestOrigin::SameRepository, PullRequestOrigin::Fork]),
            select(vec![None, Some(HoldRelease::Approved), Some(HoldRelease::Labelled)]),
            proptest::option::of(operator_change()),
        ),
    )
        .prop_map(
            |(
                ci,
                (failed_at, failing_since),
                verdict,
                approval,
                threads,
                mergeable,
                base,
                tip,
                attempts,
                lints,
                (body, origin, release, operator),
            )| Pull {
                ci,
                failed_at,
                failing_since,
                verdict,
                approval,
                threads,
                mergeable,
                base,
                tip,
                attempts,
                lints,
                body,
                origin,
                release,
                operator,
            },
        )
}

fn operator_change() -> impl Strategy<Value = OperatorChange> {
    (
        select(PullRequestAction::ALL.to_vec()),
        select(vec![None, Some(NOW - 100), Some(NOW)]),
        select(vec![Head::Current, Head::Earlier]),
        select(vec![HandOver::Due, HandOver::Taken]),
    )
        .prop_map(|(action, applied_at, head, hand_over)| OperatorChange { action, applied_at, head, hand_over })
}

fn open_stall() -> impl Strategy<Value = OpenStall> {
    let follow_up = select(vec![
        FollowUp::Resumable,
        FollowUp::NotResumed,
        FollowUp::AtLimit,
        FollowUp::Asked,
        FollowUp::StartAgent,
        FollowUp::HandBack(400),
        FollowUp::HandBack(600),
        FollowUp::SentBack,
    ]);
    (select(vec![AgentStage::Spec, AgentStage::Implement, AgentStage::Repair]), follow_up)
        .prop_map(|(stage, follow_up)| OpenStall { stage, follow_up })
}

fn review() -> impl Strategy<Value = Review> {
    let answer =
        select(vec![ReviewAnswer::Unanswered, ReviewAnswer::GoOn, ReviewAnswer::Skip, ReviewAnswer::Withdrawn]);
    (
        select(vec![
            ReviewState::Requested,
            ReviewState::Running,
            ReviewState::Reported,
            ReviewState::Skipped,
            ReviewState::Withdrawn,
        ]),
        proptest::option::of(status()),
        select(vec!["antigravity", "claude"]),
        0..3_u32,
        proptest::option::of((select(ReviewCase::ALL.to_vec()), answer)),
        1..3_u64,
    )
        .prop_map(|(state, reviewer, author, failed_starts, question, claims)| Review {
            state,
            // `ChangeReviewStore::restart_review` forgets the reviewer, so a requested review has none.
            reviewer: reviewer.filter(|_| !matches!(state, ReviewState::Requested | ReviewState::Skipped)),
            author,
            failed_starts,
            question,
            claims,
        })
}

fn start_choice() -> impl Strategy<Value = StartChoice> {
    let triage = select(vec![IssueTriageGate::Respected, IssueTriageGate::Skipped]);
    let slots = select(vec![SlotGate::Respected, SlotGate::Skipped]);
    (triage, slots).prop_map(|(triage, slots)| StartChoice { triage, slots, at: 100 })
}

fn chosen() -> impl Strategy<Value = Chosen> {
    let queue = select(vec![
        None,
        Some(QueueChoice::Added { at: 100 }),
        Some(QueueChoice::Taken),
        Some(QueueChoice::Removed { at: 100 }),
    ]);
    let change = prop_oneof![
        Just(OpenChange::None),
        Just(OpenChange::JustAdded),
        Just(OpenChange::Releasing),
        start_choice().prop_map(OpenChange::Starting),
    ];
    (
        queue,
        select(vec![None, Some(100)]),
        select(vec![None, Some(100)]),
        proptest::option::of(start_choice()),
        select(vec![SlotGate::Respected, SlotGate::Skipped]),
        change,
    )
        .prop_map(|(queue, paused_at, held_at, start, handover_slots, change)| Chosen {
            choice: IssueChoice { queue, paused_at, held_at, start, handover_slots },
            change,
        })
}

fn case() -> impl Strategy<Value = Case> {
    let agent = prop_oneof![Just(Agent::Absent), status().prop_map(Agent::Spec), status().prop_map(Agent::Implement)];
    (
        select(vec![Stage::Triage, Stage::UnderSpecified, Stage::Ready, Stage::InProgress, Stage::InReview]),
        select(vec![Marker::Maintainer, Marker::Stranger]),
        select(vec![Spec::Absent, Spec::Unwritten, Spec::WithAeon, Spec::WithOperator, Spec::Approved, Spec::Denied]),
        agent,
        select(vec![Worktree::Factory, Worktree::Foreign, Worktree::Gone]),
        select(vec![Stored::Fingerprint, Stored::Nothing]),
        select(vec![Waiting::Nothing, Waiting::Comment, Waiting::Question, Waiting::Blocker]),
        proptest::option::of(pull()),
        select(vec![Stop::NotAsked, Stop::Asked]),
        select(vec![Pickup::Passes, Pickup::Fails]),
        select(vec![Start::Settled, Start::Asked]),
        // Nest these, because a strategy takes at most twelve elements.
        (
            proptest::option::of(open_stall()),
            prop_oneof![Just(Chosen::NOTHING), chosen()],
            select(vec![Staged::Yes, Staged::No]),
            proptest::option::of(review()),
        ),
    )
        .prop_map(|(stage, marker, spec, agent, worktree, stored, waiting, pull, stop, pickup, start, nested)| {
            let (stall, chosen, staged, review) = nested;
            // `Executor::issue_agent` and `Executor::open_repair_site` store the fingerprint before a launch.
            let stored = if stall.is_some() || review.is_some() { Stored::Fingerprint } else { stored };
            // `Assignment::authorize` takes a review request only from an implementing agent, which no spec waits for.
            let spec = if review.is_some() { Spec::Absent } else { spec };
            // `repair_fingerprint` refuses a pull request from a fork, so no repair agent stalls on one.
            let from_fork = pull.is_some_and(|pull| pull.origin == PullRequestOrigin::Fork);
            let stall = stall.filter(|stall| stall.stage != AgentStage::Repair || !from_fork);
            Case {
                stage,
                marker,
                spec,
                agent,
                worktree,
                stored,
                waiting,
                pull,
                stop,
                pickup,
                start,
                stall,
                chosen,
                staged,
                review,
            }
        })
}

fn setting() -> impl Strategy<Value = Setting> {
    (
        select(vec![TrackerKind::GitHub, TrackerKind::GitLab, TrackerKind::Forgejo]),
        select(vec![ForgeKind::GitHub, ForgeKind::GitLab, ForgeKind::Forgejo]),
        select(vec![AutoMergeMode::Off, AutoMergeMode::Squash]),
        select(vec![ReviewRuns::Daemon, ReviewRuns::Ci]),
        select(vec![Branch::Green, Branch::Red]),
        (
            select(vec![SpecStage::Off, SpecStage::On]),
            select(vec![SpecApproval::Aeon, SpecApproval::Operator, SpecApproval::Both]),
        ),
        select(vec![Aeon::Unconfigured, Aeon::Absent, Aeon::Live]),
        1..4_usize,
        1..4_usize,
        select(vec![0, 10]),
        (
            select(vec![FilterQuery::Answered, FilterQuery::Failed]),
            select(vec![Memory::Free, Memory::AtLimit]),
            select(vec![ReviewStep::Off, ReviewStep::On]),
        ),
        proptest::collection::vec(case(), 1..5),
    )
        .prop_map(
            |(
                tracker,
                forge,
                auto_merge,
                review_runs,
                branch,
                (spec_stage, spec_approval),
                aeon,
                slots,
                max_concurrent,
                delay_minutes,
                (filter_query, memory, adversarial_review),
                cases,
            )| {
                Setting {
                    tracker,
                    forge,
                    auto_merge,
                    review_runs,
                    branch,
                    spec_stage,
                    spec_approval,
                    aeon,
                    slots,
                    max_concurrent,
                    delay_minutes,
                    filter_query,
                    memory,
                    adversarial_review,
                    cases,
                }
            },
        )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2_000))]

    #[test]
    fn the_state_of_an_issue_allows_every_action_planned_for_it_and_says_it_waits_for_a_resume_on_standby(
        setting in setting()
    ) {
        for planned in planned(&setting) {
            prop_assert!(planned.agrees(), "{planned:?}");
        }
    }

    #[test]
    fn a_pull_request_hides_nothing_that_a_submitted_spec_waits_for(setting in setting()) {
        let without_pulls = setting.cases.iter().map(|case| Case { pull: None, ..*case }).collect();
        let without_pulls = Setting { cases: without_pulls, ..setting.clone() };
        let states = setting.build().states().into_iter().zip(without_pulls.build().states());
        for (((number, beside), (_, alone)), case) in states.zip(&setting.cases) {
            // Without its pull request, a repair agent's stall is over and holds nothing. The agent that follows a stalled
            // implementing one works on the pull request where one is open, and on the issue where none is. The stall of an
            // issue that was sent back holds only an open pull request.
            let follows_pull = case
                .stall
                .is_some_and(|stall| stall.stage != AgentStage::Spec || stall.follow_up == FollowUp::SentBack);
            if !case.has_submitted_spec() || follows_pull {
                continue;
            }
            let beside = beside.expect("a claimed issue has a state").conditions;
            for condition in alone.expect("a claimed issue has a state").conditions {
                prop_assert!(beside.contains(&condition), "#{number}: no {condition:?} in {beside:?} for {case:?}");
            }
        }
    }

    #[test]
    fn a_spec_beside_a_pull_request_shows_who_rules_on_it_whatever_the_agents_do(setting in setting()) {
        for ((number, state), case) in setting.build().states().into_iter().zip(&setting.cases) {
            if case.pull.is_none() || !case.has_submitted_spec() {
                continue;
            }
            let ruling = match (case.spec, setting.spec_approval, setting.aeon) {
                (Spec::WithOperator, _, _)
                | (Spec::WithAeon, SpecApproval::Operator, _)
                | (Spec::WithAeon, _, Aeon::Unconfigured) => Condition::SpecWithOperator,
                (Spec::WithAeon, _, Aeon::Absent) => Condition::NoLiveAeon,
                (Spec::WithAeon, _, Aeon::Live) => Condition::SpecWithAeon,
                (Spec::Absent | Spec::Unwritten | Spec::Approved | Spec::Denied, _, _) => continue,
            };
            let conditions = state.expect("a claimed issue has a state").conditions;
            prop_assert!(conditions.contains(&ruling), "#{number}: no {ruling:?} in {conditions:?} for {case:?}");
        }
    }

    #[test]
    fn a_pull_request_waits_for_the_operator_when_its_state_says_so_and_only_then_or_when_its_send_backs_ran_out(
        setting in setting()
    ) {
        let built = setting.build();
        let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
        let view = built.view(&diff, &overlay);
        let held = pull_requests_held_for_operator(&view, view.project(&repo()).expect("project"));
        for (number, state) in built.states() {
            let Some((state, pull_request)) = state.and_then(|state| Some((state.clone(), state.pull_request?))) else {
                continue;
            };
            let listed = held
                .iter()
                .any(|held| held.pull_request.number == pull_request && held.hold == PullRequestHold::ReviewTriage);
            let says = |holds: fn(&Condition) -> bool| state.conditions.iter().any(holds);
            let says_held = says(|condition| matches!(condition, Condition::HeldByReviewTriage { .. }));
            // The state keeps this condition while the daemon is due to judge a change that the maintainer released.
            let out_of_send_backs = says(|condition| {
                matches!(condition, Condition::RepairAttemptsUsedUp { repair: Repair::SendBack, .. })
            });
            prop_assert!(listed || !says_held, "#{number} is not listed: {state:?}");
            // `WorkRegistry` leaves out what the operator changed since the pass, as the state does.
            let is_changed = says(|condition| matches!(condition, Condition::Approving { .. }))
                || state.step == Step::Implementation;
            prop_assert!(!listed || says_held || out_of_send_backs || is_changed, "#{number} is listed: {state:?}");
        }
    }

    #[test]
    fn a_held_pull_request_that_an_agent_can_take_leaves_the_operator_once_they_send_it_back(setting in setting()) {
        let mut built = setting.build();
        built.ledger.pull_request_changes.clear();
        built.ledger.taken_send_backs.clear();
        let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
        let view = built.view(&diff, &overlay);
        let project = view.project(&repo()).expect("project");
        let offered: Vec<_> = pull_requests_held_for_operator(&view, project)
            .into_iter()
            .map(|held| held.pull_request.clone())
            .filter(|pr| send_back_refusal(&view, project, pr).is_none())
            .collect();
        for pr in offered {
            let change = PullRequestChange {
                id: pr.number,
                pull_request: ShownPullRequest {
                    repo: repo(),
                    number: pr.number,
                    head_sha: pr.head_sha.clone(),
                    issue: None,
                },
                action: PullRequestAction::SendBack,
                undo_until_ms: 0,
                undo_ms: 0,
                applied_at: Some(NOW - 1),
                state: PullRequestChangeState::Applied,
            };
            let changes = BTreeMap::from([((repo(), pr.number), change)]);
            let ledger = LedgerSnapshot { pull_request_changes: changes, ..built.ledger.clone() };
            let sent = WorldView { ledger: &ledger, ..view };
            prop_assert!(operator_sent_back(&sent, project, &pr).is_some(), "still with the operator: {pr:?}");
        }
    }

    #[test]
    fn no_reconciler_starts_or_messages_an_agent_of_an_issue_that_the_operator_paused(setting in setting()) {
        let built = setting.build();
        let (diff, mut overlay) = (WorldDiff::default(), PassOverlay::default());
        for (_, id) in &built.numbers {
            overlay.pass_triage(&repo(), id);
        }
        let view = built.view(&diff, &overlay);
        for reconciler in DEFAULT_RECONCILERS {
            for intent in reconciler.reconcile(&view) {
                let Some(number) = built.issue_with_new_agent_work(&intent.effect) else { continue };
                let case = &setting.cases[usize::try_from(number - 1).expect("index")];
                prop_assert!(
                    case.chosen.choice.paused_at.is_none(),
                    "{} acts on #{number}: {:?}",
                    reconciler.name(),
                    intent.effect
                );
            }
        }
    }

    #[test]
    fn a_pull_request_that_the_operator_holds_is_as_good_as_unfinished_to_the_merge_queue(setting in setting()) {
        let unfinished = |case: &Case| {
            let held = case.chosen.keeps_from_merging();
            Case { pull: case.pull.map(|pull| if held { Pull { ci: Ci::Unfinished, ..pull } } else { pull }), ..*case }
        };
        let without_held = Setting { cases: setting.cases.iter().map(unfinished).collect(), ..setting.clone() };
        let merges = |setting: &Setting| {
            let built = setting.build();
            let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
            let mut intents = MergeQueue.reconcile(&built.view(&diff, &overlay));
            intents.retain(|intent| {
                matches!(
                    intent.effect,
                    Effect::MergePullRequest { .. } | Effect::UpdatePullRequestBranch { .. }
                )
            });
            intents
        };
        prop_assert_eq!(merges(&setting), merges(&without_held));
    }

    #[test]
    fn standing_by_adds_only_the_wait_for_a_resume(
        setting in setting(),
        standby in select(vec![DaemonPollingState::Paused, DaemonPollingState::Stopped]),
    ) {
        for (number, state) in setting.build().states() {
            let Some(state) = state else { continue };
            let polling = state.conditions_while(DaemonPollingState::Polling);
            for condition in state.conditions_while(standby) {
                let kept = matches!(condition, Condition::PollingPaused | Condition::StartsOnPlay)
                    || polling.contains(condition);
                prop_assert!(kept, "#{number}: {condition:?} only while {standby:?}, beside {polling:?}");
            }
        }
    }

    #[test]
    fn no_agent_shows_at_work_on_standby_once_it_has_rested_after_a_stop_request(
        setting in setting(),
        standby in select(vec![DaemonPollingState::Paused, DaemonPollingState::Stopped]),
    ) {
        for ((number, state), case) in setting.build().states().into_iter().zip(&setting.cases) {
            let Some(state) = state.filter(|_| case.has_rested_after_stop_request()) else { continue };
            // A live fingerprint holds a queued issue, which is no work of the agent's.
            let at_work = state.conditions_while(standby).iter().find(|condition| {
                condition.waits_on() == WaitsOn::Agent && !matches!(condition, Condition::FingerprintLive { .. })
            });
            prop_assert!(at_work.is_none(), "#{number}: {at_work:?} for {case:?}");
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1_000))]

    #[test]
    fn only_the_follow_up_of_an_open_stall_starts_an_agent_on_its_work(setting in setting()) {
        let built = setting.build();
        let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
        let view = built.view(&diff, &overlay);
        let is_held = |fingerprint: &Fingerprint| {
            matches!(view.fingerprinted_agent(fingerprint), ImplementingAgent::Stalled(_))
        };
        for reconciler in DEFAULT_RECONCILERS.into_iter().filter(|reconciler| reconciler.name() != "stalled runs") {
            for intent in reconciler.reconcile(&view) {
                let Effect::LaunchAgent(launch) = &intent.effect else { continue };
                // A reviewer reads a copy of the change, and the agent that follows the stall still goes on with it.
                if matches!(**launch, LaunchIntent::Review(_)) {
                    continue;
                }
                let Some((number, _)) = built.action(&intent.effect) else { continue };
                prop_assert!(!is_held(&fingerprint(number)), "{}: {intent:?}", reconciler.name());
            }
        }
    }
}

/// The first number of the pull requests archons opened, past those of every generated case.
const ARCHON_PULL_REQUEST: u64 = 900;

/// Whether the archon that owns a branch may still change its project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    MayChange,
    LostTheProject,
    LeftTheConfig,
}

/// A pull request on an archon's branch.
#[derive(Debug, Clone, Copy)]
struct ArchonPull {
    pull: Pull,
    waiting: Waiting,
    mailed: bool,
    /// Whether a terminal carries the fingerprint of the branch and which status it has.
    terminal: Option<&'static str>,
}

fn archon_pull() -> impl Strategy<Value = ArchonPull> {
    // Only a branch in the repository itself is an archon's.
    let own = pull().prop_map(|pull| Pull { origin: PullRequestOrigin::SameRepository, ..pull });
    (own, select(vec![Waiting::Nothing, Waiting::Comment]), any::<bool>(), proptest::option::of(status()))
        .prop_map(|(pull, waiting, mailed, terminal)| ArchonPull { pull, waiting, mailed, terminal })
}

/// Records the `attempts` spent on the pull request of issue `number`, whose head is `sha-<number>`.
fn record_attempts(ledger: &mut LedgerSnapshot, attempts: Attempts, number: u64) {
    let limit = CiConfig::default().max_repair_attempts;
    if attempts == Attempts::UsedUp {
        let head = (repo(), PULL_REQUEST + number, format!("sha-{number}"));
        ledger.ci_repair_attempts.insert(head.clone(), limit);
        ledger.conflict_repair_attempts.insert(head, u64::from(limit));
    }
    let sent_back: BTreeSet<String> = match attempts {
        Attempts::Left => BTreeSet::new(),
        Attempts::HeadTaken => BTreeSet::from([format!("sha-{number}")]),
        Attempts::UsedUp => (0..limit).map(|head| format!("old-{head}")).collect(),
    };
    ledger.sent_back_heads.insert((repo(), PULL_REQUEST + number), sent_back);
}

fn record_operator_change(ledger: &mut LedgerSnapshot, change: Option<OperatorChange>, number: u64) {
    let Some(change) = change else { return };
    if change.hand_over == HandOver::Taken {
        ledger.taken_send_backs.insert(number);
    }
    ledger.pull_request_changes.insert((repo(), PULL_REQUEST + number), change.of_issue(number));
}

fn push_fresh<T>(observed: &mut Observed<Vec<T>>, item: T) {
    if let Observed::Fresh(items) = observed {
        items.push(item);
    }
}

impl Built {
    /// Adds `pulls` on branches of an archon with `standing`, numbered from [`ARCHON_PULL_REQUEST`].
    fn with_archon_pulls(mut self, standing: Standing, pulls: &[ArchonPull]) -> Self {
        let archon = match standing {
            Standing::MayChange => "implement_in = [\"acme/app\"]\n",
            Standing::LostTheProject | Standing::LeftTheConfig => "",
        };
        let archons =
            DaemonConfig::parse(&format!("[projects.\"acme/app\"]\npath = \"/repo\"\n[archons.herald]\n{archon}"))
                .expect("config")
                .archons;
        self.config.archons = if standing == Standing::LeftTheConfig { Vec::new() } else { archons };
        for (number, archon_pull) in (ARCHON_PULL_REQUEST..).zip(pulls) {
            self.add_archon_pull(number, *archon_pull);
        }
        self
    }

    fn add_archon_pull(&mut self, number: u64, archon_pull: ArchonPull) {
        let ArchonPull { pull, waiting, mailed, terminal } = archon_pull;
        let issue = number - PULL_REQUEST;
        let branch = format!("herald/{number}");
        let checkout = Checkout {
            path: PathBuf::from(format!("/archons/herald/worktrees/{number}")),
            branch: branch.clone(),
            head: format!("sha-{issue}"),
            fingerprint: Some(fingerprint(issue)),
        };
        self.ledger.archon_worktrees.push(ArchonWorktree {
            repo: repo(),
            branch: branch.clone(),
            archon: "herald".to_owned(),
            path: checkout.path.clone(),
            fingerprint: fingerprint(issue),
        });
        if mailed {
            self.ledger.mailed_pull_requests.insert((repo(), number));
        }
        if let Some(status) = terminal {
            let case = Case { agent: Agent::Implement(status), ..Case::default() };
            self.snapshot.terminals.extend(case.terminal(issue));
        }
        record_attempts(&mut self.ledger, pull.attempts, issue);
        record_operator_change(&mut self.ledger, pull.operator, issue);
        let opened = open_pull_request(pull, issue, branch);
        let project = &mut self.snapshot.projects[0];
        if let Some(verdict) = opened.review_triage.clone() {
            let status = CommitStatus { verdict, target_url: String::new(), created_at_epoch_secs: 100 };
            let mut statuses = project.triage_statuses.as_ref().cloned().unwrap_or_default();
            statuses.insert(number, status);
            project.triage_statuses = Observed::Fresh(statuses);
        }
        push_fresh(&mut project.open_prs, opened);
        push_fresh(&mut project.checkouts, checkout.clone());
        let pull_request = PullRequestBranchState::Open;
        push_fresh(&mut project.worktrees, WorktreeState { worktree: checkout, pull_request, dirty: false });
        if waiting == Waiting::Comment {
            push_fresh(&mut project.comments, comment(number, CommentTarget::PullRequest(number)));
        }
    }
}

/// Returns the pull request whose archon `effect` tells that review triage sent the change back.
fn sent_back_to_an_archon(effect: &Effect) -> Option<u64> {
    let Effect::MailArchon { purpose, .. } = effect else {
        return None;
    };
    let is_told = match purpose {
        MessagePurpose::CiRepair { candidate, .. } => matches!(candidate.cause, RepairCause::SentBack(_)),
        MessagePurpose::Verdict(notice) => is_sent_back(&notice.status.verdict),
        MessagePurpose::Nudge(_)
        | MessagePurpose::Comments { .. }
        | MessagePurpose::StackSettled(_)
        | MessagePurpose::BranchUpdated(_)
        | MessagePurpose::Conflict(_)
        | MessagePurpose::SpecReview(_)
        | MessagePurpose::SpecDenied(_)
        | MessagePurpose::BoardMail(_)
        | MessagePurpose::ReviewOutcome(_)
        | MessagePurpose::Continue(_) => false,
    };
    is_told.then(|| purpose.pull_request()).flatten()
}

fn pull_request_of(stalled: &StalledRun) -> Option<u64> {
    match stalled.run.work {
        RunWork::PullRequest(number) => Some(number),
        RunWork::Issue(_) => None,
    }
}

/// Returns the pull request that `effect` would have a servitor work on.
fn handed_to_a_servitor(effect: &Effect) -> Option<u64> {
    match effect {
        Effect::LaunchAgent(launch) => match launch.as_ref() {
            LaunchIntent::CiRepair { candidate, .. } => Some(candidate.pr_number),
            LaunchIntent::ConflictRepair { conflict, .. } => Some(conflict.pr_number),
            LaunchIntent::Comments { batch, .. } => batch.work.pull_request(),
            LaunchIntent::Resume { stalled, .. } => pull_request_of(stalled),
            LaunchIntent::Replace(replacement) => pull_request_of(&replacement.stalled),
            LaunchIntent::Spec(_)
            | LaunchIntent::Implement(_)
            | LaunchIntent::HandOver { .. }
            | LaunchIntent::Review(_)
            | LaunchIntent::AfterReview { .. }
            | LaunchIntent::Respec { .. } => None,
        },
        Effect::MessageAgent { purpose, .. } => purpose.pull_request(),
        Effect::RemoveWorktree { .. }
        | Effect::MailArchon { .. }
        | Effect::PostMentionNotice(_)
        | Effect::MailLetter { .. }
        | Effect::ClaimIssue { .. }
        | Effect::RemoveIssueLabels { .. }
        | Effect::MoveIssueStage(_)
        | Effect::OfferIssue { .. }
        | Effect::TriageIssue { .. }
        | Effect::RecheckIssueQuestion { .. }
        | Effect::WithdrawIssueQuestion { .. }
        | Effect::DispatchTriage { .. }
        | Effect::JudgeReview { .. }
        | Effect::PostReviewVerdict { .. }
        | Effect::RecordPause { .. }
        | Effect::PostLintHold { .. }
        | Effect::RecordStackedBase { .. }
        | Effect::ChangePullRequestBase { .. }
        | Effect::ConcludeHandover
        | Effect::SkipComment { .. }
        | Effect::MergePullRequest { .. }
        | Effect::UpdatePullRequestBranch { .. }
        | Effect::NotifyReapprovalNeeded { .. }
        | Effect::RevertReadyStage { .. }
        | Effect::SendSpecToOperator { .. }
        | Effect::WithdrawSpec { .. }
        | Effect::HoldMessage(_)
        | Effect::StopAgent(_)
        | Effect::AskAboutStall { .. }
        | Effect::EndStall(_)
        | Effect::SendBackStalled { .. }
        | Effect::AdvanceReview(_)
        | Effect::CloseStrayReviewer { .. }
        | Effect::RecordUsageLimit(_) => None,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1_000))]

    #[test]
    fn no_servitor_gets_work_on_a_branch_an_archon_owns_even_after_the_archon_left_the_config(
        setting in setting(),
        standing in select(vec![Standing::MayChange, Standing::LostTheProject, Standing::LeftTheConfig]),
        pulls in proptest::collection::vec(archon_pull(), 1..4),
    ) {
        let built = setting.build().with_archon_pulls(standing, &pulls);
        let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
        let view = built.view(&diff, &overlay);
        for intent in DEFAULT_RECONCILERS.into_iter().flat_map(|reconciler| reconciler.reconcile(&view)) {
            let taken = handed_to_a_servitor(&intent.effect).filter(|number| *number >= ARCHON_PULL_REQUEST);
            prop_assert!(taken.is_none(), "{intent:?}");
            let mailed = matches!(intent.effect, Effect::MailArchon { .. });
            prop_assert!(!mailed || standing == Standing::MayChange, "{intent:?}");
        }
    }

    #[test]
    fn a_change_that_review_triage_sent_back_reaches_its_archon_once_per_head_while_attempts_are_left(
        setting in setting(),
        pulls in proptest::collection::vec(archon_pull(), 1..4),
    ) {
        let built = setting.build().with_archon_pulls(Standing::MayChange, &pulls);
        let (diff, overlay) = (WorldDiff::default(), PassOverlay::default());
        let view = built.view(&diff, &overlay);
        let intents: Vec<_> =
            DEFAULT_RECONCILERS.into_iter().flat_map(|reconciler| reconciler.reconcile(&view)).collect();
        for (number, archon_pull) in (ARCHON_PULL_REQUEST..).zip(&pulls) {
            let told = intents.iter().filter(|intent| sent_back_to_an_archon(&intent.effect) == Some(number)).count();
            let is_due = archon_pull.pull.verdict == Some(SENT_BACK) && archon_pull.pull.attempts == Attempts::Left;
            prop_assert!(told <= usize::from(is_due), "#{number} told {told} times: {intents:?}");
        }
    }
}

fn one(case: Case) -> Setting {
    Setting { cases: vec![case], ..Setting::default() }
}

/// Returns a pull request that review triage holds, and that the operator sent back before the pass.
fn sent_back_by_operator() -> Pull {
    let action = PullRequestAction::SendBack;
    let change = OperatorChange { action, applied_at: Some(NOW - 100), head: Head::Current, hand_over: HandOver::Due };
    Pull { verdict: Some("failure"), operator: Some(change), ..Pull::default() }
}

/// Returns a world whose claimed issue #1 has a pull request like `pull`, with a resting agent.
fn pulled(pull: Pull) -> Setting {
    one(Case { agent: Agent::Implement("idle"), pull: Some(pull), ..Case::default() })
}

/// Returns a world whose unclaimed issue #1 passes the filter and has a hand-opened pull request like `pull`, checked out
/// nowhere.
fn by_hand(pull: Pull) -> Setting {
    one(Case {
        stage: Stage::Ready,
        stored: Stored::Nothing,
        worktree: Worktree::Gone,
        pull: Some(Pull { body: Body::Missing, ..pull }),
        ..Case::default()
    })
}

/// Returns a world whose claimed issue #1 has `spec` from a resting spec agent.
fn specced(spec: Spec) -> Setting {
    let case = Case { spec, agent: Agent::Spec("done"), ..Case::default() };
    Setting { spec_stage: SpecStage::On, aeon: Aeon::Live, ..one(case) }
}

/// Returns the world of [`specced`] with an open pull request for issue #1, whose CI is unfinished.
fn specced_beside_a_pull_request(spec: Spec) -> Setting {
    let mut setting = specced(spec);
    setting.cases[0].pull = Some(Pull { ci: Ci::Unfinished, ..Pull::default() });
    setting
}

/// Returns a world whose claimed issue #1 has `review` of its change, with a resting implementing agent.
fn reviewed(review: Review) -> Setting {
    one(Case { agent: Agent::Implement("idle"), review: Some(review), ..Case::default() })
}

#[test]
fn every_action_the_property_judges_is_planned_in_some_world() {
    // Setup
    let offered = Case { stage: Stage::Triage, stored: Stored::Nothing, ..Case::default() };
    let failed = Pull { ci: Ci::Failed, verdict: None, ..Pull::default() };
    let conflicting = Pull { mergeable: Mergeability::Conflicting, ..Pull::default() };
    let settings = [
        (Action::Claim, one(offered)),
        (Action::RevertReady, one(Case { stage: Stage::Ready, marker: Marker::Stranger, ..offered })),
        (Action::HandOver, specced(Spec::Approved)),
        (Action::ReturnDenied, specced(Spec::Denied)),
        (
            Action::ReturnDenied,
            Setting { cases: vec![Case { spec: Spec::Denied, ..Case::default() }], ..specced(Spec::Denied) },
        ),
        (Action::AskReview, specced(Spec::WithAeon)),
        (Action::AskReview, Setting { aeon: Aeon::Unconfigured, ..specced(Spec::WithAeon) }),
        (Action::HandOver, specced_beside_a_pull_request(Spec::Approved)),
        (Action::ReturnDenied, specced_beside_a_pull_request(Spec::Denied)),
        (Action::AskReview, specced_beside_a_pull_request(Spec::WithAeon)),
        (Action::RepairCi, pulled(failed)),
        (Action::RepairCi, pulled(Pull { lints: Lints::Failed, ..Pull::default() })),
        (Action::RepairCi, by_hand(failed)),
        (Action::AnswerSendBack, pulled(Pull { verdict: Some(SENT_BACK), ..Pull::default() })),
        (
            Action::AnswerSendBack,
            one(Case { pull: Some(Pull { verdict: Some(SENT_BACK), ..Pull::default() }), ..Case::default() }),
        ),
        (Action::AnswerOperator, pulled(sent_back_by_operator())),
        (Action::AnswerOperator, one(Case { pull: Some(sent_back_by_operator()), ..Case::default() })),
        (Action::AnswerOperator, by_hand(sent_back_by_operator())),
        (Action::ResolveConflict, by_hand(conflicting)),
        (Action::PutLintHoldOnBoard, pulled(Pull { lints: Lints::Held, ..Pull::default() })),
        (Action::RepairCi, one(Case { pull: Some(failed), ..Case::default() })),
        (Action::ResolveConflict, pulled(conflicting)),
        (Action::ResolveConflict, one(Case { pull: Some(conflicting), ..Case::default() })),
        (Action::Merge, pulled(Pull::default())),
        (Action::Merge, pulled(Pull { tip: Tip::Behind, ..Pull::default() })),
        (
            Action::JudgeReview,
            Setting { review_runs: ReviewRuns::Daemon, ..pulled(Pull { verdict: None, ..Pull::default() }) },
        ),
        (
            Action::JudgeReview,
            Setting {
                review_runs: ReviewRuns::Daemon,
                ..pulled(Pull {
                    ci: Ci::Failed,
                    verdict: Some("failure"),
                    release: Some(HoldRelease::Approved),
                    ..Pull::default()
                })
            },
        ),
        (Action::DispatchTriage, Setting { forge: ForgeKind::Forgejo, ..pulled(failed) }),
        (
            Action::AnswerComments,
            one(Case { agent: Agent::Implement("idle"), waiting: Waiting::Comment, ..Case::default() }),
        ),
        (Action::AnswerComments, one(Case { waiting: Waiting::Comment, ..Case::default() })),
        (Action::StartReviewer, reviewed(Review::REQUESTED)),
        (Action::TellReviewOutcome, reviewed(Review { state: ReviewState::Reported, ..Review::REQUESTED })),
        (
            Action::TellReviewOutcome,
            one(Case { review: Some(Review { state: ReviewState::Skipped, ..Review::REQUESTED }), ..Case::default() }),
        ),
    ];

    for (expected, setting) in settings {
        // Execute
        let planned = planned(&setting);

        // Assert
        assert!(planned.iter().any(|planned| planned.action == expected), "{expected:?} in {setting:?}: {planned:?}");
        for planned in planned {
            assert!(planned.agrees(), "{planned:?} for {setting:?}");
        }
    }
}
