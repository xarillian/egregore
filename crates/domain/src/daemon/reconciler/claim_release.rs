use crate::daemon::effect::Intent;
use crate::daemon::world::{Observed, WorldView};

use super::Reconciler;

/// Releases factory stage labels from closed issues.
#[derive(Debug, Clone, Copy, Default)]
pub struct ClaimRelease;

impl Reconciler for ClaimRelease {
    fn name(&self) -> &'static str {
        "claim release"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let mut intents = Vec::new();
        for project in &world.snapshot.projects {
            let Observed::Fresh(closed_issues) = &project.closed_issues else {
                continue;
            };
            for issue in closed_issues {
                intents.push(Intent::release_issue(project.repo.clone(), issue.clone()));
            }
        }
        intents
    }
}
