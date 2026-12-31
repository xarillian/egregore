//! Triages the offered issues the daemon would launch now, on trackers where it triages in the queue.

use crate::daemon::Stage;
use crate::daemon::effect::Intent;
use crate::daemon::reconciler::{Reconciler, forecast_dispatch};
use crate::daemon::world::WorldView;
use crate::ports::StartChoice;

/// Most issues one pass triages, so a queue of issues that fail or left the triage stage cannot hold a pass open.
const MAX_ISSUES_TRIAGED_PER_PASS: usize = 10;

/// Triages each offered issue the dispatch forecast would launch in this pass. The forecast already leaves out an issue
/// that is claimed, blocked, in a project whose default branch is red, or beyond the free slots, so none of those is
/// triaged. The executor asks again after each issue that leaves the queue, so the next waiting issue is offered the freed
/// slot until the pass has triaged ten issues. Leaves out an issue that the operator started without issue triage.
#[derive(Debug, Clone, Copy, Default)]
pub struct IssueTriage;

impl Reconciler for IssueTriage {
    fn name(&self) -> &'static str {
        "issue triage"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let remaining = MAX_ISSUES_TRIAGED_PER_PASS.saturating_sub(world.overlay.triaged_issues());
        forecast_dispatch(world)
            .dispatched
            .into_iter()
            .filter(|plan| plan.issue.stage == Stage::Triage)
            .filter(|plan| !world.passed_triage(&plan.issue.repo, &plan.issue.issue_id))
            .filter(|plan| {
                !world.start_of(&plan.issue.repo, &plan.issue.issue_id).is_some_and(StartChoice::skips_triage)
            })
            .take(remaining)
            .map(|plan| Intent::triage_issue(plan.issue.repo, plan.issue.issue_id))
            .collect()
    }
}
