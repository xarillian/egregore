//! Primitive side effects emitted by reconcilers and idempotency keys tracked by the executor.

use std::path::PathBuf;

use crate::adversarial_review::{ChangeReview, ReviewId};
use crate::config::MergeMethod;
use crate::daemon::comment_handover::{
    CommentBatch, CommentSignature, SkipReason, comment_key, format_comment_message,
};
use crate::daemon::conflict_handover::{ConflictRepair, format_conflict_message};
use crate::daemon::mentions::MentionNotice;
use crate::daemon::merge_queue::{BranchUpdateNotice, format_branch_update_message, notice_key};
use crate::daemon::reconciler::{BoardMail, JudgementCause, VerdictNotice, format_verdict_message};
use crate::daemon::review_moves::{ReviewMove, ReviewOutcome};
use crate::daemon::roles::PoolEntry;
use crate::daemon::slots::HoldReason;
use crate::daemon::stall::{LabelledAgent, StallNotice, StallReport, UsageLimitPause, stall_key};
use crate::daemon::world::HoldRelease;
use crate::daemon::{CiRepairCandidate, DispatchPlan, FailedCheck, OperatorSendBack, RepairCause};
use crate::daemon_log::{CleanupReason, ClosedTerminal};
use crate::ports::{
    AgentWork, Approval, ArchonWorktree, Checkout, ClosedIssue, ClosedPullRequest, CommitStatus, ForgeComment,
    HeldMessage, IssueId, Letter, MergeBasis, OpenPullRequest, RepoId, SpecRuling, Stage, StallQuestion, StalledRun,
    StatusVerdict,
};
use crate::template::fill;
use crate::triage::review_rules::sent_back_findings;

/// What an effect the daemon applied did. With its subject and event it keys the effect in the ledger, which counts
/// and lists applied effects by kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EffectKind {
    /// An aeon terminal launched, or the daemon first saw it.
    AeonLaunch,
    /// The daemon sent the aeon a watch prompt.
    AeonWatch,
    /// An agent heard news from the board: an answer, a reply, a verdict, or, for the aeon, a question.
    BoardMail,
    /// An agent heard that the default branch was brought into its pull request.
    BranchUpdateNotice,
    /// A launch or claim episode on an issue, counted per issue.
    Claim,
    /// The daemon put a change that lints hold before the operator.
    LintHold,
    /// A forge comment handed to an agent or skipped.
    Comment,
    /// A conflict hand-over on a pull request's head, counted apart from its CI repairs.
    Conflict,
    /// The operator ended a harness's cooldown early.
    CooldownEnded,
    /// A specced issue reached its implementing agent.
    Handover,
    /// Issue triage asked the operator whether to start an issue, keyed by the text it judged.
    IssueQuestion,
    /// The first agent of a claim episode launched.
    Launch,
    /// An agent heard that the system stopped one of its processes because memory ran out.
    MemoryStop,
    /// The daemon told the operator that no agent took a mention.
    MentionNotice,
    Merge,
    Nudge,
    /// The daemon moved an issue that the operator added or started to the triage stage.
    OfferIssue,
    /// An agent took a pull request's head that the operator sent back, keyed by the operator's change.
    OperatorSendBack,
    /// A red default branch paused dispatch.
    Pause,
    /// The daemon told the maintainer that a branch update needs a fresh approval.
    ReapprovalNotice,
    /// A closed issue's labels were released.
    Release,
    RemoveWorktree,
    /// A reopened pull request moved its issue back to implementation.
    Reopen,
    /// A CI repair attempt on a pull request's head.
    Repair,
    /// The daemon logged that a CI repair waits out its delay on a pull request's head.
    RepairWait,
    /// A pull request closed unmerged and returned its issue to implementation, counted per pull request.
    Return,
    /// The daemon judged a pull request head, or last failed to.
    ReviewJudgement,
    /// The daemon logged why it could not post a review verdict it stored.
    ReviewPost,
    /// An agent took back a pull request's head that review triage sent back.
    SendBack,
    /// The daemon asked an aeon to review an issue's submitted spec.
    SpecReviewRequest,
    /// A denied spec went back to a spec agent.
    SpecReturn,
    /// A stacked pull request's agent heard how the pull request underneath ended.
    Stack,
    /// The daemon stopped a stalled agent.
    Stop,
    /// The daemon dispatched review triage for one pull request head.
    TriageDispatch,
    /// The daemon logged a failed triage workflow run, or that it cannot read a repository's runs.
    TriageRun,
    UpdateBranch,
    /// An agent paused at its harness's usage limit.
    UsageLimit,
}

/// Request sent to the aeon asking it to review a submitted spec before hand-over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecReviewRequest {
    pub repo: RepoId,
    pub issue_id: IssueId,
    pub title: String,
    pub episode: u64,
    pub revision: u32,
    /// Terminal address of the aeon asked. An aeon that starts later is asked again.
    pub aeon: String,
}

impl SpecReviewRequest {
    /// Returns the key that keeps one aeon from being asked twice about one revision.
    #[must_use]
    pub fn key(&self) -> EffectKey {
        let Self { repo, issue_id, episode, revision, aeon, .. } = self;
        spec_review_request_key(repo, issue_id, (*episode, *revision), aeon)
    }
}

/// Returns the key recording that `aeon` was asked about one revision, named by its episode and revision number.
#[must_use]
pub(crate) fn spec_review_request_key(
    repo: &RepoId,
    issue_id: &IssueId,
    (episode, revision): (u64, u32),
    aeon: &str,
) -> EffectKey {
    EffectKey {
        kind: EffectKind::SpecReviewRequest,
        subject: issue_subject(repo, issue_id),
        event: format!("episode {episode} revision {revision} to {aeon}"),
    }
}

/// Why no agent would act on the operator's verdict on a spec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WithdrawalCause {
    ClaimedAgain,
    /// The pass did not list the issue. The spec stays on the board while the tracker still has the issue open.
    Unlisted(IssueId),
}

/// Denied spec on its way back to a spec agent, which submits a new revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecDenial {
    pub repo: RepoId,
    pub issue_id: IssueId,
    pub episode: u64,
    pub revision: u32,
    pub ruling: SpecRuling,
}

/// How a denied spec reaches a spec agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecReturn {
    /// As a message to the agent that wrote it.
    Message,
    /// As the task of a new agent, because the one that wrote it is gone.
    Launch,
}

impl SpecDenial {
    /// Returns the key that keeps the denial from going `by` one route twice.
    #[must_use]
    pub fn key(&self, by: SpecReturn) -> EffectKey {
        let Self { episode, revision, .. } = self;
        let route = match by {
            SpecReturn::Message => "told",
            SpecReturn::Launch => "relaunched",
        };
        EffectKey {
            kind: EffectKind::SpecReturn,
            subject: issue_subject(&self.repo, &self.issue_id),
            event: format!("episode {episode} revision {revision} {route}"),
        }
    }

    /// Returns why the spec was denied, in words for the agent that revises it.
    #[must_use]
    pub fn reason(&self) -> &str {
        if self.ruling.reason.is_empty() { "They gave no reason." } else { &self.ruling.reason }
    }

    fn message(&self) -> String {
        let issue_id = self.issue_id.to_string();
        fill(
            SPEC_DENIED_MESSAGE,
            &[
                ("repo", &self.repo.to_string()),
                ("issue_id", &issue_id),
                ("issue_arg", &self.issue_id.command_arg()),
                ("by", &self.ruling.by),
                ("reason", self.reason()),
            ],
        )
    }
}

const SPEC_DENIED_MESSAGE: &str = include_str!("prompts/spec_denied_message.md").trim_ascii_end();

/// The single line that asks an agent to finish its step and end its turn.
pub const STOP_REQUEST_MESSAGE: &str = include_str!("prompts/stop_request_message.md").trim_ascii_end();
/// The single line that tells an agent that was asked to stop to continue.
pub const CONTINUE_MESSAGE: &str = include_str!("prompts/continue_message.md").trim_ascii_end();

/// Unique key preventing an effect from running twice for the same underlying event, including after restarts.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct EffectKey {
    pub kind: EffectKind,
    pub subject: String,
    pub event: String,
}

/// Event of an effect the daemon applied, and when (Unix epoch seconds).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedEffect {
    pub event: String,
    pub applied_at: u64,
    /// What the daemon recorded with the effect, such as why a judgement failed.
    pub detail: Option<String>,
}

/// Agent launch parameters for an issue's spec or implementation, or for CI repair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchIntent {
    /// Spec agent for a newly claimed issue.
    Spec(DispatchPlan),
    /// Implementing agent for a newly claimed issue.
    Implement(DispatchPlan),
    /// Implementing agent for a specced issue, started after closing its finished spec agents' terminals.
    HandOver { plan: DispatchPlan, spec_agents: Vec<String> },
    /// Spec agent for an issue whose spec was denied after the agent that wrote it was gone.
    Respec { plan: DispatchPlan, denial: Box<SpecDenial> },
    CiRepair {
        candidate: CiRepairCandidate,
        /// Existing checkout path of the PR's head branch, or `None` when a new worktree must be created.
        checkout: Option<PathBuf>,
        entry: PoolEntry,
    },
    /// Agent for new comments on a branch whose checkout has no live agent, started in that checkout.
    Comments { batch: CommentBatch, checkout: PathBuf, entry: PoolEntry },
    /// Agent resolving a pull request's conflicts with the default branch.
    ConflictRepair { conflict: ConflictRepair, entry: PoolEntry },
    /// The session of a stalled agent, continued in the `worktree` where the agent worked, on `branch`.
    Resume {
        stalled: Box<StalledRun>,
        work: AgentWork,
        title: String,
        issue: Option<IssueId>,
        worktree: PathBuf,
        branch: String,
        entry: PoolEntry,
    },
    /// New agent at the stage of a stalled one, which continues from the stalled agent's worktree and branch.
    Replace(Box<Replacement>),
    /// Reviewer of a change, in a copy of the reviewed commit.
    Review(Box<ReviewLaunch>),
    /// Implementing agent that goes on after `review`, because the agent that asked for the review is gone.
    AfterReview { plan: DispatchPlan, review: ReviewId },
}

/// Reviewer that starts on `review`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewLaunch {
    pub review: ChangeReview,
    /// The title of the issue.
    pub title: String,
    pub entry: PoolEntry,
}

/// New agent that takes over the work of a stalled one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replacement {
    pub stalled: StalledRun,
    pub work: ReplacedWork,
    /// What the operator wrote for the new agent.
    pub note: Option<String>,
}

/// The work a [`Replacement`] takes over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplacedWork {
    Issue {
        plan: Box<DispatchPlan>,
        /// The denial of the issue's spec, which a spec agent answers with a new revision.
        denial: Option<Box<SpecDenial>>,
    },
    PullRequest {
        pr: Box<OpenPullRequest>,
        issue: Option<IssueId>,
        /// Existing checkout of the pull request's branch, or `None` when a new worktree must be created.
        checkout: Option<PathBuf>,
        entry: Box<PoolEntry>,
    },
}

/// What a message to a live agent terminal is about. It carries everything the message text, its key, and its log line
/// need.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessagePurpose {
    CiRepair {
        candidate: Box<CiRepairCandidate>,
        /// What the agent ends each comment it posts with.
        signature: CommentSignature,
    },
    Nudge(Box<StallNotice>),
    Comments {
        batch: Box<CommentBatch>,
        /// What the agent ends each comment it posts with.
        signature: CommentSignature,
    },
    StackSettled(Box<StackSettlement>),
    BranchUpdated(Box<BranchUpdateNotice>),
    Conflict(Box<ConflictRepair>),
    SpecReview(Box<SpecReviewRequest>),
    SpecDenied(Box<SpecDenial>),
    Verdict(Box<VerdictNotice>),
    BoardMail(Box<BoardMail>),
    /// The agent was asked to stop, and the daemon polls again.
    Continue(Box<LabelledAgent>),
    /// The review that the agent asked for has ended.
    ReviewOutcome(Box<ReviewOutcome>),
}

impl MessagePurpose {
    /// Returns the single-line text the agent receives.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::CiRepair { candidate, signature } => format_ci_repair_message(candidate, signature),
            Self::Nudge(notice) => notice.nudge_message(),
            Self::Comments { batch, signature } => format_comment_message(batch, signature),
            Self::StackSettled(settlement) => format_stack_message(settlement),
            Self::BranchUpdated(notice) => format_branch_update_message(notice),
            Self::Conflict(conflict) => format_conflict_message(conflict),
            Self::SpecReview(request) => format_spec_review_request_message(request),
            Self::SpecDenied(denial) => denial.message(),
            Self::Verdict(notice) => format_verdict_message(notice),
            Self::BoardMail(mail) => mail.message(),
            Self::Continue(_) => CONTINUE_MESSAGE.to_owned(),
            Self::ReviewOutcome(outcome) => outcome.message(),
        }
    }

    /// Returns the repository the message is about.
    #[must_use]
    pub fn repo(&self) -> &RepoId {
        match self {
            Self::CiRepair { candidate, .. } => &candidate.repo,
            Self::Nudge(notice) => &notice.observation.agent.repo,
            Self::Comments { batch, .. } => &batch.repo,
            Self::StackSettled(settlement) => &settlement.repo,
            Self::BranchUpdated(notice) => &notice.repo,
            Self::Conflict(conflict) => &conflict.repo,
            Self::SpecReview(request) => &request.repo,
            Self::SpecDenied(denial) => &denial.repo,
            Self::Verdict(notice) => &notice.repo,
            Self::BoardMail(mail) => &mail.repo,
            Self::Continue(agent) => &agent.repo,
            Self::ReviewOutcome(outcome) => &outcome.review.id.change.repo,
        }
    }

    /// Returns the pull request the message is about, or `None` for a message about an issue or the agent itself.
    #[must_use]
    pub const fn pull_request(&self) -> Option<u64> {
        match self {
            Self::CiRepair { candidate, .. } => Some(candidate.pr_number),
            Self::Comments { batch, .. } => batch.work.pull_request(),
            Self::StackSettled(settlement) => Some(settlement.pr_number),
            Self::BranchUpdated(notice) => Some(notice.pr_number),
            Self::Conflict(conflict) => Some(conflict.pr_number),
            Self::Verdict(notice) => Some(notice.pr_number),
            Self::Nudge(_)
            | Self::SpecReview(_)
            | Self::SpecDenied(_)
            | Self::BoardMail(_)
            | Self::Continue(_)
            | Self::ReviewOutcome(_) => None,
        }
    }

    /// Returns the key that keeps the message from going out twice. Comments and board mail carry none, because the
    /// executor records one key per comment or letter, and neither do verdicts, because the ledger keeps the last
    /// verdict handed over per head, nor the request to continue, because the executor removes the stop request, nor the end
    /// of a review, because the ledger keeps who heard of it.
    fn key(&self) -> Option<EffectKey> {
        match self {
            Self::CiRepair { candidate, .. } => Some(repair_effect_key(candidate)),
            Self::Nudge(notice) => Some(stall_key(EffectKind::Nudge, &notice.observation, &notice.stall)),
            Self::Comments { .. } => None,
            Self::StackSettled(settlement) => Some(stack_handover_key(settlement)),
            Self::BranchUpdated(notice) => Some(notice_key(&notice.repo, notice.pr_number, &notice.old_head_sha)),
            Self::Conflict(conflict) => Some(conflict_key(conflict)),
            Self::SpecReview(request) => Some(request.key()),
            Self::SpecDenied(denial) => Some(denial.key(SpecReturn::Message)),

            Self::Verdict(_) | Self::BoardMail(_) | Self::Continue(_) | Self::ReviewOutcome(_) => None,
        }
    }

    /// Returns what tells the event behind the message from every other event, for a mailbox that takes each one once.
    #[must_use]
    pub fn event(&self) -> String {
        match self {
            Self::Comments { batch, .. } => {
                let keys = batch.keys().map(|key| format!("{} {}", key.subject, key.event));
                keys.collect::<Vec<_>>().join(", ")
            }
            Self::Verdict(notice) => {
                let VerdictNotice { repo, pr_number, head_sha, status } = notice.as_ref();
                let CommitStatus { verdict, created_at_epoch_secs, .. } = status;
                format!("verdict {repo}#{pr_number} {head_sha} {} at {created_at_epoch_secs}", verdict.state)
            }
            Self::CiRepair { .. }
            | Self::Nudge(_)
            | Self::StackSettled(_)
            | Self::BranchUpdated(_)
            | Self::Conflict(_)
            | Self::SpecReview(_)
            | Self::SpecDenied(_)
            | Self::BoardMail(_)
            | Self::Continue(_)
            | Self::ReviewOutcome(_) => self.key().map_or_else(
                || self.describe(),
                |EffectKey { kind, subject, event }| format!("{kind:?} {subject} {event}"),
            ),
        }
    }

    /// Returns what the message is about, such as `CI repair for pull request #145`.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::CiRepair { candidate, .. } => match candidate.cause {
                RepairCause::Check(_) => format!("CI repair for pull request #{}", candidate.pr_number),
                RepairCause::SentBack(_) => format!("review triage sending back pull request #{}", candidate.pr_number),
                RepairCause::SentBackByOperator(_) => {
                    format!("the operator sending back pull request #{}", candidate.pr_number)
                }
            },
            Self::Nudge(notice) => format!("a stall nudge ({})", notice.stall.event(&notice.observation)),
            Self::Comments { batch, .. } => {
                let count = batch.comments.len();
                let noun = if count == 1 { "comment" } else { "comments" };
                format!("{count} {noun} on {}", batch.work.describe())
            }
            Self::StackSettled(settlement) => {
                let ended = match settlement.outcome {
                    StackOutcome::Merged { .. } => "merge",
                    StackOutcome::Closed => "close",
                };
                format!(
                    "the {ended} of pull request #{} under pull request #{}",
                    settlement.underneath, settlement.pr_number
                )
            }
            Self::BranchUpdated(notice) => {
                format!("{} brought into pull request #{}", notice.default_branch, notice.pr_number)
            }
            Self::Conflict(conflict) => {
                format!("the conflict of pull request #{} with {}", conflict.pr_number, conflict.default_branch)
            }
            Self::SpecReview(req) => {
                format!("spec review for {} {}", req.repo, req.issue_id)
            }
            Self::SpecDenied(denial) => format!("the denial of the spec for {}", denial.issue_id),
            Self::Verdict(notice) => {
                format!("review triage verdict {} on pull request #{}", notice.status.verdict.state, notice.pr_number)
            }
            Self::BoardMail(mail) => mail.describe(),
            Self::Continue(_) => "the request to continue".to_owned(),
            Self::ReviewOutcome(outcome) => format!("the end of {}", outcome.review.id),
        }
    }
}

/// The pull request under a stacked pull request merged or closed, and the stacked one's agent has yet to hear of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackSettlement {
    pub repo: RepoId,
    pub pr_number: u64,
    pub head_ref: String,
    pub recorded_base: String,
    /// Number of the pull request whose head is `recorded_base`.
    pub underneath: u64,
    pub outcome: StackOutcome,
}

/// How the pull request under a stacked pull request ended. A merge names its commit and the base it merged into,
/// which the stacked pull request moves onto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StackOutcome {
    Merged { merge_commit_sha: String, new_base: String },
    Closed,
}

/// Pull request event that moves the stage of the issue it closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullRequestEvent {
    ClosedUnmerged,
    Reopened,
    /// The pull request is open, so the issue's work waits for review.
    AwaitsReview,
}

/// Stage to move an issue to because of an event on the pull request that closes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageMove {
    pub issue_id: IssueId,
    pub pr_number: u64,
    pub cause: PullRequestEvent,
    pub to: Stage,
}

/// Primitive port mutation executed by the daemon pass executor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    RemoveWorktree {
        worktree: Checkout,
        reason: CleanupReason,
        terminals: Vec<ClosedTerminal>,
    },
    LaunchAgent(Box<LaunchIntent>),
    MessageAgent {
        terminal: String,
        purpose: MessagePurpose,
    },
    /// Queues work on a pull request in the mailbox of the archon that owns its branch.
    MailArchon {
        owned: Box<ArchonWorktree>,
        purpose: MessagePurpose,
    },
    ClaimIssue {
        issue_id: IssueId,
    },
    RemoveIssueLabels {
        issue_id: IssueId,
        labels: Vec<String>,
    },
    MoveIssueStage(StageMove),
    /// Moves an issue that the operator added or started to the triage stage.
    OfferIssue {
        issue_id: IssueId,
    },
    /// Runs issue triage on an offered issue the daemon would launch now.
    TriageIssue {
        issue_id: IssueId,
    },
    /// Withdraws the operator's question in `thread` when the issue it is about has a new text.
    RecheckIssueQuestion {
        issue_id: IssueId,
        thread: String,
    },
    /// Withdraws the operator's question in `thread`, whose issue no longer waits for issue triage.
    WithdrawIssueQuestion {
        thread: String,
    },
    /// Asks the forge to run review triage on a pull request head whose CI concluded.
    DispatchTriage {
        pr_number: u64,
        head_sha: String,
    },
    /// Runs review triage on a pull request head on this machine, stores its verdict, and posts it.
    JudgeReview {
        pr_number: u64,
        head_sha: String,
        cause: JudgementCause,
    },
    /// Posts the stored review verdict on a head where the forge shows another one, or none.
    PostReviewVerdict {
        pr_number: u64,
        head_sha: String,
        verdict: StatusVerdict,
    },
    RecordPause {
        failed_run_url: String,
    },
    /// Puts a change that lints hold before the operator on the board.
    PostLintHold {
        pr_number: u64,
        head_sha: String,
        /// The `Lints` status description, which names the lints.
        description: String,
        report: Option<String>,
    },
    /// Replies in a thread that no agent took the operator's mention.
    PostMentionNotice(MentionNotice),
    /// Puts a reply that mentions an archon's work in the mailbox of the archon.
    MailLetter {
        owned: Box<ArchonWorktree>,
        letter: Letter,
    },
    RecordStackedBase {
        pr_number: u64,
        base_ref: String,
    },
    ChangePullRequestBase {
        pr_number: u64,
        underneath: u64,
        from: String,
        to: String,
    },
    /// Records a hand-over's key without telling any agent, because none works on the branch.
    ConcludeHandover,
    SkipComment {
        comment: ForgeComment,
        reason: SkipReason,
    },
    MergePullRequest {
        pr_number: u64,
        head_sha: String,
        method: MergeMethod,
        basis: MergeBasis,
    },
    UpdatePullRequestBranch {
        pr_number: u64,
        head_sha: String,
        default_tip: String,
        /// Whether `head_sha` was signed off by maintainer approval before the update.
        prior_approval: Approval,
    },
    /// Posts a comment noting that updating an approved branch created a new head that needs a fresh approval.
    NotifyReapprovalNeeded {
        pr_number: u64,
        old_head_sha: String,
        new_head_sha: String,
    },
    /// Reverts an issue moved to `Ready` by an unauthorized actor back to `target` and comments `note`.
    RevertReadyStage {
        issue_id: IssueId,
        actor: String,
        target: Stage,
        note: String,
    },
    /// Posts an issue's submitted spec on the board, because only the operator approves it: the project's `[spec] approval`
    /// says so, or this machine has no aeon.
    SendSpecToOperator {
        issue_id: IssueId,
    },
    /// Takes the spec in `thread` off the board, because its claim episode ended.
    WithdrawSpec {
        thread: String,
        cause: WithdrawalCause,
    },
    /// A message for an idle agent that waits for a slot on its harness.
    HoldMessage(HeldMessage),
    /// Stops a stalled agent's terminal and records the stall. Its work stays claimed.
    StopAgent(Box<StallReport>),
    /// Asks the operator on the board what becomes of a stalled agent's work.
    AskAboutStall {
        stalled: Box<StalledRun>,
        question: Box<StallQuestion>,
    },
    /// Ends a stall whose work no longer needs the agent, and withdraws its question.
    EndStall(Box<StalledRun>),
    /// Releases the issue of a stalled agent with a report, because the operator sent it back with `note`.
    SendBackStalled {
        stalled: Box<StalledRun>,
        issue_id: IssueId,
        note: String,
    },
    /// Takes a review of a change one step further.
    AdvanceReview(Box<ReviewMove>),
    /// Closes the reviewer in `terminal`, which no review names.
    CloseStrayReviewer {
        terminal: String,
    },
    /// Cools an agent's harness down until its usage limit resets, and logs the pause.
    RecordUsageLimit(Box<UsageLimitPause>),
}

/// Effect targeted at one repository with an optional idempotency key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Intent {
    pub repo: RepoId,
    pub key: Option<EffectKey>,
    pub effect: Effect,
}

impl Intent {
    /// Constructs a worktree-removal intent keyed by the worktree's head commit.
    #[must_use]
    pub fn remove_worktree(
        repo: RepoId,
        worktree: Checkout,
        reason: CleanupReason,
        terminals: Vec<ClosedTerminal>,
    ) -> Self {
        let key = EffectKey {
            kind: EffectKind::RemoveWorktree,
            subject: worktree.path.display().to_string(),
            event: format!("at {}", worktree.head),
        };
        Self { repo, key: Some(key), effect: Effect::RemoveWorktree { worktree, reason, terminals } }
    }

    /// Constructs a red-branch pause intent keyed by the failing default-branch CI run URL.
    #[must_use]
    pub fn record_pause(repo: RepoId, failed_run_url: String) -> Self {
        let key = EffectKey { kind: EffectKind::Pause, subject: repo.to_string(), event: failed_run_url.clone() };
        Self { repo, key: Some(key), effect: Effect::RecordPause { failed_run_url } }
    }

    /// Constructs a CI-repair launch intent keyed by pull request, head SHA, and attempt number.
    #[must_use]
    pub fn repair_ci(candidate: CiRepairCandidate, checkout: Option<PathBuf>, entry: PoolEntry) -> Self {
        let repo = candidate.repo.clone();
        let key = repair_effect_key(&candidate);
        Self {
            repo,
            key: Some(key),
            effect: Effect::LaunchAgent(Box::new(LaunchIntent::CiRepair { candidate, checkout, entry })),
        }
    }

    /// Constructs the intent sending `purpose`'s message to the agent in `terminal`, keyed as the purpose is.
    ///
    /// [`crate::daemon::slots::Slots::deliver`] builds it once the agent has a slot.
    #[must_use]
    pub(crate) fn message_agent(purpose: MessagePurpose, terminal: String) -> Self {
        Self { repo: purpose.repo().clone(), key: purpose.key(), effect: Effect::MessageAgent { terminal, purpose } }
    }

    /// Constructs the intent queueing `purpose`'s message for the archon that owns the pull request's branch in `owned`,
    /// keyed as the purpose is.
    #[must_use]
    pub(crate) fn mail_archon(purpose: MessagePurpose, owned: &ArchonWorktree) -> Self {
        let (repo, key) = (purpose.repo().clone(), purpose.key());
        Self { repo, key, effect: Effect::MailArchon { owned: Box::new(owned.clone()), purpose } }
    }

    /// Constructs the intent stopping an agent still stalled after its nudge, once per stall.
    #[must_use]
    pub fn stop_agent(report: StallReport) -> Self {
        let key = stall_key(EffectKind::Stop, &report.observation, &report.stall);
        Self {
            repo: report.observation.agent.repo.clone(),
            key: Some(key),
            effect: Effect::StopAgent(Box::new(report)),
        }
    }

    /// Constructs an intent that follows the stop of the agent in `stalled`. It carries no key, because the ledger keeps
    /// how far each stall got.
    pub(crate) fn follow_stall(stalled: &StalledRun, effect: Effect) -> Self {
        Self { repo: stalled.run.repo.clone(), key: None, effect }
    }

    /// Constructs the intent that takes a review one step further. It carries no key, because the ledger keeps where each
    /// review stands.
    #[must_use]
    pub fn advance_review(step: ReviewMove) -> Self {
        Self { repo: step.review.id.change.repo.clone(), key: None, effect: Effect::AdvanceReview(Box::new(step)) }
    }

    /// Constructs the intent starting a reviewer, unkeyed as [`Self::advance_review`] is.
    #[must_use]
    pub fn launch_reviewer(launch: ReviewLaunch) -> Self {
        let repo = launch.review.id.change.repo.clone();
        Self { repo, key: None, effect: Effect::LaunchAgent(Box::new(LaunchIntent::Review(Box::new(launch)))) }
    }

    /// Constructs the intent closing the reviewer in `terminal`, which no review names.
    #[must_use]
    pub fn close_stray_reviewer(repo: RepoId, terminal: String) -> Self {
        Self { repo, key: None, effect: Effect::CloseStrayReviewer { terminal } }
    }

    /// Constructs the intent recording an agent paused at its harness's usage limit, once per pause.
    #[must_use]
    pub fn record_usage_limit(pause: UsageLimitPause) -> Self {
        let key =
            EffectKey { kind: EffectKind::UsageLimit, subject: pause.agent.stall_subject(), event: pause.event() };
        Self { repo: pause.agent.repo.clone(), key: Some(key), effect: Effect::RecordUsageLimit(Box::new(pause)) }
    }

    /// Constructs a launch intent for the first agent of a claim episode, keyed by issue and episode.
    ///
    /// `launch` is a [`LaunchIntent::Spec`] or [`LaunchIntent::Implement`] for `issue_id`.
    #[must_use]
    pub fn launch_issue(repo: RepoId, issue_id: &IssueId, launch: LaunchIntent, episode: u64) -> Self {
        let key = episode_key(EffectKind::Launch, &repo, issue_id, episode);
        Self { repo, key: Some(key), effect: Effect::LaunchAgent(Box::new(launch)) }
    }

    /// Constructs the intent handing an approved spec to an implementing agent, once per claim episode.
    #[must_use]
    pub fn hand_over_spec(plan: DispatchPlan, spec_agents: Vec<String>, episode: u64) -> Self {
        let repo = plan.issue.repo.clone();
        let key = handover_key(&repo, &plan.issue.issue_id, episode);
        Self {
            repo,
            key: Some(key),
            effect: Effect::LaunchAgent(Box::new(LaunchIntent::HandOver { plan, spec_agents })),
        }
    }

    /// Constructs the intent starting a new spec agent on a denied spec, once per revision.
    #[must_use]
    pub fn respec(plan: DispatchPlan, denial: SpecDenial) -> Self {
        Self {
            repo: denial.repo.clone(),
            key: Some(denial.key(SpecReturn::Launch)),
            effect: Effect::LaunchAgent(Box::new(LaunchIntent::Respec { plan, denial: Box::new(denial) })),
        }
    }

    /// Constructs the unkeyed intent posting `issue_id`'s spec for the operator. The open thread keeps it from running
    /// twice.
    #[must_use]
    pub fn send_spec_to_operator(repo: RepoId, issue_id: IssueId) -> Self {
        Self { repo, key: None, effect: Effect::SendSpecToOperator { issue_id } }
    }

    /// Constructs an issue-claim intent keyed by issue and dispatch episode.
    #[must_use]
    pub fn claim_issue(repo: RepoId, issue_id: IssueId, episode: u64) -> Self {
        let key = episode_key(EffectKind::Claim, &repo, &issue_id, episode);
        Self { repo, key: Some(key), effect: Effect::ClaimIssue { issue_id } }
    }

    /// Constructs the intent moving `issue_id` to the triage stage, once for each time that the operator adds or starts it.
    /// `added_at` is in Unix epoch seconds.
    #[must_use]
    pub fn offer_issue(repo: RepoId, issue_id: IssueId, added_at: u64) -> Self {
        let subject = issue_subject(&repo, &issue_id);
        let key = EffectKey { kind: EffectKind::OfferIssue, subject, event: format!("added at {added_at}") };
        Self { repo, key: Some(key), effect: Effect::OfferIssue { issue_id } }
    }

    /// Constructs an unkeyed intent recording that `pr_number` is stacked on `base_ref`.
    #[must_use]
    pub fn record_stacked_base(repo: RepoId, pr_number: u64, base_ref: String) -> Self {
        Self { repo, key: None, effect: Effect::RecordStackedBase { pr_number, base_ref } }
    }

    /// Constructs an unkeyed intent moving a stacked pull request from its recorded base onto `new_base`.
    ///
    /// The reconciler emits it only while the pull request still targets its recorded base, so observation keeps it
    /// from running twice.
    #[must_use]
    pub fn change_stacked_base(settlement: &StackSettlement, new_base: &str) -> Self {
        Self {
            repo: settlement.repo.clone(),
            key: None,
            effect: Effect::ChangePullRequestBase {
                pr_number: settlement.pr_number,
                underneath: settlement.underneath,
                from: settlement.recorded_base.clone(),
                to: new_base.to_owned(),
            },
        }
    }

    /// Constructs the intent settling a stacked pull request's hand-over with no agent to tell, keyed as its message is
    /// so an agent started later never hears of it.
    #[must_use]
    pub fn conclude_stack_handover(settlement: &StackSettlement) -> Self {
        let key = stack_handover_key(settlement);
        Self { repo: settlement.repo.clone(), key: Some(key), effect: Effect::ConcludeHandover }
    }

    /// Constructs the intent putting the lints' hold on `pr_number` at `head_sha` before the operator, keyed by the
    /// head so one hold is put once.
    #[must_use]
    pub fn post_lint_hold(
        repo: RepoId,
        pr_number: u64,
        head_sha: String,
        description: String,
        report: Option<String>,
    ) -> Self {
        let key =
            EffectKey { kind: EffectKind::LintHold, subject: pr_subject(&repo, pr_number), event: head_sha.clone() };
        Self { repo, key: Some(key), effect: Effect::PostLintHold { pr_number, head_sha, description, report } }
    }

    /// Constructs the intent posting `notice`, keyed by the mentioned work and the reply.
    #[must_use]
    pub fn post_mention_notice(notice: MentionNotice) -> Self {
        Self { repo: notice.work.repo().clone(), key: Some(notice.key()), effect: Effect::PostMentionNotice(notice) }
    }

    /// Constructs the intent putting `letter` in the mailbox of the archon that owns the branch in `owned`. It carries no
    /// key, because the executor records one for each addressee of the letter.
    #[must_use]
    pub(crate) fn mail_letter(letter: Letter, owned: &ArchonWorktree) -> Self {
        Self {
            repo: owned.repo.clone(),
            key: None,
            effect: Effect::MailLetter { owned: Box::new(owned.clone()), letter },
        }
    }

    /// Constructs the intent merging `pr_number` while its head is `head_sha`, keyed by the head so a forge that still
    /// lists the merged pull request as open on the next pass is not asked twice.
    #[must_use]
    pub fn merge_pull_request(
        repo: RepoId,
        pr_number: u64,
        head_sha: String,
        method: MergeMethod,
        basis: MergeBasis,
    ) -> Self {
        let key = EffectKey { kind: EffectKind::Merge, subject: pr_subject(&repo, pr_number), event: head_sha.clone() };
        Self { repo, key: Some(key), effect: Effect::MergePullRequest { pr_number, head_sha, method, basis } }
    }

    /// Constructs the intent bringing the default branch at `default_tip` into `pr_number` at `head_sha`, keyed by
    /// both so the same update is asked for once.
    #[must_use]
    pub fn update_branch(
        repo: RepoId,
        pr_number: u64,
        head_sha: String,
        default_tip: String,
        prior_approval: Approval,
    ) -> Self {
        let key = EffectKey {
            kind: EffectKind::UpdateBranch,
            subject: pr_subject(&repo, pr_number),
            event: format!("{head_sha} onto {default_tip}"),
        };
        Self {
            repo,
            key: Some(key),
            effect: Effect::UpdatePullRequestBranch { pr_number, head_sha, default_tip, prior_approval },
        }
    }

    /// Constructs the intent posting a re-approval comment after updating an approved pull request branch.
    #[must_use]
    pub fn notify_reapproval_needed(repo: RepoId, pr_number: u64, old_head_sha: String, new_head_sha: String) -> Self {
        let key = EffectKey {
            kind: EffectKind::ReapprovalNotice,
            subject: pr_subject(&repo, pr_number),
            event: format!("{old_head_sha}->{new_head_sha}"),
        };
        Self { repo, key: Some(key), effect: Effect::NotifyReapprovalNeeded { pr_number, old_head_sha, new_head_sha } }
    }

    /// Constructs an unkeyed intent reverting an unauthorized move to `Ready`.
    ///
    /// It carries no key because once reverted, the issue leaves `Ready`; a repeat unauthorized move must be reverted
    /// again.
    #[must_use]
    pub fn revert_ready_stage(repo: RepoId, issue_id: IssueId, actor: String, target: Stage, note: String) -> Self {
        Self { repo, key: None, effect: Effect::RevertReadyStage { issue_id, actor, target, note } }
    }

    /// Constructs the intent settling a branch update with no agent to tell, keyed as its notice is.
    #[must_use]
    pub fn conclude_branch_update(notice: &BranchUpdateNotice) -> Self {
        let key = notice_key(&notice.repo, notice.pr_number, &notice.old_head_sha);
        Self { repo: notice.repo.clone(), key: Some(key), effect: Effect::ConcludeHandover }
    }

    /// Constructs the intent launching an agent for `conflict` in the checkout it names, or in a new worktree when
    /// it names none, keyed as its message is.
    #[must_use]
    pub fn repair_conflict(conflict: ConflictRepair, entry: PoolEntry) -> Self {
        let (repo, key) = (conflict.repo.clone(), conflict_key(&conflict));
        let launch = LaunchIntent::ConflictRepair { conflict, entry };
        Self { repo, key: Some(key), effect: Effect::LaunchAgent(Box::new(launch)) }
    }

    /// Constructs the intent launching an agent for `batch` in the existing `checkout` of its branch.
    ///
    /// It carries no key because the executor records one key per comment.
    #[must_use]
    pub fn launch_for_comments(batch: CommentBatch, checkout: PathBuf, entry: PoolEntry) -> Self {
        let repo = batch.repo.clone();
        let launch = LaunchIntent::Comments { batch, checkout, entry };
        Self { repo, key: None, effect: Effect::LaunchAgent(Box::new(launch)) }
    }

    /// Constructs the intent logging that the message `purpose` for `terminal` waits for a slot.
    ///
    /// It carries no key, so each pass logs the message again until it goes out.
    #[must_use]
    pub fn hold_message(terminal: &str, purpose: &MessagePurpose, reason: &HoldReason) -> Self {
        let held = HeldMessage { terminal: terminal.to_owned(), about: purpose.describe(), reason: reason.to_string() };
        Self { repo: purpose.repo().clone(), key: None, effect: Effect::HoldMessage(held) }
    }

    /// Constructs the intent logging a skipped comment, keyed by the comment so it is logged once.
    #[must_use]
    pub fn skip_comment(repo: RepoId, comment: ForgeComment, reason: SkipReason) -> Self {
        let key = comment_key(&repo, &comment);
        Self { repo, key: Some(key), effect: Effect::SkipComment { comment, reason } }
    }

    /// Constructs a closed-issue label release intent keyed by issue and close timestamp.
    #[must_use]
    pub fn release_issue(repo: RepoId, issue: ClosedIssue) -> Self {
        let key = EffectKey {
            kind: EffectKind::Release,
            subject: issue_subject(&repo, &issue.id),
            event: format!("closed at {}", issue.closed_at),
        };
        Self { repo, key: Some(key), effect: Effect::RemoveIssueLabels { issue_id: issue.id, labels: issue.labels } }
    }

    /// Constructs the intent moving `issue_id` to the backlog after `pr` closed unmerged, keyed by pull request and close
    /// timestamp.
    #[must_use]
    pub fn return_issue(repo: RepoId, issue_id: IssueId, pr: &ClosedPullRequest) -> Self {
        let key = EffectKey {
            kind: EffectKind::Return,
            subject: pr_subject(&repo, pr.number),
            event: format!("closed at {}", pr.closed_at_epoch_secs),
        };
        let cause = PullRequestEvent::ClosedUnmerged;
        let to = Stage::UnderSpecified;
        let effect = Effect::MoveIssueStage(StageMove { issue_id, pr_number: pr.number, cause, to });
        Self { repo, key: Some(key), effect }
    }

    /// Constructs the intent moving `issue_id` back to `InProgress` after pull request `pr_number` reopened, keyed by
    /// the count of `returns` the reopen undoes.
    ///
    /// Neither forge timestamps a reopen in its open pull request list, so the key names the latest return instead.
    #[must_use]
    pub fn reclaim_issue(repo: RepoId, issue_id: IssueId, pr_number: u64, returns: u64) -> Self {
        let key = EffectKey {
            kind: EffectKind::Reopen,
            subject: pr_subject(&repo, pr_number),
            event: format!("after return {returns}"),
        };
        let effect = Effect::MoveIssueStage(StageMove {
            issue_id,
            pr_number,
            cause: PullRequestEvent::Reopened,
            to: Stage::InProgress,
        });
        Self { repo, key: Some(key), effect }
    }

    /// Constructs the unkeyed intent moving `issue_id` to `InReview` while pull request `pr_number` is open.
    ///
    /// It carries no key because it fires only while the issue is in progress, so the move itself ends it.
    #[must_use]
    pub fn review_issue(repo: RepoId, issue_id: IssueId, pr_number: u64) -> Self {
        let cause = PullRequestEvent::AwaitsReview;
        let effect = Effect::MoveIssueStage(StageMove { issue_id, pr_number, cause, to: Stage::InReview });
        Self { repo, key: None, effect }
    }

    /// Constructs a review triage dispatch for `pr_number`'s head, keyed by that head.
    #[must_use]
    pub fn dispatch_triage(repo: RepoId, pr_number: u64, head_sha: String) -> Self {
        let key = EffectKey {
            kind: EffectKind::TriageDispatch,
            subject: pr_subject(&repo, pr_number),
            event: head_sha.clone(),
        };
        Self { repo, key: Some(key), effect: Effect::DispatchTriage { pr_number, head_sha } }
    }

    /// Constructs the intent judging `pr_number`'s head, keyed by that head and what released a hold on it, so the
    /// decision model answers once about a head.
    #[must_use]
    pub fn judge_review(repo: RepoId, pr_number: u64, head_sha: String, cause: JudgementCause) -> Self {
        let event = match cause {
            JudgementCause::CiPassed => head_sha.clone(),
            JudgementCause::Released(HoldRelease::Approved) => format!("{head_sha} approved"),
            JudgementCause::Released(HoldRelease::Labelled) => format!("{head_sha} labelled"),
        };
        let key = EffectKey { kind: EffectKind::ReviewJudgement, subject: pr_subject(&repo, pr_number), event };
        Self { repo, key: Some(key), effect: Effect::JudgeReview { pr_number, head_sha, cause } }
    }

    /// Constructs the unkeyed intent posting `verdict` on `pr_number`'s head.
    ///
    /// It carries no key because the post ends it: the next pass reads the status back. A failed post is tried again.
    #[must_use]
    pub fn post_review_verdict(repo: RepoId, pr_number: u64, head_sha: String, verdict: StatusVerdict) -> Self {
        Self { repo, key: None, effect: Effect::PostReviewVerdict { pr_number, head_sha, verdict } }
    }

    /// Constructs the unkeyed intent triaging the offered issue `issue_id`.
    ///
    /// It carries no key because triage moves the issue on: a pass claims an issue that passes, and a failing one leaves
    /// the daemon's view. An issue offered again is triaged again.
    #[must_use]
    pub fn triage_issue(repo: RepoId, issue_id: IssueId) -> Self {
        Self { repo, key: None, effect: Effect::TriageIssue { issue_id } }
    }
}

/// Returns the key recording that issue triage asked the operator about `issue_id` while its text had `text_digest`.
#[must_use]
pub fn issue_question_key(repo: &RepoId, issue_id: &IssueId, text_digest: u64) -> EffectKey {
    let event = format!("text {text_digest:016x}");
    EffectKey { kind: EffectKind::IssueQuestion, subject: issue_subject(repo, issue_id), event }
}

/// Returns the key recording that `issue_id`'s spec from claim `episode` reached an implementing agent.
#[must_use]
pub fn handover_key(repo: &RepoId, issue_id: &IssueId, episode: u64) -> EffectKey {
    episode_key(EffectKind::Handover, repo, issue_id, episode)
}

/// Returns the key of the `kind` effect on `issue_id` in claim `episode`.
#[must_use]
pub fn episode_key(kind: EffectKind, repo: &RepoId, issue_id: &IssueId, episode: u64) -> EffectKey {
    EffectKey { kind, subject: issue_subject(repo, issue_id), event: format!("episode {episode}") }
}

/// Reads the head a branch update created back from the event of an [`EffectKind::ReapprovalNotice`] key.
#[must_use]
pub fn reapproval_new_head(event: &str) -> Option<&str> {
    event.split_once("->").map(|(_, new_head)| new_head)
}

/// Returns the key recording that the daemon logged failed triage run `run_id` in `repo`.
#[must_use]
pub fn triage_run_key(repo: &RepoId, run_id: u64) -> EffectKey {
    EffectKey { kind: EffectKind::TriageRun, subject: repo.to_string(), event: format!("run {run_id}") }
}

/// Returns the key recording that the daemon logged that it cannot report failed triage runs in `repo`.
#[must_use]
pub fn triage_runs_unsupported_key(repo: &RepoId) -> EffectKey {
    EffectKey { kind: EffectKind::TriageRun, subject: repo.to_string(), event: "unsupported".to_owned() }
}

/// Returns the key recording that the daemon logged the wait before a CI repair of `head_sha` on pull request `number`.
#[must_use]
pub fn repair_wait_key(repo: &RepoId, number: u64, head_sha: &str) -> EffectKey {
    EffectKey { kind: EffectKind::RepairWait, subject: pr_subject(repo, number), event: head_sha.to_owned() }
}

/// Returns the key recording when the daemon last failed to judge `head_sha`.
#[must_use]
pub fn failed_judgement_key(repo: &RepoId, pr_number: u64, head_sha: &str) -> EffectKey {
    EffectKey {
        kind: EffectKind::ReviewJudgement,
        subject: pr_subject(repo, pr_number),
        event: format!("{head_sha} failed"),
    }
}

/// Returns the key recording that the daemon logged `reason`, why it could not post the review verdict on `head_sha`.
#[must_use]
pub fn failed_review_post_key(repo: &RepoId, pr_number: u64, head_sha: &str, reason: &str) -> EffectKey {
    EffectKey {
        kind: EffectKind::ReviewPost,
        subject: pr_subject(repo, pr_number),
        event: format!("{head_sha}: {reason}"),
    }
}

/// Formats `repo` and `issue_id` as the ledger subject string for issue-scoped effects.
#[must_use]
pub fn issue_subject(repo: &RepoId, issue_id: &IssueId) -> String {
    format!("{repo} {issue_id}")
}

/// Formats `repo` and pull request `number` as the ledger subject string for pull-request-scoped effects.
#[must_use]
pub fn pr_subject(repo: &RepoId, number: u64) -> String {
    format!("{repo} pull request {number}")
}

/// Formats the message sent to an implementing agent when its pull request's CI fails, or when review triage or the
/// operator sends the change back. Only a send-back asks for a comment, so only that one shows `signature`.
#[must_use]
pub fn format_ci_repair_message(candidate: &CiRepairCandidate, signature: &CommentSignature) -> String {
    let (repo, pr_number) = (candidate.repo.to_string(), candidate.pr_number.to_string());
    let pull_request = [
        ("repo", repo.as_str()),
        ("pr_number", &pr_number),
        ("head_sha", &candidate.head_sha),
        ("head_ref", &candidate.head_ref),
    ];
    let filled = |template, cause: &[(&str, &str)]| fill(template, &[&pull_request, cause].concat());
    match &candidate.cause {
        RepairCause::Check(FailedCheck { workflow_name, run_url, lints, .. }) => {
            let failed_run = if run_url.is_empty() {
                String::new()
            } else {
                format!(" {}", fill(CI_REPAIR_FAILED_RUN, &[("run_url", run_url)]))
            };
            match lints {
                Some(lints) => {
                    filled(LINT_REPAIR_MESSAGE, &[("failed_run", &failed_run), ("findings", &lints.findings())])
                }
                None => filled(CI_REPAIR_MESSAGE, &[("workflow_name", workflow_name), ("failed_run", &failed_run)]),
            }
        }
        RepairCause::SentBack(verdict) => {
            let signature = signature.in_code_block();
            filled(SENT_BACK_MESSAGE, &[("findings", sent_back_findings(verdict)), ("agent_marker", &signature)])
        }
        RepairCause::SentBackByOperator(sent) => {
            let signature = signature.in_code_block();
            filled(OPERATOR_SENT_BACK_MESSAGE, &[("findings", sent.findings()), ("agent_marker", &signature)])
        }
    }
}

const CI_REPAIR_MESSAGE: &str = include_str!("prompts/ci_repair_message.md").trim_ascii_end();
const LINT_REPAIR_MESSAGE: &str = include_str!("prompts/lint_repair_message.md").trim_ascii_end();
const SENT_BACK_MESSAGE: &str = include_str!("prompts/sent_back_message.md").trim_ascii_end();
const OPERATOR_SENT_BACK_MESSAGE: &str = include_str!("prompts/operator_sent_back_message.md").trim_ascii_end();
const CI_REPAIR_FAILED_RUN: &str = include_str!("prompts/ci_repair_failed_run.md").trim_ascii_end();

/// Formats the single-line message telling a stacked pull request's agent how the pull request underneath ended.
#[must_use]
pub fn format_stack_message(settlement: &StackSettlement) -> String {
    let StackSettlement { repo, pr_number, head_ref, recorded_base, underneath, outcome } = settlement;
    let (repo, underneath, pr_number) = (repo.to_string(), underneath.to_string(), pr_number.to_string());
    match outcome {
        StackOutcome::Merged { merge_commit_sha, new_base } => fill(
            STACK_MERGED_MESSAGE,
            &[
                ("repo", &repo),
                ("underneath", &underneath),
                ("pr_number", &pr_number),
                ("merge_commit_sha", merge_commit_sha),
                ("new_base", new_base),
                ("head_ref", head_ref),
            ],
        ),
        StackOutcome::Closed => fill(
            STACK_CLOSED_MESSAGE,
            &[
                ("repo", &repo),
                ("underneath", &underneath),
                ("pr_number", &pr_number),
                ("recorded_base", recorded_base),
            ],
        ),
    }
}

const STACK_MERGED_MESSAGE: &str = include_str!("prompts/stack_merged_message.md").trim_ascii_end();
const STACK_CLOSED_MESSAGE: &str = include_str!("prompts/stack_closed_message.md").trim_ascii_end();

/// Formats the single-line message asking the aeon to review a submitted spec.
fn format_spec_review_request_message(request: &SpecReviewRequest) -> String {
    fill(
        SPEC_REVIEW_REQUEST_MESSAGE,
        &[
            ("repo", &request.repo.to_string()),
            ("issue_id", &request.issue_id.to_string()),
            ("episode", &request.episode.to_string()),
            ("issue_arg", &request.issue_id.command_arg()),
            ("title", &request.title),
        ],
    )
}

const SPEC_REVIEW_REQUEST_MESSAGE: &str = include_str!("prompts/spec_review_request_message.md").trim_ascii_end();

/// Names the event, not only the base, so a pull request underneath that closes and later merges hands over twice.
fn stack_handover_key(settlement: &StackSettlement) -> EffectKey {
    let ended = match settlement.outcome {
        StackOutcome::Merged { .. } => "merged",
        StackOutcome::Closed => "closed",
    };
    EffectKey {
        kind: EffectKind::Stack,
        subject: pr_subject(&settlement.repo, settlement.pr_number),
        event: format!("base {}: pull request {} {ended}", settlement.recorded_base, settlement.underneath),
    }
}

fn repair_effect_key(candidate: &CiRepairCandidate) -> EffectKey {
    let subject = pr_subject(&candidate.repo, candidate.pr_number);
    match &candidate.cause {
        RepairCause::Check(_) => EffectKey {
            kind: EffectKind::Repair,
            subject,
            event: format!("{} attempt {}", candidate.head_sha, candidate.attempt),
        },
        // Key by the head alone, so the applied effects on the pull request are its sent-back heads that an agent got.
        RepairCause::SentBack(_) => {
            EffectKey { kind: EffectKind::SendBack, subject, event: candidate.head_sha.clone() }
        }
        RepairCause::SentBackByOperator(OperatorSendBack { change, .. }) => {
            operator_send_back_key(&candidate.repo, candidate.pr_number, *change)
        }
    }
}

/// Returns the key recording that an agent took the operator's send-back `change` of pull request `number`.
#[must_use]
pub fn operator_send_back_key(repo: &RepoId, number: u64, change: u64) -> EffectKey {
    EffectKey { kind: EffectKind::OperatorSendBack, subject: pr_subject(repo, number), event: change.to_string() }
}

fn conflict_key(conflict: &ConflictRepair) -> EffectKey {
    EffectKey {
        kind: EffectKind::Conflict,
        subject: conflict_subject(&conflict.repo, conflict.pr_number, &conflict.head_sha),
        event: format!("attempt {}", conflict.attempt),
    }
}

/// Formats the ledger subject of the conflict hand-overs on pull request `pr_number` at `head_sha`, so counting
/// effects of kind [`EffectKind::Conflict`] under it counts that head's attempts.
#[must_use]
pub fn conflict_subject(repo: &RepoId, pr_number: u64, head_sha: &str) -> String {
    format!("{} at {head_sha}", pr_subject(repo, pr_number))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{Intent, MessagePurpose, SpecReviewRequest, StackOutcome, StackSettlement, format_stack_message};
    use crate::config::ForgeKind;
    use crate::daemon::comment_handover::{AgentMarker, BranchWork, CommentBatch, CommentSignature};
    use crate::daemon::conflict_handover::ConflictRepair;
    use crate::daemon::merge_queue::BranchUpdateNotice;
    use crate::daemon::reconciler::VerdictNotice;
    use crate::daemon::repair_fingerprint::RepairFingerprint;
    use crate::daemon::roles::Role;
    use crate::daemon::world::testing::ci_verdict;
    use crate::daemon::{CiRepairCandidate, DaemonConfig, FailedCheck, RepairCause};
    use crate::fingerprint::Fingerprint;
    use crate::ports::{CommentKind, CommentTarget, CommitStatus, ForgeComment, IssueId, RepoId};

    fn settlement(outcome: StackOutcome) -> StackSettlement {
        StackSettlement {
            repo: RepoId::parse("acme/app").expect("repo"),
            pr_number: 105,
            head_ref: "egregore/issue-105".to_owned(),
            recorded_base: "egregore/issue-87".to_owned(),
            underneath: 87,
            outcome,
        }
    }

    #[test]
    fn a_merged_base_message_names_both_pull_requests_the_merge_commit_and_the_new_base() {
        let merged = StackOutcome::Merged { merge_commit_sha: "abc123".to_owned(), new_base: "main".to_owned() };

        let message = format_stack_message(&settlement(merged));

        assert_eq!(
            message,
            "acme/app pull request #87, the base of your pull request #105, merged as abc123. Pull request #105 now \
             targets `main`. Work you held for #87 can go on. egregore will bring `main` into your branch \
             `egregore/issue-105`, or ask you to resolve conflicts if it cannot."
        );
    }

    #[test]
    fn a_closed_base_message_says_it_closed_unmerged_and_names_the_unchanged_base() {
        let message = format_stack_message(&settlement(StackOutcome::Closed));

        assert_eq!(
            message,
            "acme/app pull request #87, the base of your pull request #105, closed without merging. Pull request #105 \
             still targets `egregore/issue-87`."
        );
    }

    fn candidate(run_url: &str) -> CiRepairCandidate {
        CiRepairCandidate {
            cause: RepairCause::Check(FailedCheck {
                workflow_name: "CI".to_owned(),
                run_url: run_url.to_owned(),
                run_id: None,
                failed_at_epoch_secs: 100,
                failing_since_epoch_secs: 100,
                lints: None,
            }),
            repo: RepoId::parse("acme/app").expect("repo"),
            pr_number: 47,
            title: "Fix CI".to_owned(),
            head_sha: "deadbeef".to_owned(),
            head_ref: "egregore/47-fix".to_owned(),
            attempt: 1,
            fingerprint: RepairFingerprint::Stored(Fingerprint::parse("tst-abc123").expect("fingerprint")),
            issue: None,
        }
    }

    fn repair_message(candidate: CiRepairCandidate) -> MessagePurpose {
        let signature = CommentSignature::new("", None, AgentMarker::for_pull_request(47));
        MessagePurpose::CiRepair { candidate: Box::new(candidate), signature }
    }

    #[test]
    fn ci_repair_message_names_pr_sha_workflow_link_and_stays_single_line() {
        let with_url = repair_message(candidate("https://ci.example/runs/9")).message();
        assert!(!with_url.contains('\n'), "{with_url}");
        assert!(with_url.contains("CI workflow `CI` failed on acme/app pull request #47 at deadbeef."), "{with_url}");
        assert!(with_url.contains("Failed run: https://ci.example/runs/9."), "{with_url}");
        assert!(with_url.contains("on branch `egregore/47-fix`"), "{with_url}");

        let without_url = repair_message(candidate("")).message();
        assert!(!without_url.contains("Failed run"), "{without_url}");
        assert!(!with_url.contains("{{") && !without_url.contains("{{"), "{with_url}\n{without_url}");
    }

    fn spec_review() -> MessagePurpose {
        MessagePurpose::SpecReview(Box::new(SpecReviewRequest {
            repo: RepoId::parse("acme/app").expect("repo"),
            issue_id: IssueId::GitHub(21),
            title: "Add a {{title}} flag".to_owned(),
            episode: 2,
            revision: 1,
            aeon: "t-aeon".to_owned(),
        }))
    }

    #[test]
    fn a_spec_review_request_names_the_issue_and_the_commands_take_its_bare_number() {
        // Execute
        let message = spec_review().message();

        // Assert
        assert!(!message.contains('\n'), "{message}");
        assert_eq!(
            message,
            "Spec submitted for acme/app #21 (Add a {{title}} flag, episode 2). No implementing agent starts until it is \
             approved. Follow your Spec review duty: check the spec against the acceptance criteria and Decided \
             section, the design documents of acme/app, and everything the issue's purpose needs. It may go beyond \
             the acceptance criteria when the purpose or the design needs it and the spec says why. In the checkout \
             of acme/app, run `egregore spec review 21 --approve` if it passes. If it does not, run \
             `egregore spec review 21 --revise <file>` with the whole corrected spec, which counts as your approval \
             too, or `egregore spec review 21 --deny \"<reason>\"`. With `[spec] approval = \"both\"`, your approval \
             puts the spec on the board, and implementation starts when the operator approves it too. Only when the \
             choice is the operator's to make, run `egregore divine post --spec 21 \"<why>\"` instead."
        );
    }

    #[test]
    fn repair_ci_and_message_ci_repair_share_the_same_effect_key() {
        let c = candidate("https://ci.example/runs/9");
        let entry = DaemonConfig::parse("[harnesses.claude]\ndaytime_slots = 1\nnighttime_slots = 1\n")
            .expect("config")
            .role_pool(&Role::Implementation)
            .remove(0);
        let launched = Intent::repair_ci(c.clone(), None, entry);
        let messaged = Intent::message_agent(repair_message(c), "t1".to_owned());
        assert_eq!(launched.key, messaged.key);
    }

    fn comments(count: u64) -> MessagePurpose {
        let comment = |id| ForgeComment {
            id,
            kind: CommentKind::Comment,
            target: CommentTarget::PullRequest(12),
            author: "xarillian".to_owned(),
            author_can_write: true,
            body: String::new(),
            url: String::new(),
            created_at_epoch_secs: 0,
            location: None,
        };
        let batch = CommentBatch {
            repo: RepoId::parse("acme/app").expect("repo"),
            branch: "egregore/issue-86".to_owned(),
            work: BranchWork::Issue { issue: IssueId::GitHub(86), pull_request: Some(12) },
            title: String::new(),
            comments: (1..=count).map(comment).collect(),
            fingerprint: Fingerprint::parse("tst-abc123").expect("fingerprint"),
        };
        let signature = CommentSignature::new("", None, batch.work.marker());
        MessagePurpose::Comments { batch: Box::new(batch), signature }
    }

    fn verdict(pr_number: u64, state: &str, created_at_epoch_secs: u64) -> MessagePurpose {
        MessagePurpose::Verdict(Box::new(VerdictNotice {
            repo: RepoId::parse("acme/app").expect("repo"),
            pr_number,
            head_sha: "deadbeef".to_owned(),
            status: CommitStatus {
                verdict: ci_verdict(state, "Classifier held diff"),
                target_url: String::new(),
                created_at_epoch_secs,
            },
        }))
    }

    #[test]
    fn a_message_names_the_pull_request_it_is_about_and_a_spec_review_names_none() {
        // Setup
        let purposes = [
            repair_message(candidate("")),
            comments(1),
            MessagePurpose::StackSettled(Box::new(settlement(StackOutcome::Closed))),
            verdict(8, "failure", 900),
            spec_review(),
        ];

        // Execute
        let numbers = purposes.map(|purpose| purpose.pull_request());

        // Assert
        assert_eq!(numbers, [Some(47), Some(12), Some(105), Some(8), None]);
        assert_eq!(BranchWork::PullRequest(47).pull_request(), Some(47));
    }

    #[test]
    fn a_mailbox_tells_every_event_from_the_others_and_knows_one_that_it_already_took() {
        // Setup
        let second_attempt = CiRepairCandidate { attempt: 2, ..candidate("") };
        let purposes = [
            repair_message(candidate("")),
            repair_message(second_attempt),
            comments(1),
            comments(2),
            MessagePurpose::StackSettled(Box::new(settlement(StackOutcome::Closed))),
            verdict(8, "failure", 900),
            verdict(8, "success", 900),
            verdict(8, "failure", 901),
            verdict(9, "failure", 900),
        ];

        // Execute
        let events: BTreeSet<String> = purposes.iter().map(MessagePurpose::event).collect();
        let repeated = verdict(8, "failure", 900).event();

        // Assert
        assert_eq!(events.len(), purposes.len(), "{events:?}");
        assert!(events.contains(&repeated), "{repeated} in {events:?}");
    }

    #[test]
    fn a_message_purpose_reads_as_what_a_held_message_is_about() {
        let merged = StackOutcome::Merged { merge_commit_sha: "abc123".to_owned(), new_base: "main".to_owned() };
        let about = |purpose: MessagePurpose| purpose.describe();

        assert_eq!(about(repair_message(candidate(""))), "CI repair for pull request #47");
        assert_eq!(about(comments(1)), "1 comment on pull request #12 and issue #86");
        assert_eq!(about(comments(2)), "2 comments on pull request #12 and issue #86");
        assert_eq!(
            about(MessagePurpose::StackSettled(Box::new(settlement(merged)))),
            "the merge of pull request #87 under pull request #105"
        );
        assert_eq!(
            about(MessagePurpose::StackSettled(Box::new(settlement(StackOutcome::Closed)))),
            "the close of pull request #87 under pull request #105"
        );
        let repo = RepoId::parse("acme/app").expect("repo");
        let notice = BranchUpdateNotice {
            repo: repo.clone(),
            forge: ForgeKind::GitHub,
            pr_number: 7,
            head_ref: "egregore/issue-7".to_owned(),
            default_branch: "main".to_owned(),
            old_head_sha: "old".to_owned(),
            new_head_sha: "new".to_owned(),
        };
        assert_eq!(about(MessagePurpose::BranchUpdated(Box::new(notice))), "main brought into pull request #7");
        let conflict = ConflictRepair {
            repo,
            pr_number: 7,
            title: "Fix 7".to_owned(),
            head_sha: "sha-7".to_owned(),
            head_ref: "egregore/issue-7".to_owned(),
            default_branch: "main".to_owned(),
            default_tip: "tip".to_owned(),
            checkout: None,
            attempt: 1,
            fingerprint: RepairFingerprint::Stored(Fingerprint::parse("tst-abc123").expect("fingerprint")),
            issue: None,
        };
        assert_eq!(about(MessagePurpose::Conflict(Box::new(conflict))), "the conflict of pull request #7 with main");
    }
}
