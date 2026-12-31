use crate::daemon::effect::Intent;
use crate::daemon::world::{Observed, WorldView};
use crate::ports::{Stage, StartChoice};
use crate::triage::label_gate::{StageGate, gate_ready_transition};

use super::Reconciler;

/// Reverts any open issue moved to `Ready` by an unauthorized actor back to its prior stage.
///
/// Acts only on issues the tracker lists, so the `[tracker]` project and assignee filters bound what it may revert,
/// comment on, or claim. Leaves an issue alone that the operator started without issue triage, or whose addition to the
/// queue they can still undo.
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
            for issue in issues.iter().filter(|issue| issue.stage == Stage::Ready) {
                let chosen = world.chosen(&project.repo, &issue.issue_id);
                let skips_triage = chosen.is_some_and(|chosen| chosen.has_start_that(StartChoice::skips_triage));
                let is_undoable = world.just_added(&project.repo, &issue.issue_id).is_some();
                if skips_triage || is_undoable || world.is_issue_reverted(&project.repo, &issue.issue_id) {
                    continue;
                }
                let Some(actor) = issue.stage_actor.as_deref() else {
                    continue;
                };
                if let StageGate::Revert { target, note } =
                    gate_ready_transition(Some(actor), &project.maintainer, issue.previous_stage)
                {
                    intents.push(Intent::revert_ready_stage(
                        project.repo.clone(),
                        issue.issue_id.clone(),
                        actor.to_owned(),
                        target,
                        note,
                    ));
                }
            }
        }
        intents
    }
}
