use crate::daemon::effect::Intent;
use crate::daemon::world::{ProjectWorld, WorldView};
use crate::daemon::{QueuedIssue, Stage};
use crate::ports::StartChoice;

use super::Reconciler;

/// Moves each issue that the operator added or started to the triage stage, when it is at no stage or was
/// under-specified. Moves it once for each time the operator adds or starts it, so what triage sends back stays back.
#[derive(Debug, Clone, Copy, Default)]
pub struct OfferAdded;

impl Reconciler for OfferAdded {
    fn name(&self) -> &'static str {
        "offer added issues"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let of_project = |project| offers(world, project);
        world.snapshot.projects.iter().flat_map(of_project).collect()
    }
}

fn offers(world: &WorldView<'_>, project: &ProjectWorld) -> Vec<Intent> {
    let offer = |issue: &QueuedIssue| {
        let (repo, issue_id) = (&project.repo, &issue.issue_id);
        let added_at = world.chosen(repo, issue_id)?.choice.added_at()?;
        let skips_triage = world.start_of(repo, issue_id).is_some_and(StartChoice::skips_triage);
        let waits = skips_triage || world.is_paused(repo, issue_id) || world.just_added(repo, issue_id).is_some();
        (!waits && is_outside_triage(project, issue))
            .then(|| Intent::offer_issue(repo.clone(), issue_id.clone(), added_at))
    };
    project.issues.as_ref().into_iter().flatten().filter_map(offer).collect()
}

/// Returns whether `issue` is at no stage, or triage judged it under-specified before.
fn is_outside_triage(project: &ProjectWorld, issue: &QueuedIssue) -> bool {
    project.unstaged.contains(&issue.issue_id)
        || issue.stage == Stage::UnderSpecified
        || project.left_judged_in_place(issue)
}
