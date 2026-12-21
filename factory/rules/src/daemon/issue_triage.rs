//! Triages the offered issues the daemon would launch now, on trackers where it triages at pickup.

use crate::daemon::Stage;
use crate::daemon::effect::Intent;
use crate::daemon::reconciler::{Reconciler, forecast_dispatch};
use crate::daemon::world::WorldView;

/// Triages each offered issue the dispatch forecast would launch in this pass. The forecast already leaves out an issue
/// that is claimed, blocked, in a project whose default branch is red, or beyond the free slots, so none of those is
/// triaged.
#[derive(Debug, Clone, Copy, Default)]
pub struct IssueTriage;

impl Reconciler for IssueTriage {
    fn name(&self) -> &'static str {
        "issue triage"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        forecast_dispatch(world)
            .dispatched
            .into_iter()
            .filter(|plan| plan.issue.stage == Stage::Triage)
            .filter(|plan| !world.passed_triage(&plan.issue.repo, &plan.issue.issue_id))
            .map(|plan| Intent::triage_issue(plan.issue.repo, plan.issue.issue_id))
            .collect()
    }
}
