//! How long a pull request that the operator sent back is with its agent instead of with the operator.

use crate::daemon::implementing_agent::ImplementingAgent;
use crate::daemon::reconciler::judgement_due;
use crate::daemon::repair_fingerprint::repair_fingerprint;
use crate::daemon::work_state::Condition;
use crate::daemon::world::{ProjectWorld, WorldView};
use crate::ports::{OpenPullRequest, PullRequestChange, StatusVerdict};

/// Returns why no agent can take `pr` from the operator, or `None` when one can, or when the tracker did not say whether
/// its issue passes `[pickup]`.
#[must_use]
pub fn send_back_refusal(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> Option<Condition> {
    if let ImplementingAgent::BarredArchon(owned) = world.pr_agent(&project.repo, pr) {
        return Some(Condition::barred_archon(owned));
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
    let may_be_taken = matches!(repair_fingerprint(world, project, pr), Ok(_) | Err(Condition::FilterUnread));
    let is_with_agent = !world.has_agent_taken(change) || has_working_agent(world, project, pr);
    (may_be_taken && is_with_agent).then_some(change)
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

/// Returns the verdict by which review triage did not pass `pr`'s head.
pub(crate) fn failed_verdict<'a>(project: &ProjectWorld, pr: &'a OpenPullRequest) -> Option<&'a StatusVerdict> {
    pr.review_triage.as_ref().filter(|verdict| {
        !verdict.passed()
            && verdict.state != "pending"
            && verdict.is_trusted_triage_status(project.forge, &project.maintainer)
    })
}

/// Returns whether review triage, a pending reapproval, or the operator's own hold keeps `pr` from merging. An approval of
/// the head ends the first two.
fn is_held_for_operator(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> bool {
    let holds_change = world.awaits_reapproval(&project.repo, pr)
        || (failed_verdict(project, pr).is_some() && judgement_due(project, pr).is_none());
    let is_own_hold = world.chosen_for_pull_request(project, pr).is_some_and(|chosen| chosen.choice.held_at.is_some());
    is_own_hold || (holds_change && !world.is_approved(project, pr))
}

/// Returns whether the agent of `pr` works, or rests only until someone answers it, resumes its issue, or restarts it.
fn has_working_agent(world: &WorldView<'_>, project: &ProjectWorld, pr: &OpenPullRequest) -> bool {
    match world.pr_agent(&project.repo, pr) {
        ImplementingAgent::Busy => true,
        ImplementingAgent::Ready(terminal) => world.is_waiting(terminal),
        ImplementingAgent::Stalled(stalled) => {
            !matches!(world.stall_with_operator(stalled), Some(Condition::LeftToOperator { .. }))
        }
        ImplementingAgent::Errored(_)
        | ImplementingAgent::Archon(_)
        | ImplementingAgent::BarredArchon(_)
        | ImplementingAgent::Absent => false,
    }
}
