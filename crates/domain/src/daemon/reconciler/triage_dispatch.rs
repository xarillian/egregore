//! Dispatches review triage for a pull request whose head CI concluded, on a forge that cannot trigger it itself.

use crate::daemon::effect::Intent;
use crate::daemon::world::WorldView;
use crate::ports::HeadCi;

use super::Reconciler;

/// Starts review triage once per pull request head whose CI has concluded and that carries no verdict yet.
#[derive(Debug, Clone, Copy, Default)]
pub struct TriageDispatch;

impl Reconciler for TriageDispatch {
    fn name(&self) -> &'static str {
        "triage dispatch"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        world
            .snapshot
            .projects
            .iter()
            .filter(|project| project.forge.dispatches_triage())
            .flat_map(|project| {
                project.open_prs.as_ref().map(Vec::as_slice).unwrap_or_default().iter().filter_map(|pr| {
                    let concluded = matches!(pr.ci, HeadCi::Passed | HeadCi::Failed(_));
                    (concluded && pr.review_triage.is_none())
                        .then(|| Intent::dispatch_triage(project.repo.clone(), pr.number, pr.head_sha.clone()))
                })
            })
            .collect()
    }
}
