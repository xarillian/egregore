//! Puts each change that lints hold before the operator.

use crate::daemon::effect::Intent;
use crate::daemon::operator_send_back::operator_sent_back;
use crate::daemon::world::{ProjectWorld, WorldView};
use crate::triage::lints::is_lint_hold;

use super::Reconciler;

/// Reconciles pull requests whose `Lints` status holds them for the operator.
#[derive(Debug, Clone, Copy, Default)]
pub struct LintHolds;

impl Reconciler for LintHolds {
    fn name(&self) -> &'static str {
        "lint holds"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        world.snapshot.projects.iter().flat_map(|project| holds(world, project)).collect()
    }
}

/// Returns one intent for each held head whose report was read, so a hold whose report could not be read waits a pass.
/// A head that the operator sent back waits for its agent, and gets none.
fn holds(world: &WorldView<'_>, project: &ProjectWorld) -> Vec<Intent> {
    let (Some(open_prs), Some(reports)) = (project.open_prs.as_ref(), project.lint_reports.as_ref()) else {
        return Vec::new();
    };
    open_prs
        .iter()
        .filter(|pr| operator_sent_back(world, project, pr).is_none())
        .filter_map(|pr| {
            let status = project.uncleared_lints(pr).filter(|status| is_lint_hold(&status.verdict))?;
            let report = reports.get(&pr.number)?.clone();
            let description = status.verdict.description.clone();
            Some(Intent::post_lint_hold(project.repo.clone(), pr.number, pr.head_sha.clone(), description, report))
        })
        .collect()
}
