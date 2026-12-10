//! Events the daemon writes to its log as it acts, so a maintainer can follow the factory from one terminal.

use std::path::Path;

use crate::config::{MergeMethod, TriageOnFail};
use crate::daemon::WaitReason;
use crate::daemon::comment_handover::{CommentBatch, SkipReason};
use crate::daemon::conflict_handover::ConflictRepair;
use crate::daemon::effect::{PullRequestEvent, SpecReviewBypass};
use crate::daemon::merge_queue::BranchUpdateNotice;
use crate::daemon::roles::Role;
use crate::daemon::stall::{StallNotice, StallReport, UsageLimitPause};
use crate::daemon::world::{AgentStatusChange, LabelChange, LabelSubject, PrCiChange, PrHeadMoved, PrOpened};
use crate::environment::missing_table_notice;
use crate::error::Error;
use crate::labels::Priority;
use crate::ports::{
    AgentStage, FailedTriageRun, ForgeComment, HeadCi, HeldMessage, IssueId, IssueTransition, LabelChangeKind,
    OpenPullRequest, RepoId, SpecReviewOutcome, Stage, StatusVerdict,
};
use crate::triage::IssueTriageOutcome;

/// One action, outcome, or observed change of a daemon pass, written as one line of `daemon.log`.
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
    DemiurgeLaunched {
        address: &'a str,
        harness: &'a str,
        model: &'a str,
        effort: &'a str,
    },
    DemiurgeModelRateLimited {
        harness: &'a str,
        model: &'a str,
        cooldown_ends_at: u64,
        reason: &'a str,
    },
    DemiurgeUnavailable {
        reason: &'a str,
    },
    /// An agent is about to launch with the baseline alone because its role has no `[agents.<role>]` configuration.
    RoleWithoutContext {
        /// The project whose manifest lacks the table, or `None` for a demiurge outside every project.
        repo: Option<&'a RepoId>,
        role: Role,
    },
    DemiurgeWatchPrompted {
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
    DecisionAnsweredFromChannel {
        id: u64,
        repo: &'a RepoId,
        issue_id: &'a IssueId,
        channel: &'a str,
    },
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

impl DaemonEvent<'_> {
    /// Returns the event as one line of text, writing each time in it with `local_time` from Unix epoch seconds.
    #[must_use]
    pub fn describe(&self, local_time: &dyn Fn(u64) -> String) -> String {
        self.sentences(local_time).join(" ")
    }

    /// Returns the event's sentences, each on one line. Only a pass end has more than one.
    #[must_use]
    pub fn sentences(&self, local_time: &dyn Fn(u64) -> String) -> Vec<String> {
        let text = match self {
            Self::PassStarted { projects } => describe_pass_start(projects),
            Self::PassFinished { tally, took_secs, next_pass_at, outlook } => {
                return pass_end_sentences(*tally, *took_secs, next_pass_at.map(local_time), outlook);
            }
            Self::PassFailed { took_secs, next_pass_at } => {
                describe_pass_failure(*took_secs, next_pass_at.map(local_time))
            }
            Self::AgentLaunched { repo, issue_id, title, priority, stage, agent } => format!(
                "Launched {}{} \"{title}\" ({}) {}.",
                launch_role(*stage),
                issue_ref(repo, issue_id),
                priority.name().unwrap_or("no priority"),
                describe_agent(agent)
            ),
            Self::SpecHandedOver { repo, issue_id, closed, agent } => {
                let closed = match closed {
                    [] => String::new(),
                    addresses => format!(", closing spec agent terminal {},", addresses.join(", ")),
                };
                format!(
                    "Handed the spec of {}{closed} to an implementing agent {}.",
                    issue_ref(repo, issue_id),
                    describe_agent(agent)
                )
            }
            Self::SpecSubmitted { repo, issue_id, episode, commit } => format!(
                "Spec submitted for {} in claim episode {episode}, written against {commit}.",
                issue_ref(repo, issue_id)
            ),
            Self::SpecBlocked { repo, issue_id, reason } => {
                format!("Spec agent sent {} back to under-specified: {reason}", issue_ref(repo, issue_id))
            }
            Self::IssueResolved { repo, issue_id, episode } => format!(
                "Closed {} as already solved (egregore:duplicate) in claim episode {episode}.",
                issue_ref(repo, issue_id)
            ),
            Self::RepairLaunched { repo, pr_number, failed_run_url, agent } => format!(
                "Repairing {repo} pull request #{pr_number}, whose CI failed in {failed_run_url}, {}.",
                describe_agent(agent)
            ),
            Self::RepairMessaged { repo, pr_number, terminal, workflow_name, failed_run_url } => {
                if failed_run_url.is_empty() {
                    format!("Told terminal {terminal} that {workflow_name} failed on {repo} pull request #{pr_number}.")
                } else {
                    format!(
                        "Told terminal {terminal} that {workflow_name} failed on {repo} pull request #{pr_number} in \
                         {failed_run_url}."
                    )
                }
            }
            Self::VerdictHandedOver { repo, pr_number, terminal, verdict } => format!(
                "Told terminal {terminal} that review triage on {repo} pull request #{pr_number} is now {}",
                verdict.describe()
            ),
            Self::MessageHeld { repo, held } => format!(
                "Held a message for terminal {} on {repo}: {}, because {}.",
                held.terminal, held.about, held.reason
            ),
            Self::AgentNudged { notice } => notice.summary(),
            Self::AgentStopped { report } => report.summary(&local_time(report.nudged_at)),
            Self::AgentPausedAtUsageLimit { pause, cooldown_ends_at } => {
                describe_usage_limit_pause(pause, *cooldown_ends_at, local_time)
            }
            Self::TabNotNamed { agent, reason } => {
                format!("Herdr tab of terminal {} ({}) is not named yet: {reason}.", agent.address, agent.name)
            }
            Self::TabNamed { address, name } => format!("Named the Herdr tab of terminal {address} {name}."),
            Self::PullRequestBaseChanged { repo, pr_number, underneath, from, to } => format!(
                "Moved {repo} pull request #{pr_number} from {from} onto {to} because pull request #{underneath} under \
                 it merged."
            ),
            Self::StackedBaseMessaged { repo, pr_number, underneath, terminal, merged } => {
                let ended =
                    merged.map_or_else(|| "closed without merging".to_owned(), |sha| format!("merged as {sha}"));
                format!(
                    "Told terminal {terminal} that {repo} pull request #{underneath} under pull request #{pr_number} {ended}."
                )
            }
            Self::CommentsMessaged { batch, terminal } => {
                format!("Handed {} to terminal {terminal}: {}.", describe_batch(batch), batch_links(batch))
            }
            Self::CommentsLaunched { batch, agent } => format!(
                "Handed {} to a new agent {}: {}.",
                describe_batch(batch),
                describe_agent(agent),
                batch_links(batch)
            ),
            Self::CommentSkipped { repo, comment, reason } => describe_skipped_comment(repo, comment, *reason),
            Self::PullRequestMerged { repo, pr_number, head_sha, method, default_branch } => format!(
                "Merged {repo} pull request #{pr_number} at {head_sha} by {} because review triage passed on a head \
                 built on the tip of {default_branch}.",
                method.as_str()
            ),
            Self::BranchUpdated { repo, pr_number, head_sha, default_branch, default_tip } => format!(
                "Brought {default_branch} at {default_tip} into {repo} pull request #{pr_number} at {head_sha} because \
                 the pull request fell behind it. It merges once CI and review triage pass on its new head."
            ),
            Self::MergeDeferred { repo, pr_number, head_sha, step } => format!(
                "Left {repo} pull request #{pr_number} for the next pass because its branch moved past {head_sha} \
                 before the {}.",
                step.describe()
            ),
            Self::BranchUpdateMessaged { notice, terminal } => format!(
                "Told terminal {terminal} that {} came into {} pull request #{}, moving its head from {} to {}.",
                notice.default_branch, notice.repo, notice.pr_number, notice.old_head_sha, notice.new_head_sha
            ),
            Self::ConflictMessaged { conflict, terminal } => {
                format!("Told terminal {terminal} that {}.", describe_conflict(conflict))
            }
            Self::ConflictLaunched { conflict, agent } => {
                format!("Launched an agent {} because {}.", describe_agent(agent), describe_conflict(conflict))
            }
            Self::WorktreeRemoved { worktree, branch, reason, closed } => format!(
                "Removed worktree {} (branch {branch}) because {}, closing {}.",
                worktree.display(),
                reason.describe(),
                describe_closed_list(closed)
            ),
            Self::TerminalCloseFailed { terminal, worktree, closed, error } => {
                let already = if closed.is_empty() {
                    String::new()
                } else {
                    format!(" Already closed: {}.", describe_closed_list(closed))
                };
                format!(
                    "Could not close {} in worktree {}: {error}. Leaving the worktree in place.{already}",
                    terminal.describe(),
                    worktree.display()
                )
            }
            Self::IssueClaimed { repo, issue_id, transition } => describe_claim(&issue_ref(repo, issue_id), transition),
            Self::IssueReleased { repo, issue_id, removed } => {
                format!("Released closed {}: removed {}.", issue_ref(repo, issue_id), removed.join(", "))
            }
            Self::IssueMoved { repo, issue_id, pr_number, cause, transition } => {
                describe_move(&issue_ref(repo, issue_id), *pr_number, *cause, transition)
            }
            Self::IssueTriaged { repo, issue_id, outcome, on_fail } => {
                describe_triage(&issue_ref(repo, issue_id), outcome, *on_fail)
            }
            Self::IssueWaiting { repo, issue_id, title, reason } => {
                format!("Waiting: {} \"{title}\": {reason}.", issue_ref(repo, issue_id))
            }
            Self::LaunchWaiting { repo, work, reason } => format!("Waiting: {work} on {repo}: {reason}."),
            Self::ProjectPaused { repo, failed_run_url } => {
                format!(
                    "Paused dispatch, merges, and branch updates in {repo} because its default branch CI failed in {failed_run_url}."
                )
            }
            Self::IssueSkipped { repo, issue_id, marked_ready_by } => format!(
                "Skipped {} because {marked_ready_by}, not the maintainer, moved it to ready.",
                issue_ref(repo, issue_id)
            ),
            Self::IssueStageReverted { repo, issue_id, actor, target } => format!(
                "Reverted {} to {} because {actor}, not the maintainer, moved it to ready.",
                issue_ref(repo, issue_id),
                target.as_str()
            ),
            Self::ReapprovalNotified { repo, pr_number, new_head_sha } => format!(
                "Commented on {repo} pull request #{pr_number} that {} needs a fresh maintainer approval after branch update.",
                short_sha(new_head_sha)
            ),
            Self::HarnessRateLimited { harness, cooldown_ends_at, reason } => {
                format!("Rate-limited {harness} until {}: {reason}", local_time(*cooldown_ends_at))
            }
            Self::CallFailed { repo, call, error } => match repo {
                Some(repo) => format!("{call} failed for {repo}: {error}"),
                None => format!("{call} failed: {error}"),
            },
            Self::ReconcilerSkipped { reconciler, repo, call, error } => match repo {
                Some(repo) => format!("Skipping {reconciler} for {repo} this pass: {call} failed: {error}"),
                None => format!("Skipping {reconciler} this pass: {call} failed: {error}"),
            },
            Self::SourceFailed { repo, call, error } => {
                format!("Skipping {repo} ({call}) this pass: {error}")
            }
            Self::LabelChanged { repo, change } => describe_label_change(repo, change),
            Self::IssueUnlisted { repo, issue } => {
                format!("{} is no longer listed among open egregore issues.", issue_key_ref(repo, issue))
            }
            Self::PrOpened { opened } => describe_pr_opened(opened),
            Self::PrHeadMoved { moved } => format!(
                "Pull request #{} moved from {} to {}.",
                moved.pr_number,
                short_sha(&moved.from),
                short_sha(&moved.to)
            ),
            Self::CiChanged { repo, change, previous } => {
                let now = format!(
                    "CI on {repo} pull request #{} at {} is now {}",
                    change.pr_number,
                    short_sha(&change.head_sha),
                    change.current.describe()
                );
                match previous {
                    Some(previous) => format!("{now} (was {}).", HeadCi::describe_key(previous)),
                    None => format!("{now}."),
                }
            }
            Self::TriageChanged { repo, pr_number, verdict } => {
                format!("Review triage on {repo} pull request #{pr_number} is now {}", verdict.describe())
            }
            Self::AgentStateChanged { change } => describe_agent_change(change),
            Self::TriageRunFailed { repo, run, pr, error, verdict } => {
                describe_failed_triage_run(repo, run, pr, &local_time(run.created_at_epoch_secs), *error, *verdict)
            }
            Self::TriageRunsUnsupported { repo } => {
                format!("{repo} is on GitLab, where the daemon does not report failed triage runs.")
            }
            Self::DemiurgeLaunched { address, harness, model, effort } => {
                let effort_note = if effort.is_empty() { String::new() } else { format!(", effort {effort}") };
                format!("Launched demiurge in terminal {address} with {harness}, model {model}{effort_note}.")
            }
            Self::DemiurgeModelRateLimited { harness, model, cooldown_ends_at, reason } => format!(
                "Rate-limited demiurge model {harness}/{model} until {}: {reason}",
                local_time(*cooldown_ends_at)
            ),
            Self::DemiurgeUnavailable { reason } => format!("Could not launch demiurge this pass: {reason}"),
            Self::RoleWithoutContext { repo, role } => describe_role_without_context(*repo, *role),
            Self::DemiurgeWatchPrompted { address, watch } => {
                format!("Sent demiurge terminal {address} watch prompt {watch}.")
            }
            Self::SpecReviewRequested { repo, issue_id, episode, terminal } => format!(
                "Asked demiurge terminal {terminal} to review the spec of {} (episode {episode}).",
                issue_ref(repo, issue_id)
            ),
            Self::SpecReviewed { repo, issue_id, episode, outcome } => {
                format!("Demiurge {} the spec of {} (episode {episode}).", outcome.as_str(), issue_ref(repo, issue_id))
            }
            Self::SpecHandoverBypassedReview { repo, issue_id, bypass } => format!(
                "Handed over {} without demiurge spec review ({}).",
                issue_ref(repo, issue_id),
                bypass.describe()
            ),
            Self::DecisionAnsweredFromChannel { id, repo, issue_id, channel } => {
                format!("Answered decision #{id} on {} via {channel}.", issue_ref(repo, issue_id))
            }
        };
        vec![one_line(&text)]
    }
}

impl QueueStep {
    const fn describe(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::BranchUpdate => "branch update",
        }
    }
}

impl ClosedTerminal {
    fn describe(&self) -> String {
        let stage = self.stage.as_deref().map(|stage| format!("{stage} ")).unwrap_or_default();
        let sigil = self.sigil.as_deref().map(|sigil| format!(" ({sigil})")).unwrap_or_default();
        format!("{stage}agent terminal {}{sigil}", self.address)
    }
}

fn describe_closed_list(closed: &[ClosedTerminal]) -> String {
    match closed {
        [] => "no agent terminals".to_owned(),
        [only] => only.describe(),
        [init @ .., last] => {
            let init: Vec<String> = init.iter().map(ClosedTerminal::describe).collect();
            let separator = if init.len() > 1 { ", and " } else { " and " };
            format!("{}{separator}{}", init.join(", "), last.describe())
        }
    }
}

impl CleanupReason {
    const fn describe(self) -> &'static str {
        match self {
            Self::PullRequestMerged => "its pull request merged",
            Self::PullRequestClosed => "its pull request was closed",
            Self::IssueResolved => "its issue was closed as already solved",
        }
    }
}

fn describe_pass_start(projects: &[RepoId]) -> String {
    if projects.is_empty() {
        return "Pass started with no projects to poll.".to_owned();
    }
    let names: Vec<String> = projects.iter().map(ToString::to_string).collect();
    format!("Pass started, polling {}.", names.join(", "))
}

fn pass_end_sentences(
    tally: PassTally,
    took_secs: u64,
    next_pass_at: Option<String>,
    outlook: &[String],
) -> Vec<String> {
    let PassTally { launched, repaired, cleaned, paused, rate_limited, active } = tally;
    let counts = format!(
        "Pass complete in {took_secs}s: {launched} launched, {repaired} repaired, {cleaned} cleaned, {paused} paused \
         (default branch red), {rate_limited} rate-limited, {active} active."
    );
    let next = next_pass_at.map_or_else(|| "No next pass.".to_owned(), |at| format!("Next pass by {at}."));
    std::iter::once(counts).chain(outlook.iter().cloned()).chain([next]).map(|sentence| one_line(&sentence)).collect()
}

fn describe_pass_failure(took_secs: u64, next_pass_at: Option<String>) -> String {
    let next = next_pass_at.map_or_else(|| "Stopping.".to_owned(), |at| format!("Next pass by {at}."));
    format!("Pass failed in {took_secs}s. {next}")
}

const fn launch_role(stage: AgentStage) -> &'static str {
    match stage {
        AgentStage::Spec => "a spec agent for ",
        AgentStage::Implement | AgentStage::Repair => "",
    }
}

fn describe_agent(agent: &AgentTerminal) -> String {
    let AgentTerminal { address, name, harness, model, effort, branch } = agent;
    format!("in terminal {address} ({name}) with {harness}, model {model}, effort {effort}, on branch {branch}")
}

fn describe_batch(batch: &CommentBatch) -> String {
    let count = match batch.comments.len() {
        1 => "1 comment".to_owned(),
        n => format!("{n} comments"),
    };
    format!("{count} on {} {}", batch.repo, batch.work.describe())
}

fn batch_links(batch: &CommentBatch) -> String {
    let links: Vec<&str> = batch.comments.iter().map(|comment| comment.url.as_str()).collect();
    links.join(", ")
}

fn describe_conflict(conflict: &ConflictRepair) -> String {
    let ConflictRepair { repo, pr_number, default_branch, default_tip, attempt, .. } = conflict;
    format!("{repo} pull request #{pr_number} conflicts with {default_branch} at {default_tip} (attempt {attempt})")
}

fn describe_skipped_comment(repo: &RepoId, comment: &ForgeComment, reason: SkipReason) -> String {
    let skipped = format!("Skipped comment {} on {repo} {}", comment.url, comment.target);
    match reason {
        SkipReason::NoWriteAccess => format!("{skipped} by {}, who lacks write access.", comment.author),
        SkipReason::OwnComment => format!("{skipped} because it is the agent's own comment."),
        SkipReason::NotFactoryWork => format!("{skipped} because its work carries no fingerprint."),
    }
}

fn describe_claim(issue: &str, transition: &IssueTransition) -> String {
    match transition {
        IssueTransition::Labels { removed, added } => {
            format!("Relabelled {issue}: {}.", describe_labels(removed, added))
        }
        IssueTransition::State { to } => format!("Moved {issue} to {to}."),
    }
}

fn describe_move(issue: &str, pr_number: u64, cause: PullRequestEvent, transition: &IssueTransition) -> String {
    let event = match cause {
        PullRequestEvent::ClosedUnmerged => "closed without merging",
        PullRequestEvent::Reopened => "reopened",
        PullRequestEvent::AwaitsReview => "waits for review",
    };
    let because = format!("because pull request #{pr_number} {event}");
    match transition {
        IssueTransition::Labels { removed, added } => {
            format!("Relabelled {issue} {because}: {}.", describe_labels(removed, added))
        }
        IssueTransition::State { to } => format!("Moved {issue} to {to} {because}."),
    }
}

fn describe_triage(issue: &str, outcome: &IssueTriageOutcome, on_fail: TriageOnFail) -> String {
    match outcome {
        IssueTriageOutcome::Ready => format!("Issue triage passed {issue}."),
        IssueTriageOutcome::NotReady(reasons) => {
            let reasons = one_line(&reasons.join("; "));
            if on_fail.is_silent() {
                format!("Issue triage failed {issue} and changed nothing on it: {reasons}.")
            } else if on_fail.moves() {
                format!("Issue triage sent {issue} back to the maintainer: {reasons}.")
            } else {
                format!("Issue triage held {issue} where it is and commented: {reasons}.")
            }
        }
    }
}

fn describe_labels(removed: &[String], added: &[String]) -> String {
    let removed = format!("removed {}", removed.join(", "));
    if added.is_empty() { removed } else { format!("{removed}, added {}", added.join(", ")) }
}

/// Joins a GitHub or GitLab number to its repository as `owner/repo#12`, and a Linear identifier as `owner/repo OPS-7`.
fn issue_ref(repo: &RepoId, issue_id: &IssueId) -> String {
    issue_key_ref(repo, &issue_id.to_string())
}

/// Joins an issue's display form to its repository the way [`issue_ref`] does: only GitHub and GitLab forms start with
/// `#`.
fn issue_key_ref(repo: &RepoId, issue: &str) -> String {
    if issue.starts_with('#') { format!("{repo}{issue}") } else { format!("{repo} {issue}") }
}

fn describe_label_change(repo: &RepoId, change: &LabelChange) -> String {
    let subject = match &change.subject {
        LabelSubject::Issue(issue_id) => issue_ref(repo, issue_id),
        LabelSubject::PullRequest(number) => format!("{repo} pull request #{number}"),
    };
    let verb = match change.change {
        LabelChangeKind::Added => "added",
        LabelChangeKind::Removed => "removed",
    };
    let actor = change.actor.as_ref().map_or_else(String::new, |actor| format!(" by {actor}"));
    format!("{subject}: {} {verb}{actor}.", change.label)
}

fn describe_agent_change(change: &AgentStatusChange) -> String {
    let context: Vec<&str> = [change.stage.as_deref(), change.work.as_deref()].into_iter().flatten().collect();
    let context = if context.is_empty() { String::new() } else { format!(" ({})", context.join(", ")) };
    let agent = format!("Agent in terminal {}{context}", change.address);
    match (change.state.as_str(), change.message.as_deref()) {
        ("idle", _) => format!("{agent} went idle."),
        ("done", _) => format!("{agent} is done."),
        ("error", Some(message)) => format!("{agent} hit an error: {message}"),
        ("error", None) => format!("{agent} hit an error."),
        (state, _) => format!("{agent} is now {state}."),
    }
}

fn describe_usage_limit_pause(
    pause: &UsageLimitPause,
    cooldown_ends_at: u64,
    local_time: &dyn Fn(u64) -> String,
) -> String {
    let agent = &pause.agent;
    let paused = format!(
        "Agent in terminal {} ({}, {}) is paused at {}'s usage limit",
        agent.terminal,
        agent.stage.as_str(),
        agent.work,
        agent.harness
    );
    match pause.limit.resets_at {
        Some(at) => format!("{paused} until {}.", local_time(at)),
        None => format!(
            "{paused} and shows no reset time, so {} cools down until {}.",
            agent.harness,
            local_time(cooldown_ends_at)
        ),
    }
}

fn describe_failed_triage_run(
    repo: &RepoId,
    run: &FailedTriageRun,
    pr: &OpenPullRequest,
    created_at: &str,
    error: Option<&str>,
    verdict: Option<&StatusVerdict>,
) -> String {
    let failed =
        format!("Review triage on {repo} pull request #{} failed in {} (created {created_at})", pr.number, run.url);
    let failed = match error {
        Some(error) => format!("{failed}: {}", one_line(error)),
        None => failed,
    };
    let stop = if failed.ends_with('.') { "" } else { "." };
    match verdict {
        Some(verdict) => format!(
            "{failed}{stop} The Review triage status on this head ({}) may not have taken full effect.",
            verdict.describe()
        ),
        None => format!("{failed}{stop}"),
    }
}

fn describe_pr_opened(opened: &PrOpened) -> String {
    let PrOpened { pr_number, head_ref, head_sha, issue } = opened;
    let head = short_sha(head_sha);
    match issue {
        Some(issue) => format!("Pull request #{pr_number} ({head_ref}) opened at {head} for #{issue}."),
        None => format!("Pull request #{pr_number} ({head_ref}) opened at {head}."),
    }
}

fn short_sha(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

fn describe_role_without_context(repo: Option<&RepoId>, role: Role) -> String {
    match repo {
        Some(repo) => format!("{role} agents in {repo} get only the baseline: {}", missing_table_notice(role)),
        None => format!(
            "The {role} gets only the baseline: no project holds the daemon's directory, so no manifest names its \
             [agents.{role}]."
        ),
    }
}

/// Keeps one event per line when an error or a harness reason spans several.
fn one_line(text: &str) -> String {
    text.lines().map(str::trim).filter(|line| !line.is_empty()).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use crate::fingerprint::Fingerprint;
    use std::path::Path;

    use super::{AgentTerminal, CleanupReason, ClosedTerminal, DaemonEvent, PassTally, QueueStep};
    use crate::config::{MergeMethod, TriageOnFail};
    use crate::daemon::WaitReason;
    use crate::daemon::comment_handover::{BranchWork, CommentBatch, SkipReason};
    use crate::daemon::conflict_handover::ConflictRepair;
    use crate::daemon::effect::PullRequestEvent;
    use crate::daemon::merge_queue::BranchUpdateNotice;
    use crate::daemon::roles::Role;
    use crate::daemon::slots::{HoldReason, SkippedEntry};
    use crate::daemon::stall::{LabelledAgent, UsageLimitPause, Work};
    use crate::daemon::world::{
        AgentStatusChange, CiBaseline, LabelChange, LabelSubject, PrCiChange, PrHeadMoved, PrOpened,
    };
    use crate::error::Error;
    use crate::labels::Priority;
    use crate::ports::{
        AgentStage, CiFailure, CommentKind, CommentTarget, FailedTriageRun, ForgeComment, HeadCi, HeldMessage, IssueId,
        IssueTransition, LabelChangeKind, Mergeability, OpenPullRequest, RepoId, StatusVerdict, UsageLimit,
    };
    use crate::triage::IssueTriageOutcome;

    fn repo(slug: &str) -> RepoId {
        RepoId::parse(slug).expect("slug")
    }

    fn describe(event: &DaemonEvent<'_>) -> String {
        event.describe(&|secs| format!("<{secs}>"))
    }

    fn agent() -> AgentTerminal {
        AgentTerminal {
            address: "t42".to_owned(),
            name: "issue-11".to_owned(),
            harness: "claude".to_owned(),
            model: "opus".to_owned(),
            effort: "high".to_owned(),
            branch: "egregore/issue-11".to_owned(),
        }
    }

    #[test]
    fn a_pass_start_names_each_project_it_polls() {
        let projects = [repo("acme/green"), repo("acme/red")];

        assert_eq!(
            describe(&DaemonEvent::PassStarted { projects: &projects }),
            "Pass started, polling acme/green, acme/red."
        );
        assert_eq!(describe(&DaemonEvent::PassStarted { projects: &[] }), "Pass started with no projects to poll.");
    }

    #[test]
    fn a_role_without_context_names_the_project_the_role_and_the_silencing_key() {
        let green = repo("acme/green");

        let in_project = describe(&DaemonEvent::RoleWithoutContext { repo: Some(&green), role: Role::Implementation });
        let outside = describe(&DaemonEvent::RoleWithoutContext { repo: None, role: Role::Demiurge });

        assert_eq!(
            in_project,
            "implementation agents in acme/green get only the baseline: .agents/egregore.toml has no \
             [agents.implementation]. Set no_context = true there to silence this."
        );
        assert!(outside.contains("demiurge") && outside.contains("no project"), "{outside}");
    }

    #[test]
    fn a_pass_end_keeps_the_counts_and_adds_its_duration_and_the_next_pass() {
        let tally = PassTally { launched: 1, repaired: 2, cleaned: 3, paused: 4, rate_limited: 5, active: 6 };

        let looping = DaemonEvent::PassFinished { tally, took_secs: 7, next_pass_at: Some(300), outlook: &[] };
        let once = DaemonEvent::PassFinished { tally, took_secs: 0, next_pass_at: None, outlook: &[] };

        assert_eq!(
            describe(&looping),
            "Pass complete in 7s: 1 launched, 2 repaired, 3 cleaned, 4 paused (default branch red), 5 rate-limited, 6 \
             active. Next pass by <300>."
        );
        assert!(describe(&once).ends_with("6 active. No next pass."), "{}", describe(&once));
    }

    #[test]
    fn a_pass_end_puts_its_outlook_between_the_counts_and_the_next_pass_and_describes_as_one_line() {
        let tally = PassTally { launched: 0, repaired: 0, cleaned: 0, paused: 0, rate_limited: 0, active: 0 };
        let outlook = ["Queue for acme/green: #3 Add a flag: blocked by #2.".to_owned(), "Agents\nsplit.".to_owned()];
        let event = DaemonEvent::PassFinished { tally, took_secs: 1, next_pass_at: Some(300), outlook: &outlook };

        let sentences = event.sentences(&|secs| format!("<{secs}>"));

        assert_eq!(sentences.len(), 4, "{sentences:?}");
        assert!(sentences[0].starts_with("Pass complete in 1s: 0 launched"), "{sentences:?}");
        assert_eq!(
            sentences[1..],
            ["Queue for acme/green: #3 Add a flag: blocked by #2.", "Agents split.", "Next pass by <300>."]
        );
        assert_eq!(describe(&event), sentences.join(" "));
    }

    #[test]
    fn a_label_change_names_its_subject_and_the_actor_when_the_forge_reports_one() {
        let green = repo("acme/green");
        let change = |subject, change, actor: Option<&str>| LabelChange {
            subject,
            label: "egregore:triage".to_owned(),
            change,
            actor: actor.map(str::to_owned),
        };
        let line = |change: &LabelChange| describe(&DaemonEvent::LabelChanged { repo: &green, change });

        assert_eq!(
            line(&change(
                LabelSubject::Issue(IssueId::GitHub(12)),
                LabelChangeKind::Removed,
                Some("github-actions[bot]")
            )),
            "acme/green#12: egregore:triage removed by github-actions[bot]."
        );
        assert_eq!(
            line(&change(LabelSubject::Issue(IssueId::Linear("OPS-7".to_owned())), LabelChangeKind::Added, None)),
            "acme/green OPS-7: egregore:triage added."
        );
        assert_eq!(
            line(&change(LabelSubject::PullRequest(9), LabelChangeKind::Added, Some("xarillian"))),
            "acme/green pull request #9: egregore:triage added by xarillian."
        );
    }

    #[test]
    fn an_unlisted_issue_joins_its_display_form_to_the_repository() {
        let green = repo("acme/green");
        let unlisted = |issue| describe(&DaemonEvent::IssueUnlisted { repo: &green, issue });

        assert_eq!(unlisted("#12"), "acme/green#12 is no longer listed among open egregore issues.");
        assert_eq!(unlisted("OPS-7"), "acme/green OPS-7 is no longer listed among open egregore issues.");
    }

    #[test]
    fn a_ci_change_names_the_short_head_and_both_states_without_the_old_run_url() {
        let green = repo("acme/green");
        let change = PrCiChange {
            pr_number: 9,
            head_sha: "3f2a9c1d00".to_owned(),
            head_ref: "egregore/issue-9".to_owned(),
            previous: CiBaseline::Head("failed:https://ci.example/runs/1".to_owned()),
            current: HeadCi::Failed(CiFailure {
                workflow_name: "CI".to_owned(),
                run_url: "https://ci.example/runs/2".to_owned(),
                failed_at_epoch_secs: 0,
                has_newer_run: false,
            }),
        };
        let line =
            |previous| describe(&DaemonEvent::CiChanged { repo: &green, change: &change, previous: Some(previous) });

        assert_eq!(
            line("failed:https://ci.example/runs/1"),
            "CI on acme/green pull request #9 at 3f2a9c1 is now failed in https://ci.example/runs/2 (was failed)."
        );
        assert!(line("other:cancelled").ends_with("(was cancelled)."), "{}", line("other:cancelled"));
        assert!(line("unfinished").ends_with("(was unfinished)."), "{}", line("unfinished"));
    }

    #[test]
    fn a_ci_change_on_a_moved_head_names_only_the_new_state() {
        let green = repo("acme/green");
        let change = PrCiChange {
            pr_number: 167,
            head_sha: "b8c019e0aa".to_owned(),
            head_ref: "egregore/issue-148".to_owned(),
            previous: CiBaseline::OtherHead,
            current: HeadCi::Passed,
        };

        let line = describe(&DaemonEvent::CiChanged { repo: &green, change: &change, previous: None });

        assert_eq!(line, "CI on acme/green pull request #167 at b8c019e is now passed.");
    }

    #[test]
    fn a_failed_triage_line_keeps_one_full_stop_and_one_line_whatever_the_error_ends_with() {
        let green = repo("acme/green");
        let pr = OpenPullRequest {
            number: 151,
            title: String::new(),
            head_sha: "sha-151".to_owned(),
            head_ref: "egregore/issue-150".to_owned(),
            base_ref: "main".to_owned(),
            labels: Vec::new(),
            ci: HeadCi::Passed,
            review_triage: None,
            body: String::new(),
            label_actors: Vec::new(),
            mergeable: Mergeability::Clean,
            unresolved_threads: false,
        };
        let run = FailedTriageRun {
            id: 5,
            url: "https://ci.example/5".to_owned(),
            head_sha: "sha-151".to_owned(),
            event: "workflow_run".to_owned(),
            display_title: String::new(),
            pull_requests: Vec::new(),
            created_at_epoch_secs: 1_700,
        };
        let line =
            |error| describe(&DaemonEvent::TriageRunFailed { repo: &green, run: &run, pr: &pr, error, verdict: None });

        assert_eq!(
            line(Some("Error: the diff is too large.\n  Split it.")),
            "Review triage on acme/green pull request #151 failed in https://ci.example/5 (created <1700>): Error: the \
             diff is too large. Split it."
        );
        assert_eq!(
            line(None),
            "Review triage on acme/green pull request #151 failed in https://ci.example/5 (created <1700>)."
        );
    }

    #[test]
    fn an_opened_pull_request_names_its_branch_head_and_the_issue_it_closes() {
        let opened = |issue| PrOpened {
            pr_number: 168,
            head_ref: "egregore/issue-148".to_owned(),
            head_sha: "1a2b3c4d5e".to_owned(),
            issue,
        };

        assert_eq!(
            describe(&DaemonEvent::PrOpened { opened: &opened(Some(148)) }),
            "Pull request #168 (egregore/issue-148) opened at 1a2b3c4 for #148."
        );
        assert_eq!(
            describe(&DaemonEvent::PrOpened { opened: &opened(None) }),
            "Pull request #168 (egregore/issue-148) opened at 1a2b3c4."
        );
    }

    #[test]
    fn a_moved_head_names_the_old_and_new_short_heads() {
        let moved = PrHeadMoved { pr_number: 167, from: "7d1f6e0aa".to_owned(), to: "b8c019eaa".to_owned() };

        assert_eq!(
            describe(&DaemonEvent::PrHeadMoved { moved: &moved }),
            "Pull request #167 moved from 7d1f6e0 to b8c019e."
        );
    }

    #[test]
    fn a_triage_change_names_the_new_verdict() {
        let green = repo("acme/green");
        let verdict = StatusVerdict {
            state: "success".to_owned(),
            description: "Approved by the maintainer".to_owned(),
            creator: Some("github-actions[bot]".to_owned()),
        };
        let bare = StatusVerdict { state: "pending".to_owned(), description: String::new(), creator: None };

        let triage = |verdict| describe(&DaemonEvent::TriageChanged { repo: &green, pr_number: 9, verdict });

        assert_eq!(
            triage(&verdict),
            "Review triage on acme/green pull request #9 is now success: Approved by the maintainer"
        );
        assert_eq!(triage(&bare), "Review triage on acme/green pull request #9 is now pending");
    }

    #[test]
    fn an_agent_change_names_its_terminal_stage_and_work_and_an_error_its_message() {
        let change = |stage: Option<&str>, work: Option<&str>, state: &str, message: Option<&str>| AgentStatusChange {
            address: "t7".to_owned(),
            stage: stage.map(str::to_owned),
            work: work.map(str::to_owned),
            state: state.to_owned(),
            message: message.map(str::to_owned),
        };
        let line = |change: &AgentStatusChange| describe(&DaemonEvent::AgentStateChanged { change });

        assert_eq!(
            line(&change(Some("implement"), Some("#11"), "idle", None)),
            "Agent in terminal t7 (implement, #11) went idle."
        );
        assert_eq!(
            line(&change(Some("repair"), Some("pull request #9"), "done", None)),
            "Agent in terminal t7 (repair, pull request #9) is done."
        );
        assert_eq!(
            line(&change(None, Some("#11"), "error", Some("API overloaded"))),
            "Agent in terminal t7 (#11) hit an error: API overloaded"
        );
        assert_eq!(line(&change(None, None, "error", None)), "Agent in terminal t7 hit an error.");
    }

    #[test]
    fn a_pass_failure_names_the_next_pass_in_loop_mode_or_stopping_in_once_mode() {
        let looping = DaemonEvent::PassFailed { took_secs: 2, next_pass_at: Some(300) };
        let once = DaemonEvent::PassFailed { took_secs: 2, next_pass_at: None };

        assert_eq!(describe(&looping), "Pass failed in 2s. Next pass by <300>.");
        assert_eq!(describe(&once), "Pass failed in 2s. Stopping.");
    }

    #[test]
    fn a_launch_names_the_issue_its_priority_and_the_agent_terminal() {
        let (green, agent) = (repo("acme/green"), agent());
        let launched = |issue_id: &IssueId, priority| {
            describe(&DaemonEvent::AgentLaunched {
                repo: &green,
                issue_id,
                title: "Add a flag",
                priority,
                stage: AgentStage::Implement,
                agent: &agent,
            })
        };

        assert_eq!(
            launched(&IssueId::GitHub(11), Priority::P1),
            "Launched acme/green#11 \"Add a flag\" (p1) in terminal t42 (issue-11) with claude, model opus, effort \
             high, on branch egregore/issue-11."
        );
        assert!(
            launched(&IssueId::Linear("OPS-7".to_owned()), Priority::Unset)
                .starts_with("Launched acme/green OPS-7 \"Add a flag\" (no priority) in terminal t42")
        );
    }

    #[test]
    fn a_spec_launch_says_a_spec_agent_took_the_issue() {
        let (green, agent) = (repo("acme/green"), agent());

        let line = describe(&DaemonEvent::AgentLaunched {
            repo: &green,
            issue_id: &IssueId::GitHub(11),
            title: "Add a flag",
            priority: Priority::P2,
            stage: AgentStage::Spec,
            agent: &agent,
        });

        assert!(
            line.starts_with("Launched a spec agent for acme/green#11 \"Add a flag\" (p2) in terminal t42"),
            "{line}"
        );
    }

    #[test]
    fn a_handover_names_the_spec_agents_it_closed_and_the_implementing_agent() {
        let (green, agent) = (repo("acme/green"), agent());
        let handed = |closed: &[String]| {
            describe(&DaemonEvent::SpecHandedOver {
                repo: &green,
                issue_id: &IssueId::GitHub(11),
                closed,
                agent: &agent,
            })
        };

        assert_eq!(
            handed(&["t7".to_owned()]),
            "Handed the spec of acme/green#11, closing spec agent terminal t7, to an implementing agent in terminal t42 \
             (issue-11) with claude, model opus, effort high, on branch egregore/issue-11."
        );
        assert!(handed(&[]).starts_with("Handed the spec of acme/green#11 to an implementing agent in terminal t42"));
    }

    #[test]
    fn a_spec_submission_names_its_episode_and_commit_and_a_block_its_reason() {
        let green = repo("acme/green");
        let issue_id = IssueId::GitHub(11);

        let submitted =
            describe(&DaemonEvent::SpecSubmitted { repo: &green, issue_id: &issue_id, episode: 2, commit: "abc123" });
        let blocked = describe(&DaemonEvent::SpecBlocked {
            repo: &green,
            issue_id: &issue_id,
            reason: "AC2 contradicts\nthe ledger schema",
        });

        assert_eq!(submitted, "Spec submitted for acme/green#11 in claim episode 2, written against abc123.");
        assert_eq!(blocked, "Spec agent sent acme/green#11 back to under-specified: AC2 contradicts the ledger schema");
    }

    #[test]
    fn a_resolution_names_the_issue_its_label_and_its_episode() {
        let resolved = describe(&DaemonEvent::IssueResolved {
            repo: &repo("acme/app"),
            issue_id: &IssueId::GitHub(12),
            episode: 0,
        });

        assert_eq!(resolved, "Closed acme/app#12 as already solved (egregore:duplicate) in claim episode 0.");
    }

    #[test]
    fn a_repair_names_the_pull_request_its_failed_run_and_the_agent_terminal() {
        let (green, agent) = (repo("acme/green"), agent());

        let line = describe(&DaemonEvent::RepairLaunched {
            repo: &green,
            pr_number: 9,
            failed_run_url: "https://ci.example/runs/3",
            agent: &agent,
        });

        assert_eq!(
            line,
            "Repairing acme/green pull request #9, whose CI failed in https://ci.example/runs/3, in terminal t42 \
             (issue-11) with claude, model opus, effort high, on branch egregore/issue-11."
        );
    }

    #[test]
    fn a_repair_message_names_the_terminal_workflow_pull_request_and_run_url() {
        let green = repo("acme/green");

        let with_url = describe(&DaemonEvent::RepairMessaged {
            repo: &green,
            pr_number: 9,
            terminal: "t42",
            workflow_name: "CI",
            failed_run_url: "https://ci.example/runs/3",
        });
        let without_url = describe(&DaemonEvent::RepairMessaged {
            repo: &green,
            pr_number: 9,
            terminal: "t42",
            workflow_name: "CI",
            failed_run_url: "",
        });

        assert_eq!(
            with_url,
            "Told terminal t42 that CI failed on acme/green pull request #9 in https://ci.example/runs/3."
        );
        assert_eq!(without_url, "Told terminal t42 that CI failed on acme/green pull request #9.");
    }

    #[test]
    fn a_base_change_names_the_project_both_pull_requests_and_why() {
        let green = repo("acme/green");

        let line = describe(&DaemonEvent::PullRequestBaseChanged {
            repo: &green,
            pr_number: 105,
            underneath: 87,
            from: "egregore/issue-87",
            to: "main",
        });

        assert_eq!(
            line,
            "Moved acme/green pull request #105 from egregore/issue-87 onto main because pull request #87 under it merged."
        );
    }

    #[test]
    fn a_stacked_hand_over_names_the_terminal_both_pull_requests_and_how_the_one_underneath_ended() {
        let green = repo("acme/green");
        let event = |merged| DaemonEvent::StackedBaseMessaged {
            repo: &green,
            pr_number: 105,
            underneath: 87,
            terminal: "t7",
            merged,
        };

        let merged = describe(&event(Some("abc123")));
        let closed = describe(&event(None));

        assert_eq!(
            merged,
            "Told terminal t7 that acme/green pull request #87 under pull request #105 merged as abc123."
        );
        assert_eq!(
            closed,
            "Told terminal t7 that acme/green pull request #87 under pull request #105 closed without merging."
        );
    }

    #[test]
    fn a_verdict_handover_names_the_pull_request_the_terminal_and_the_new_verdict() {
        let (green, verdict) = (
            repo("acme/green"),
            StatusVerdict {
                state: "success".to_owned(),
                description: "Approved by the maintainer".to_owned(),
                creator: Some("github-actions[bot]".to_owned()),
            },
        );

        let line = describe(&DaemonEvent::VerdictHandedOver {
            repo: &green,
            pr_number: 106,
            terminal: "t10p",
            verdict: &verdict,
        });

        assert_eq!(
            line,
            "Told terminal t10p that review triage on acme/green pull request #106 is now success: Approved by the \
             maintainer"
        );
    }

    fn forge_comment(id: u64, author: &str, target: CommentTarget) -> ForgeComment {
        ForgeComment {
            id,
            kind: CommentKind::Comment,
            target,
            author: author.to_owned(),
            author_can_write: true,
            body: "Please rebase.".to_owned(),
            url: format!("https://github.com/acme/green/pull/12#c{id}"),
            created_at_epoch_secs: 100,
            location: None,
        }
    }

    fn batch(work: BranchWork, comments: Vec<ForgeComment>) -> CommentBatch {
        CommentBatch {
            repo: repo("acme/green"),
            branch: "egregore/issue-11".to_owned(),
            work,
            title: String::new(),
            comments,
            fingerprint: Fingerprint::parse("tst-abc123").expect("fingerprint"),
        }
    }

    #[test]
    fn a_comment_message_names_the_pull_request_and_issue_the_comment_links_and_the_terminal() {
        let both = batch(
            BranchWork::Issue { issue: IssueId::GitHub(11), pull_request: Some(12) },
            vec![
                forge_comment(1, "xarillian", CommentTarget::PullRequest(12)),
                forge_comment(2, "xarillian", CommentTarget::Issue(11)),
            ],
        );

        let line = describe(&DaemonEvent::CommentsMessaged { batch: &both, terminal: "t42" });

        assert_eq!(
            line,
            "Handed 2 comments on acme/green pull request #12 and issue #11 to terminal t42: \
             https://github.com/acme/green/pull/12#c1, https://github.com/acme/green/pull/12#c2."
        );
    }

    #[test]
    fn a_comment_launch_names_the_issue_the_new_agent_and_the_comment_link() {
        let (agent, one) = (
            agent(),
            batch(
                BranchWork::Issue { issue: IssueId::GitHub(11), pull_request: None },
                vec![forge_comment(3, "xarillian", CommentTarget::Issue(11))],
            ),
        );

        let line = describe(&DaemonEvent::CommentsLaunched { batch: &one, agent: &agent });

        assert_eq!(
            line,
            "Handed 1 comment on acme/green issue #11 to a new agent in terminal t42 (issue-11) with claude, model \
             opus, effort high, on branch egregore/issue-11: https://github.com/acme/green/pull/12#c3."
        );
    }

    #[test]
    fn a_skipped_comment_names_its_link_target_and_why() {
        let green = repo("acme/green");
        let reader = forge_comment(4, "mallory", CommentTarget::PullRequest(12));
        let own = forge_comment(5, "xarillian", CommentTarget::Issue(11));

        let unwritable = describe(&DaemonEvent::CommentSkipped {
            repo: &green,
            comment: &reader,
            reason: SkipReason::NoWriteAccess,
        });
        let echoed =
            describe(&DaemonEvent::CommentSkipped { repo: &green, comment: &own, reason: SkipReason::OwnComment });

        assert_eq!(
            unwritable,
            "Skipped comment https://github.com/acme/green/pull/12#c4 on acme/green pull request #12 by mallory, who \
             lacks write access."
        );
        assert_eq!(
            echoed,
            "Skipped comment https://github.com/acme/green/pull/12#c5 on acme/green issue #11 because it is the agent's \
             own comment."
        );
    }

    #[test]
    fn a_tab_left_unnamed_gives_the_reason_and_a_named_tab_its_name() {
        let agent = agent();

        let pending = describe(&DaemonEvent::TabNotNamed { agent: &agent, reason: "the Herdr app did not answer" });
        let named = describe(&DaemonEvent::TabNamed { address: "t42", name: "hndvrycm" });

        assert_eq!(pending, "Herdr tab of terminal t42 (issue-11) is not named yet: the Herdr app did not answer.");
        assert_eq!(named, "Named the Herdr tab of terminal t42 hndvrycm.");
    }

    #[test]
    fn a_cleanup_names_the_worktree_its_branch_and_why() {
        let removed = |reason| {
            describe(&DaemonEvent::WorktreeRemoved {
                worktree: Path::new("/wt/issue-1"),
                branch: "egregore/issue-1",
                reason,
                closed: &[],
            })
        };

        assert_eq!(
            removed(CleanupReason::PullRequestMerged),
            "Removed worktree /wt/issue-1 (branch egregore/issue-1) because its pull request merged, \
             closing no agent terminals."
        );
        assert!(removed(CleanupReason::PullRequestClosed).contains("because its pull request was closed,"));
        assert!(removed(CleanupReason::IssueResolved).contains("because its issue was closed as already solved,"));
    }

    fn closed(address: &str, sigil: Option<&str>, stage: Option<&str>) -> ClosedTerminal {
        ClosedTerminal { address: address.to_owned(), sigil: sigil.map(str::to_owned), stage: stage.map(str::to_owned) }
    }

    #[test]
    fn a_cleanup_names_each_terminal_it_closed_by_address_sigil_and_stage() {
        let terminals =
            [closed("t13f", Some("lgbp"), Some("implement")), closed("t13g", Some("sprtchkn"), Some("spec"))];

        let line = describe(&DaemonEvent::WorktreeRemoved {
            worktree: Path::new("/wt/issue-131"),
            branch: "egregore/issue-131",
            reason: CleanupReason::PullRequestMerged,
            closed: &terminals,
        });

        assert_eq!(
            line,
            "Removed worktree /wt/issue-131 (branch egregore/issue-131) because its pull request merged, closing \
             implement agent terminal t13f (lgbp) and spec agent terminal t13g (sprtchkn)."
        );
    }

    #[test]
    fn a_cleanup_of_three_terminals_puts_and_before_the_last() {
        let terminals = [closed("t1", None, None), closed("t2", None, None), closed("t3", None, None)];

        let line = describe(&DaemonEvent::WorktreeRemoved {
            worktree: Path::new("/wt/a"),
            branch: "b",
            reason: CleanupReason::IssueResolved,
            closed: &terminals,
        });

        assert!(line.ends_with("closing agent terminal t1, agent terminal t2, and agent terminal t3."), "{line}");
    }

    #[test]
    fn a_terminal_without_sigil_or_stage_is_named_by_address_alone() {
        assert_eq!(closed("t1", None, None).describe(), "agent terminal t1");
        assert_eq!(closed("t1", Some("lgbp"), None).describe(), "agent terminal t1 (lgbp)");
        assert_eq!(closed("t1", None, Some("repair")).describe(), "repair agent terminal t1");
    }

    #[test]
    fn a_failed_close_names_the_terminal_the_error_and_those_already_closed() {
        let failed = closed("t13g", Some("lgbp"), Some("implement"));
        let earlier = [closed("t13f", Some("sprtchkn"), Some("spec"))];
        let error = Error::TerminalGone("herdr refused".to_owned());

        let line = describe(&DaemonEvent::TerminalCloseFailed {
            terminal: &failed,
            worktree: Path::new("/wt/issue-131"),
            closed: &earlier,
            error: &error,
        });

        assert_eq!(
            line,
            "Could not close implement agent terminal t13g (lgbp) in worktree /wt/issue-131: Terminal gone: herdr refused. \
             Leaving the worktree in place. Already closed: spec agent terminal t13f (sprtchkn)."
        );
    }

    #[test]
    fn a_claim_names_the_labels_it_swapped_or_the_state_it_moved_to() {
        let green = repo("acme/green");
        let labels = IssueTransition::Labels {
            removed: vec!["ready".to_owned()],
            added: vec!["busy".to_owned(), "mine".to_owned()],
        };
        let state = IssueTransition::State { to: "In Progress".to_owned() };
        let claimed = |issue_id: &IssueId, transition| {
            describe(&DaemonEvent::IssueClaimed { repo: &green, issue_id, transition })
        };

        assert_eq!(claimed(&IssueId::GitLab(4), &labels), "Relabelled acme/green#4: removed ready, added busy, mine.");
        assert_eq!(claimed(&IssueId::Linear("OPS-7".to_owned()), &state), "Moved acme/green OPS-7 to In Progress.");
    }

    #[test]
    fn an_issue_move_names_the_pull_request_event_and_drops_an_empty_added_clause() {
        let app = repo("acme/app");
        let returned = IssueTransition::Labels {
            removed: vec!["egregore:in-progress".to_owned()],
            added: vec!["egregore:implementation".to_owned()],
        };
        let held = IssueTransition::Labels { removed: vec!["egregore:in-progress".to_owned()], added: Vec::new() };
        let reclaimed = IssueTransition::Labels {
            removed: vec!["egregore:implementation".to_owned()],
            added: vec!["egregore:in-progress".to_owned()],
        };
        let state = IssueTransition::State { to: "Todo".to_owned() };
        let review = IssueTransition::State { to: "In review".to_owned() };
        let relabelled = |cause, transition| {
            describe(&DaemonEvent::IssueMoved {
                repo: &app,
                issue_id: &IssueId::GitHub(53),
                pr_number: 74,
                cause,
                transition,
            })
        };

        assert_eq!(
            relabelled(PullRequestEvent::ClosedUnmerged, &returned),
            "Relabelled acme/app#53 because pull request #74 closed without merging: removed egregore:in-progress, added \
             egregore:implementation."
        );
        assert_eq!(
            relabelled(PullRequestEvent::ClosedUnmerged, &held),
            "Relabelled acme/app#53 because pull request #74 closed without merging: removed egregore:in-progress."
        );
        assert_eq!(
            relabelled(PullRequestEvent::Reopened, &reclaimed),
            "Relabelled acme/app#53 because pull request #74 reopened: removed egregore:implementation, added \
             egregore:in-progress."
        );
        assert_eq!(
            relabelled(PullRequestEvent::Reopened, &state),
            "Moved acme/app#53 to Todo because pull request #74 reopened."
        );
        assert_eq!(
            relabelled(PullRequestEvent::AwaitsReview, &review),
            "Moved acme/app#53 to In review because pull request #74 waits for review."
        );
    }

    #[test]
    fn a_triaged_issue_names_whether_it_passed_or_each_reason_it_went_back() {
        let app = repo("acme/app");
        let triaged = |outcome, on_fail| {
            describe(&DaemonEvent::IssueTriaged { repo: &app, issue_id: &IssueId::GitHub(53), outcome, on_fail })
        };
        let failed = IssueTriageOutcome::NotReady(vec!["No acceptance criteria.".to_owned(), "Too broad".to_owned()]);

        assert_eq!(triaged(&IssueTriageOutcome::Ready, TriageOnFail::default()), "Issue triage passed acme/app#53.");
        for on_fail in [TriageOnFail::MoveAndComment, TriageOnFail::Move] {
            assert_eq!(
                triaged(&failed, on_fail),
                "Issue triage sent acme/app#53 back to the maintainer: No acceptance criteria.; Too broad."
            );
        }
        assert_eq!(
            triaged(&failed, TriageOnFail::Nothing),
            "Issue triage failed acme/app#53 and changed nothing on it: No acceptance criteria.; Too broad."
        );
        assert_eq!(
            triaged(&failed, TriageOnFail::Comment),
            "Issue triage held acme/app#53 where it is and commented: No acceptance criteria.; Too broad."
        );
    }

    #[test]
    fn a_skipped_issue_names_who_marked_it_ready() {
        let skipped = describe(&DaemonEvent::IssueSkipped {
            repo: &repo("acme/green"),
            issue_id: &IssueId::GitHub(12),
            marked_ready_by: "mallory",
        });

        assert_eq!(skipped, "Skipped acme/green#12 because mallory, not the maintainer, moved it to ready.");
    }

    #[test]
    fn a_reverted_stage_and_reapproval_notice_name_the_issue_actor_and_head() {
        let green = repo("acme/green");

        let reverted = describe(&DaemonEvent::IssueStageReverted {
            repo: &green,
            issue_id: &IssueId::GitHub(12),
            actor: "egregore-servitor[bot]",
            target: crate::ports::Stage::Triage,
        });
        let reapproval = describe(&DaemonEvent::ReapprovalNotified {
            repo: &green,
            pr_number: 44,
            new_head_sha: "abcdef1234567890",
        });

        assert_eq!(
            reverted,
            "Reverted acme/green#12 to triage because egregore-servitor[bot], not the maintainer, moved it to ready."
        );
        assert_eq!(
            reapproval,
            "Commented on acme/green pull request #44 that abcdef1 needs a fresh maintainer approval after branch update."
        );
    }

    #[test]
    fn a_pause_names_the_failed_run_and_a_rate_limit_names_when_its_cooldown_ends() {
        let red = repo("acme/red");

        let paused = describe(&DaemonEvent::ProjectPaused { repo: &red, failed_run_url: "https://ci.example/runs/8" });
        let limited = describe(&DaemonEvent::HarnessRateLimited {
            harness: "claude",
            cooldown_ends_at: 1_800,
            reason: "429 Too Many Requests\n  retry later",
        });

        assert_eq!(
            paused,
            "Paused dispatch, merges, and branch updates in acme/red because its default branch CI failed in \
             https://ci.example/runs/8."
        );
        assert_eq!(limited, "Rate-limited claude until <1800>: 429 Too Many Requests retry later");
    }

    #[test]
    fn a_usage_limit_pause_names_the_agent_its_harness_and_the_reset_or_the_cooldown() {
        let pause = |resets_at: Option<u64>| UsageLimitPause {
            agent: LabelledAgent {
                terminal: "t14j".to_owned(),
                repo: repo("acme/app"),
                harness: "claude".to_owned(),
                stage: AgentStage::Implement,
                work: Work::Issue("#171".to_owned()),
            },
            limit: UsageLimit { notice: "∷ Usage limit reached".to_owned(), resets_at },
            rested_at: 1_000,
        };
        let line = |pause: &UsageLimitPause, cooldown_ends_at: u64| {
            describe(&DaemonEvent::AgentPausedAtUsageLimit { pause, cooldown_ends_at })
        };

        assert_eq!(
            line(&pause(Some(7_000)), 7_000),
            "Agent in terminal t14j (implement, #171) is paused at claude's usage limit until <7000>."
        );
        assert_eq!(
            line(&pause(None), 2_800),
            "Agent in terminal t14j (implement, #171) is paused at claude's usage limit and shows no reset time, so \
             claude cools down until <2800>."
        );
    }

    #[test]
    fn a_failed_call_names_the_project_the_call_and_the_error() {
        let green = repo("acme/green");
        let error = Error::Forge("502 Bad Gateway".to_owned());

        let for_project =
            describe(&DaemonEvent::CallFailed { repo: Some(&green), call: "list ready issues", error: &error });
        let for_daemon = describe(&DaemonEvent::CallFailed { repo: None, call: "list terminals", error: &error });

        assert_eq!(for_project, "list ready issues failed for acme/green: Code forge error: 502 Bad Gateway");
        assert_eq!(for_daemon, "list terminals failed: Code forge error: 502 Bad Gateway");
    }

    #[test]
    fn a_skipped_reconciler_or_source_failure_names_its_target_call_and_error() {
        let green = repo("acme/green");
        let error = Error::Forge("502 Bad Gateway".to_owned());

        let with_repo = describe(&DaemonEvent::ReconcilerSkipped {
            reconciler: "dispatch",
            repo: Some(&green),
            call: "claim issue",
            error: &error,
        });
        let without_repo = describe(&DaemonEvent::ReconcilerSkipped {
            reconciler: "dispatch",
            repo: None,
            call: "reconcile",
            error: &error,
        });
        let source =
            describe(&DaemonEvent::SourceFailed { repo: &green, call: "list open pull requests", error: "502" });

        assert_eq!(
            with_repo,
            "Skipping dispatch for acme/green this pass: claim issue failed: Code forge error: 502 Bad Gateway"
        );
        assert_eq!(without_repo, "Skipping dispatch this pass: reconcile failed: Code forge error: 502 Bad Gateway");
        assert_eq!(source, "Skipping acme/green (list open pull requests) this pass: 502");
    }

    #[test]
    fn a_release_names_the_labels_it_removed_and_a_wait_names_its_reason() {
        let green = repo("acme/green");
        let removed = ["egregore:in-progress".to_owned()];
        let reason = WaitReason::OpenBlockers(vec!["#3".to_owned(), "acme/other#4".to_owned()]);

        let released =
            describe(&DaemonEvent::IssueReleased { repo: &green, issue_id: &IssueId::GitHub(5), removed: &removed });
        let waiting = describe(&DaemonEvent::IssueWaiting {
            repo: &green,
            issue_id: &IssueId::GitHub(6),
            title: "Add a flag",
            reason: &reason,
        });

        assert_eq!(released, "Released closed acme/green#5: removed egregore:in-progress.");
        assert_eq!(waiting, "Waiting: acme/green#6 \"Add a flag\": blocked by #3, acme/other#4.");
    }

    #[test]
    fn a_wait_for_a_role_slot_names_each_skipped_entry_and_why() {
        let reason = WaitReason::NoFreeSlot {
            role: Role::Implementation,
            skipped: vec![
                SkippedEntry {
                    entry: "pi/qwen".to_owned(),
                    reason: HoldReason::RoleFull {
                        role: Role::Implementation,
                        entry: "pi/qwen".to_owned(),
                        held: 1,
                        limit: 1,
                    },
                },
                SkippedEntry {
                    entry: "claude/sonnet".to_owned(),
                    reason: HoldReason::HarnessCooling { harness: "claude".to_owned() },
                },
            ],
        };
        let green = repo("acme/green");

        let issue = describe(&DaemonEvent::IssueWaiting {
            repo: &green,
            issue_id: &IssueId::GitHub(6),
            title: "Add a flag",
            reason: &reason,
        });
        let launch = describe(&DaemonEvent::LaunchWaiting {
            repo: &green,
            work: "CI repair for pull request #9",
            reason: &reason,
        });

        let skipped = "no free implementation slot: pi/qwen (1 of 1 held); claude/sonnet (claude is cooling down after \
                       a rate limit)";
        assert_eq!(issue, format!("Waiting: acme/green#6 \"Add a flag\": {skipped}."));
        assert_eq!(launch, format!("Waiting: CI repair for pull request #9 on acme/green: {skipped}."));
    }

    #[test]
    fn a_held_message_names_its_terminal_what_it_is_about_and_why_it_waits() {
        let held = HeldMessage {
            terminal: "t13".to_owned(),
            about: "CI repair for pull request #145".to_owned(),
            reason: "no free claude slot (2 of 2 held)".to_owned(),
        };

        assert_eq!(
            describe(&DaemonEvent::MessageHeld { repo: &repo("acme/app"), held: &held }),
            "Held a message for terminal t13 on acme/app: CI repair for pull request #145, because no free claude slot \
             (2 of 2 held)."
        );
    }

    fn conflict() -> ConflictRepair {
        ConflictRepair {
            repo: repo("acme/app"),
            pr_number: 7,
            title: "Fix 7".to_owned(),
            head_sha: "sha-7".to_owned(),
            head_ref: "egregore/issue-11".to_owned(),
            default_branch: "main".to_owned(),
            default_tip: "tip-sha".to_owned(),
            attempt: 2,
            fingerprint: Fingerprint::parse("tst-abc123").expect("fingerprint"),
        }
    }

    #[test]
    fn a_merge_names_the_pull_request_its_head_the_method_and_why() {
        let app = repo("acme/app");

        let line = describe(&DaemonEvent::PullRequestMerged {
            repo: &app,
            pr_number: 7,
            head_sha: "abc123",
            method: MergeMethod::Squash,
            default_branch: "main",
        });

        assert_eq!(
            line,
            "Merged acme/app pull request #7 at abc123 by squash because review triage passed on a head built on the \
             tip of main."
        );
    }

    #[test]
    fn a_branch_update_names_the_tip_it_brought_in_and_why() {
        let app = repo("acme/app");

        let line = describe(&DaemonEvent::BranchUpdated {
            repo: &app,
            pr_number: 7,
            head_sha: "abc123",
            default_branch: "main",
            default_tip: "def456",
        });

        assert_eq!(
            line,
            "Brought main at def456 into acme/app pull request #7 at abc123 because the pull request fell behind it. \
             It merges once CI and review triage pass on its new head."
        );
    }

    #[test]
    fn a_deferred_step_names_the_head_the_branch_moved_past_and_the_step() {
        let app = repo("acme/app");
        let deferred =
            |step| describe(&DaemonEvent::MergeDeferred { repo: &app, pr_number: 7, head_sha: "abc123", step });

        assert_eq!(
            deferred(QueueStep::Merge),
            "Left acme/app pull request #7 for the next pass because its branch moved past abc123 before the merge."
        );
        assert!(deferred(QueueStep::BranchUpdate).ends_with("before the branch update."));
    }

    #[test]
    fn an_update_notice_names_the_terminal_the_pull_request_and_both_heads() {
        let notice = BranchUpdateNotice {
            repo: repo("acme/app"),
            forge: crate::config::ForgeKind::GitHub,
            pr_number: 7,
            head_ref: "egregore/issue-7".to_owned(),
            default_branch: "main".to_owned(),
            old_head_sha: "old".to_owned(),
            new_head_sha: "new".to_owned(),
        };

        let line = describe(&DaemonEvent::BranchUpdateMessaged { notice: &notice, terminal: "t7" });

        assert_eq!(
            line,
            "Told terminal t7 that main came into acme/app pull request #7, moving its head from old to new."
        );
    }

    #[test]
    fn a_conflict_hand_over_names_the_pull_request_the_tip_and_the_attempt() {
        let (conflict, agent) = (conflict(), agent());

        let messaged = describe(&DaemonEvent::ConflictMessaged { conflict: &conflict, terminal: "t7" });
        let launched = describe(&DaemonEvent::ConflictLaunched { conflict: &conflict, agent: &agent });

        assert_eq!(
            messaged,
            "Told terminal t7 that acme/app pull request #7 conflicts with main at tip-sha (attempt 2)."
        );
        assert_eq!(
            launched,
            "Launched an agent in terminal t42 (issue-11) with claude, model opus, effort high, on branch \
             egregore/issue-11 because acme/app pull request #7 conflicts with main at tip-sha (attempt 2)."
        );
    }
}
