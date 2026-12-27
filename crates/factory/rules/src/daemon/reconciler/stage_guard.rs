use crate::daemon::effect::Intent;
use crate::daemon::world::{Observed, WorldView};
use crate::triage::label_gate::revert_ready;

use super::Reconciler;

/// Reverts any open issue moved to `Ready` by an unauthorized actor back to its prior stage.
///
/// Acts only on issues the tracker lists, so the `[tracker]` project and assignee filters bound what it may revert,
/// comment on, or claim.
#[derive(Debug, Clone, Copy, Default)]
pub struct StageGuard;

impl Reconciler for StageGuard {
    fn name(&self) -> &'static str {
        "stage guard"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let mut intents = Vec::new();
        for project in &world.snapshot.projects {
            let Observed::Fresh(issues) = &project.issues else {
                continue;
            };
            for issue in issues {
                let Some(actor) = issue.untrusted_ready_marker(&project.maintainer) else {
                    continue;
                };
                if world.is_issue_reverted(&project.repo, &issue.issue_id) {
                    continue;
                }
                let (target, note) = revert_ready(actor, issue.previous_stage);
                intents.push(Intent::revert_ready_stage(
                    project.repo.clone(),
                    issue.issue_id.clone(),
                    actor.to_owned(),
                    target,
                    note,
                ));
            }
        }
        intents
    }
}
