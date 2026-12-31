//! Follows up each stall that the stall watch ended in a stop.

use egregore_contracts::issue_control::SlotGate;

use crate::daemon::DispatchPlan;
use crate::daemon::QueuedIssue;
use crate::daemon::effect::{Effect, Intent, LaunchIntent, ReplacedWork, Replacement, SpecDenial};
use crate::daemon::roles::Role;
use crate::daemon::slots::{Slots, replacement_checkout};
use crate::daemon::stall::{StallFollowUp, StalledWork, follow_up, stall_question};
use crate::daemon::work_state::issue_of_pull_request;
use crate::daemon::world::WorldView;
use crate::ports::{AgentStage, IssueId, StalledRun};

use super::{Reconciler, denial};

/// Resumes the session of each agent that was stopped for a stall, starts a new agent where the session cannot go on, and
/// asks the operator once the session stalled `max_session_stalls` times. The issue stays claimed throughout.
///
/// Leaves the stalls of reviewers to [`super::ChangeReviews`].
///
/// A stall recorded in this pass is not in the ledger that the pass read, so the next pass follows it up.
#[derive(Debug, Clone, Copy, Default)]
pub struct StalledRuns;

impl Reconciler for StalledRuns {
    fn name(&self) -> &'static str {
        "stalled runs"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let mut slots = Slots::from_world(world);
        let stalls = world.open_stalls().filter(|stalled| stalled.run.stage != AgentStage::Review);
        stalls.filter_map(|stalled| advance(world, &mut slots, stalled)).collect()
    }
}

/// Returns what moves `stalled` on in this pass, or `None` while it waits. `Slots::follow_up_hold` reports what holds it.
fn advance<'a>(world: &WorldView<'a>, slots: &mut Slots, stalled: &'a StalledRun) -> Option<Intent> {
    let paused = stalled.run.fingerprint.as_ref().is_some_and(|fingerprint| world.is_paused_work(fingerprint));
    let effect = match follow_up(world, stalled)? {
        // Ask nothing either, since the work waits for the operator already.
        StallFollowUp::Ask(_) | StallFollowUp::Resume(..) | StallFollowUp::Replace(..) if paused => return None,
        StallFollowUp::WaitForOperator => return None,
        StallFollowUp::End => Effect::EndStall(Box::new(stalled.clone())),
        StallFollowUp::Ask(work) => Effect::AskAboutStall {
            stalled: Box::new(stalled.clone()),
            question: Box::new(stall_question(stalled, work)),
        },
        StallFollowUp::SendBack(issue, note) => Effect::SendBackStalled {
            stalled: Box::new(stalled.clone()),
            issue_id: issue.issue_id.clone(),
            note: note.to_owned(),
        },
        StallFollowUp::Resume(work, checkout) => {
            let entry = slots.take_for_session(world, stalled).ok()?;
            Effect::LaunchAgent(Box::new(LaunchIntent::Resume {
                stalled: Box::new(stalled.clone()),
                work: work.at_stage(stalled.run.stage),
                title: work.title().to_owned(),
                issue: issue_of(world, stalled, work),
                worktree: checkout.path.clone(),
                branch: checkout.branch.clone(),
                entry,
            }))
        }
        StallFollowUp::Replace(work, note) => {
            let work = replaced_work(world, slots, stalled, work)?;
            let replacement = Replacement { stalled: stalled.clone(), work, note: note.map(str::to_owned) };
            Effect::LaunchAgent(Box::new(LaunchIntent::Replace(Box::new(replacement))))
        }
    };
    Some(Intent::follow_stall(stalled, effect))
}

/// Returns the issue of `work`, or `None` for a pull request that belongs to none.
fn issue_of(world: &WorldView<'_>, stalled: &StalledRun, work: StalledWork<'_>) -> Option<IssueId> {
    match work {
        StalledWork::Issue(issue) => Some(issue.issue_id.clone()),
        StalledWork::PullRequest(pr) => issue_of_pull_request(world, world.project(&stalled.run.repo)?, pr),
    }
}

fn replaced_work(
    world: &WorldView<'_>,
    slots: &mut Slots,
    stalled: &StalledRun,
    work: StalledWork<'_>,
) -> Option<ReplacedWork> {
    let run = &stalled.run;
    let checkout = replacement_checkout(world, stalled, work).ok()?;
    let entry = slots.take(world, &Role::of_stage(run.stage), &run.repo, SlotGate::Respected).ok()?;
    Some(match work {
        StalledWork::Issue(issue) => ReplacedWork::Issue {
            plan: Box::new(DispatchPlan { issue: issue.clone(), entry, fingerprint: run.fingerprint.clone()? }),
            denial: standing_denial(world, run.stage, issue).map(Box::new),
        },
        StalledWork::PullRequest(pr) => ReplacedWork::PullRequest {
            pr: Box::new(pr.clone()),
            issue: issue_of(world, stalled, work),
            checkout: checkout.map(|checkout| checkout.path.clone()),
            entry: Box::new(entry),
        },
    })
}

/// Returns the denial that a new agent at the spec stage of `issue` answers.
fn standing_denial(world: &WorldView<'_>, stage: AgentStage, issue: &QueuedIssue) -> Option<SpecDenial> {
    let spec = world.awaiting_handover(&issue.repo, &issue.issue_id).filter(|_| stage == AgentStage::Spec)?;
    Some(denial(&issue.repo, &issue.issue_id, spec, spec.denied_ruling()?))
}
