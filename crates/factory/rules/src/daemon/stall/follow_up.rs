//! What follows the stop of a stalled agent: its session goes on, a new agent takes the work over, or the operator
//! decides.

use std::num::NonZeroU32;

use crate::daemon::QueuedIssue;
use crate::daemon::comment_handover::sort_comments;
use crate::daemon::implementing_agent::innermost_checkout;
use crate::daemon::roles::Role;
use crate::daemon::work_state::merged_issues;
use crate::daemon::world::{ProjectWorld, WorldView};
use crate::ports::{AgentStage, AgentWork, Checkout, OpenPullRequest, RunWork, StallAnswer, StalledRun};

#[cfg(test)]
mod tests;

/// What the daemon does next about a stall.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StallFollowUp<'a> {
    /// The work no longer needs the agent.
    End,
    /// The operator has yet to answer, or keeps the pull request.
    WaitForOperator,
    /// The session, or a row of new agents, stalled as often as `max_session_stalls` allows.
    Ask(StalledWork<'a>),
    /// The session goes on in the checkout where the agent worked.
    Resume(StalledWork<'a>, &'a Checkout),
    /// A new agent takes the work over, with what the operator wrote, if anything.
    Replace(StalledWork<'a>, Option<&'a str>),
    /// The operator sent the issue back, with what they wrote.
    SendBack(&'a QueuedIssue, &'a str),
}

/// The open work of a stalled agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StalledWork<'a> {
    Issue(&'a QueuedIssue),
    PullRequest(&'a OpenPullRequest),
}

/// Whether the work of a stalled agent still needs one.
enum Need<'a> {
    Open(StalledWork<'a>),
    Over,
}

/// Returns what follows `stalled`, or `None` while a slice that decides it was not freshly read.
pub(crate) fn follow_up<'a>(world: &WorldView<'a>, stalled: &'a StalledRun) -> Option<StallFollowUp<'a>> {
    let project = world.project(&stalled.run.repo)?;
    let Need::Open(work) = need(world, project, stalled)? else {
        return Some(StallFollowUp::End);
    };
    match world.stall_answer(stalled) {
        Some(StallAnswer::Unanswered) => Some(StallFollowUp::WaitForOperator),
        Some(StallAnswer::StartAgent { note }) => {
            let note = Some(note.as_str()).filter(|note| !note.is_empty());
            Some(StallFollowUp::Replace(open_pull_request_of(world, project, stalled, work)?, note))
        }
        Some(StallAnswer::HandBack { note, at }) => match work {
            StalledWork::Issue(issue) => Some(StallFollowUp::SendBack(issue, note)),
            StalledWork::PullRequest(_) => Some(after_hand_back(world, project, stalled, *at)),
        },
        None if is_at_limit(stalled, world.config.max_session_stalls) => Some(StallFollowUp::Ask(work)),
        None => go_on(world, project, stalled, work),
    }
}

/// Returns whether the session of `stalled`, or the row of new agents that ends with it, stalled `limit` times.
fn is_at_limit(stalled: &StalledRun, limit: NonZeroU32) -> bool {
    let stalls = stalled.session_stalls.len().max(stalled.unanswered_replacements);
    u32::try_from(stalls).unwrap_or(u32::MAX) >= limit.get()
}

/// Resumes the session of `stalled` where its harness and its checkout are still there, or else starts a new agent.
fn go_on<'a>(
    world: &WorldView<'a>,
    project: &'a ProjectWorld,
    stalled: &'a StalledRun,
    work: StalledWork<'a>,
) -> Option<StallFollowUp<'a>> {
    let run = &stalled.run;
    let checkouts = world.active_checkouts(&run.repo)?;
    let failed = stalled.resume_failure.is_some() || world.overlay.failed_resumes.contains_key(&stalled.id);
    let pool = world.config.role_pool(&Role::of_stage(run.stage));
    let can_resume = run.session.is_some() && !failed && pool.iter().any(|entry| entry.harness == run.harness);
    let checkout = innermost_checkout(run.worktree.as_ref(), &checkouts)
        .filter(|checkout| checkout.fingerprint == run.fingerprint);
    Some(match checkout {
        Some(checkout) if can_resume => StallFollowUp::Resume(work, checkout),
        Some(_) | None => StallFollowUp::Replace(open_pull_request_of(world, project, stalled, work)?, None),
    })
}

/// Returns the open pull request of an implementing agent's `work` in its place, so that a new agent reads the threads
/// that the stalled agent already got. Returns `None` while the open pull requests were not freshly read.
fn open_pull_request_of<'a>(
    world: &WorldView<'_>,
    project: &'a ProjectWorld,
    stalled: &StalledRun,
    work: StalledWork<'a>,
) -> Option<StalledWork<'a>> {
    if stalled.run.stage != AgentStage::Implement {
        return Some(work);
    }
    let mut open = project.open_prs.as_ref()?.iter();
    let own = open.find(|pr| world.pr_fingerprint(&project.repo, pr) == stalled.run.fingerprint.as_ref());
    Some(own.map_or(work, StalledWork::PullRequest))
}

/// Leaves the pull request of `stalled` with the operator until someone comments after the answer at `answered_at`.
fn after_hand_back<'a>(
    world: &WorldView<'a>,
    project: &ProjectWorld,
    stalled: &StalledRun,
    answered_at: u64,
) -> StallFollowUp<'a> {
    let (_, waiting) = sort_comments(world, project);
    let of_work = waiting.iter().filter(|batch| Some(&batch.fingerprint) == stalled.run.fingerprint.as_ref());
    let commented = of_work.flat_map(|batch| &batch.comments).any(|c| c.created_at_epoch_secs > answered_at);
    if commented { StallFollowUp::End } else { StallFollowUp::WaitForOperator }
}

/// Returns the work of `stalled`, or `None` while the listing that decides whether it is open was not freshly read.
fn need<'a>(world: &WorldView<'a>, project: &'a ProjectWorld, stalled: &StalledRun) -> Option<Need<'a>> {
    let run = &stalled.run;
    let Some(fingerprint) = &run.fingerprint else {
        // No launch can take over work without a fingerprint.
        return Some(Need::Over);
    };
    if world.live_agents_with(fingerprint).any(|agent| !stalled.ran_in(agent)) {
        return Some(Need::Over);
    }
    let open = match &run.work {
        RunWork::Issue(label) => {
            let mut listed = project.issues.as_ref()?.iter();
            let claimed = listed.find(|issue| issue.issue_id.to_string() == *label && issue.stage.is_claimed());
            claimed.filter(|issue| !is_done(world, project, run.stage, issue)).map(StalledWork::Issue)
        }
        RunWork::PullRequest(number) => {
            project.open_prs.as_ref()?.iter().find(|pr| pr.number == *number).map(StalledWork::PullRequest)
        }
    };
    let Some(work) = open else { return Some(Need::Over) };
    let is_over = moved_past_question(world, project, stalled, work)?;
    Some(if is_over { Need::Over } else { Need::Open(work) })
}

/// Returns whether someone pushed to the pull request of `work` after the daemon asked the operator about `stalled`, or
/// `None` while the open pull requests were not freshly read. The question is about the head at the stop, so CI and the
/// comments decide again what the new head needs.
fn moved_past_question(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    stalled: &StalledRun,
    work: StalledWork<'_>,
) -> Option<bool> {
    let is_asked = stalled.thread.is_some() || world.overlay.asked_stalls.contains_key(&stalled.id);
    if !is_asked {
        return Some(false);
    }
    Some(match open_pull_request_of(world, project, stalled, work)? {
        StalledWork::PullRequest(pr) => stalled.stall.head_sha.as_ref().is_some_and(|head| *head != pr.head_sha),
        StalledWork::Issue(_) => false,
    })
}

/// Returns whether the step of an agent at `stage` on the claimed `issue` is done: its spec waits for a ruling or for the
/// hand-over, or its pull request merged.
fn is_done(world: &WorldView<'_>, project: &ProjectWorld, stage: AgentStage, issue: &QueuedIssue) -> bool {
    match stage {
        AgentStage::Spec => {
            world.awaiting_handover(&issue.repo, &issue.issue_id).is_some_and(|spec| spec.denied_ruling().is_none())
        }
        AgentStage::Implement | AgentStage::Repair => merged_issues(world, project).contains(&issue.issue_id),
    }
}

impl StalledWork<'_> {
    /// Returns the work as an agent at `stage` does it.
    pub(crate) fn at_stage(self, stage: AgentStage) -> AgentWork {
        match self {
            Self::Issue(issue) => AgentWork::at_stage(stage, issue.issue_id.clone()),
            Self::PullRequest(pr) => AgentWork::Repair { pr_number: pr.number },
        }
    }

    pub(crate) fn title(&self) -> &str {
        match self {
            Self::Issue(issue) => &issue.title,
            Self::PullRequest(pr) => &pr.title,
        }
    }
}
