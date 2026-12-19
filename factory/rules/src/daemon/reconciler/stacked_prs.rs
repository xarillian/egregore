use crate::daemon::effect::{Intent, MessagePurpose, StackOutcome, StackSettlement};
use crate::daemon::implementing_agent::ImplementingAgent;
use crate::daemon::slots::Slots;
use crate::daemon::world::{ProjectWorld, StackedPullRequest, WorldView};
use crate::ports::{BranchPullRequestState, OpenPullRequest, RepoId};

use super::Reconciler;

/// Records factory pull requests stacked on another pull request's branch, and settles them once that pull request
/// merges or closes.
#[derive(Debug, Clone, Copy, Default)]
pub struct StackedPullRequests;

impl Reconciler for StackedPullRequests {
    fn name(&self) -> &'static str {
        "stacked pull requests"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let mut slots = Slots::from_world(world);
        let mut intents = Vec::new();
        for project in &world.snapshot.projects {
            intents.extend(record_intents(project));
            intents.extend(settle_intents(world, &mut slots, project));
        }
        intents
    }
}

/// Records each factory pull request whose base is the head branch of another open factory pull request, once per
/// base it sits on.
fn record_intents(project: &ProjectWorld) -> Vec<Intent> {
    let factory = project.factory_pull_requests();
    let recorded = project.stacked_prs.as_ref().map_or(&[][..], Vec::as_slice);
    factory
        .iter()
        .filter(|pr| factory.iter().any(|underneath| underneath.head_ref == pr.base_ref))
        .filter(|pr| !recorded.iter().any(|entry| entry.pr_number == pr.number && entry.recorded_base == pr.base_ref))
        .map(|pr| Intent::record_stacked_base(project.repo.clone(), pr.number, pr.base_ref.clone()))
        .collect()
}

fn settle_intents(world: &WorldView<'_>, slots: &mut Slots, project: &ProjectWorld) -> Vec<Intent> {
    let (Some(stacked), Some(open_prs)) = (project.stacked_prs.as_ref(), project.open_prs.as_ref()) else {
        return Vec::new();
    };
    let mut intents = Vec::new();
    for (pr, settlement) in stacked.iter().filter_map(|entry| settlement(&project.repo, open_prs, entry)) {
        let on_recorded_base = pr.base_ref == settlement.recorded_base;
        match &settlement.outcome {
            StackOutcome::Merged { new_base, .. } if on_recorded_base => {
                intents.push(Intent::change_stacked_base(&settlement, new_base));
            }
            StackOutcome::Merged { new_base, .. } if pr.base_ref == *new_base => {}
            StackOutcome::Closed if on_recorded_base => {}
            // The pull request moved on, by hand or one level down a stack, and a later row tracks its new base.
            StackOutcome::Merged { .. } | StackOutcome::Closed => continue,
        }
        intents.extend(hand_over(world, slots, settlement, world.pr_agent(&project.repo, pr)));
    }
    intents
}

/// Returns the open stacked pull request and how the pull request underneath it ended, or `None` while that one is
/// open or the stacked one has closed.
fn settlement<'a>(
    repo: &RepoId,
    open_prs: &'a [OpenPullRequest],
    entry: &StackedPullRequest,
) -> Option<(&'a OpenPullRequest, StackSettlement)> {
    let pr = open_prs.iter().find(|pr| pr.number == entry.pr_number)?;
    let underneath = entry.underneath.as_ref()?;
    let outcome = match &underneath.state {
        BranchPullRequestState::Open => return None,
        BranchPullRequestState::Merged { merge_commit_sha } => {
            StackOutcome::Merged { merge_commit_sha: merge_commit_sha.clone(), new_base: underneath.base_ref.clone() }
        }
        BranchPullRequestState::Closed => StackOutcome::Closed,
    };
    let settlement = StackSettlement {
        repo: repo.clone(),
        pr_number: pr.number,
        head_ref: pr.head_ref.clone(),
        recorded_base: entry.recorded_base.clone(),
        underneath: underneath.number,
        outcome,
    };
    Some((pr, settlement))
}

/// Tells `agent`, the one carrying the pull request's fingerprint, once it has a slot, or settles the hand-over silently
/// when no live agent carries it or the pull request has none. A busy agent, or one whose harness has no slot to give,
/// hears of it on a later pass.
fn hand_over(
    world: &WorldView<'_>,
    slots: &mut Slots,
    settlement: StackSettlement,
    agent: ImplementingAgent<'_>,
) -> Option<Intent> {
    match agent {
        ImplementingAgent::Ready(terminal) => Some(match slots.grant(world, terminal) {
            Ok(()) => Intent::message_stack_settled(settlement, terminal.address.clone()),
            Err(reason) => {
                let repo = settlement.repo.clone();
                let purpose = MessagePurpose::StackSettled(Box::new(settlement));
                Intent::hold_message(repo, &terminal.address, &purpose, &reason)
            }
        }),
        ImplementingAgent::Absent => Some(Intent::conclude_stack_handover(&settlement)),
        // An agent stopped on an error still owns the pull request, so it hears once the maintainer resumes it.
        ImplementingAgent::Busy | ImplementingAgent::Errored(_) => None,
    }
}
