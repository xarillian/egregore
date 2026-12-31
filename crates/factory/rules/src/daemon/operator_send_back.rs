//! How long a pull request that the operator sent back is with its agent instead of with the operator.

use crate::daemon::implementing_agent::ImplementingAgent;
use crate::daemon::reconciler::judgement_due;
use crate::daemon::repair_fingerprint::{may_agent_take, repair_fingerprint};
use crate::daemon::work_state::{Condition, is_held_by_operator};
use crate::daemon::world::{ProjectWorld, WorldView};
use crate::ports::{OpenPullRequest, PullRequestChange, StalledRun, StatusVerdict};

/// Returns why no agent can take `pr` from the operator, or `None` when one can, or when the tracker did not say whether
/// its issue passes `[pickup]`.
#[must_use]
pub fn send_back_refusal(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> Option<Condition> {
    let blocked = match world.pr_agent(&project.repo, pr) {
        ImplementingAgent::BarredArchon(owned) => Some(Condition::barred_archon(owned)),
        ImplementingAgent::Errored(agent) => Some(Condition::agent_errored(world, agent)),
        ImplementingAgent::Stalled(stalled) => left_to_operator(world, stalled),
        ImplementingAgent::Busy
        | ImplementingAgent::Ready(_)
        | ImplementingAgent::Archon(_)
        | ImplementingAgent::Absent => None,
    };
    if blocked.is_some() {
        return blocked;
    }
    repair_fingerprint(world, project, pr).err().filter(|refusal| *refusal != Condition::FilterUnread)
}

/// Returns the change by which the operator sent `pr`'s head back, while the pull request is with an agent, or waits for
/// one.
///
/// It returns to the operator once its agent rests without a push. It leaves the agent when a new head arrives, when
/// nothing holds the pull request for the operator any more, or when no agent may take it.
pub(crate) fn operator_sent_back<'a>(
    world: &WorldView<'a>,
    project: &ProjectWorld,
    pr: &OpenPullRequest,
) -> Option<&'a PullRequestChange> {
    let change = send_back_of(world, project, pr)?;
    if world.ledger.standing_send_backs.is_some() {
        return Some(change);
    }
    let may_be_taken = may_agent_take(world, project, pr);
    (may_be_taken && is_with_agent(world, project, pr, change)).then_some(change)
}

/// Returns the change by which the operator sent `pr`'s head back, whether or not an agent already took it and left the
/// head as it is. `None` once nothing holds the pull request for the operator.
pub(crate) fn send_back_of<'a>(
    world: &WorldView<'a>,
    project: &ProjectWorld,
    pr: &OpenPullRequest,
) -> Option<&'a PullRequestChange> {
    let key = (project.repo.clone(), pr.number);
    let change = world.ledger.pull_request_changes.get(&key).filter(|change| change.sent_back(&pr.head_sha))?;
    let is_held = match &world.ledger.standing_send_backs {
        Some(standing) => standing.contains(&key),
        None => is_held_for_operator(world, project, pr),
    };
    is_held.then_some(change)
}

/// Returns the verdict of review triage on `pr`'s head, or `None` while it has not judged it.
pub(crate) fn triage_ruling<'a>(project: &ProjectWorld, pr: &'a OpenPullRequest) -> Option<&'a StatusVerdict> {
    pr.review_triage.as_ref().filter(|verdict| {
        verdict.state != "pending" && verdict.is_trusted_triage_status(project.forge, &project.maintainer)
    })
}

/// Returns the verdict by which review triage did not pass `pr`'s head.
pub(crate) fn failed_verdict<'a>(project: &ProjectWorld, pr: &'a OpenPullRequest) -> Option<&'a StatusVerdict> {
    triage_ruling(project, pr).filter(|verdict| !verdict.passed())
}

/// Returns whether review triage, a pending reapproval, or the operator's own hold keeps `pr` from merging. An approval of
/// the head ends the first two.
fn is_held_for_operator(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> bool {
    let holds_change = world.awaits_reapproval(&project.repo, pr)
        || (failed_verdict(project, pr).is_some() && judgement_due(project, pr).is_none());
    is_held_by_operator(world, project, pr) || (holds_change && !world.is_approved(project, pr))
}

/// Returns whether an agent has `pr`, or gets it next. One that took `change` keeps it while it works, or rests only until
/// someone answers it, resumes its issue, or restarts it.
fn is_with_agent(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    pr: &OpenPullRequest,
    change: &PullRequestChange,
) -> bool {
    let is_due = !world.ledger.taken_send_backs.contains(&change.id);
    match world.pr_agent(&project.repo, pr) {
        ImplementingAgent::Busy => true,
        ImplementingAgent::Ready(terminal) => is_due || world.is_waiting(terminal),
        ImplementingAgent::Stalled(stalled) => left_to_operator(world, stalled).is_none(),
        ImplementingAgent::Archon(_) | ImplementingAgent::Absent => is_due,
        ImplementingAgent::Errored(_) | ImplementingAgent::BarredArchon(_) => false,
    }
}

/// Returns the wait of `stalled` once the operator chose to keep its work, which no agent then takes.
fn left_to_operator(world: &WorldView<'_>, stalled: &StalledRun) -> Option<Condition> {
    world.stall_with_operator(stalled).filter(|wait| matches!(wait, Condition::LeftToOperator { .. }))
}
