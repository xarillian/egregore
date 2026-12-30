use crate::daemon::effect::Intent;
use crate::daemon::world::WorldView;
use crate::ports::Stage;

use super::Reconciler;
use super::dispatch::is_pickup_candidate;

/// Reconciles each issue whose agent an earlier pass launched without claiming the issue, as when the tracker refused the
/// claim or the daemon exited, into the claim. Dispatch does not plan it, because it holds an issue whose fingerprint an
/// agent carries.
///
/// Claims an issue in progress again too, since the tracker can have taken a claim that the ledger did not record. Leaves
/// one that this pass moved, since a claim would move it back.
#[derive(Debug, Clone, Copy, Default)]
pub struct MissingClaims;

impl Reconciler for MissingClaims {
    fn name(&self) -> &'static str {
        "missing claims"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let mut claims = Vec::new();
        for project in &world.snapshot.projects {
            for issue in project.issues.as_ref().into_iter().flatten() {
                let is_in_progress = issue.stage == Stage::InProgress && !world.was_moved(&issue.repo, &issue.issue_id);
                if (is_in_progress || is_pickup_candidate(world, project, issue))
                    && world.has_agent_without_claim(&issue.repo, &issue.issue_id)
                {
                    let episode = world.claim_episode(&issue.repo, &issue.issue_id);
                    claims.push(Intent::claim_issue(issue.repo.clone(), issue.issue_id.clone(), episode));
                }
            }
        }
        claims
    }
}
