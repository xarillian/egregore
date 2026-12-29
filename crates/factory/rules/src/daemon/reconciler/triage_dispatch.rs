//! Dispatches review triage for a pull request whose head CI concluded, on a forge that cannot trigger it itself.

use crate::config::ReviewRuns;
use crate::daemon::effect::Intent;
use crate::daemon::world::{ProjectWorld, WorldView};
use crate::ports::{HeadCi, OpenPullRequest};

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
            .flat_map(|project| {
                let open_prs = project.open_prs.as_ref().map(Vec::as_slice).unwrap_or_default();
                open_prs
                    .iter()
                    .filter(|pr| is_triage_due(project, pr))
                    .map(|pr| Intent::dispatch_triage(project.repo.clone(), pr.number, pr.head_sha.clone()))
            })
            .collect()
    }
}

/// Returns whether the daemon has yet to start review triage in CI on `pr`: its forge cannot trigger it itself, CI
/// concluded, and the head carries no verdict.
pub(crate) fn is_triage_due(project: &ProjectWorld, pr: &OpenPullRequest) -> bool {
    let concluded = matches!(pr.ci, HeadCi::Passed | HeadCi::Failed(_));
    project.review_runs == ReviewRuns::Ci
        && project.forge.dispatches_triage()
        && concluded
        && pr.review_triage.is_none()
}
