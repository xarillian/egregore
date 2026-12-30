//! Withdraws the questions that issue triage put to the operator once their answers would no longer count.

use crate::daemon::Stage;
use crate::daemon::effect::{Effect, Intent};
use crate::daemon::world::{ProjectWorld, WorldView};

use super::Reconciler;

/// Reconciles issues that wait for the operator to say whether to start them. A question goes when its issue left the
/// triage stage or the listing, and it is checked against the issue's text on each pass while the issue waits. An
/// issue whose question went is triaged again in the same pass if it is still offered.
#[derive(Debug, Clone, Copy, Default)]
pub struct IssueQuestions;

impl Reconciler for IssueQuestions {
    fn name(&self) -> &'static str {
        "issue questions"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        world.snapshot.projects.iter().flat_map(|project| questions_of(world, project)).collect()
    }
}

/// Returns one intent for each question about an issue of `project`, or none when the pass could not list the issues.
fn questions_of(world: &WorldView<'_>, project: &ProjectWorld) -> Vec<Intent> {
    let Some(issues) = project.issues.as_ref() else {
        return Vec::new();
    };
    let slug = project.repo.to_string();
    world
        .open_issue_questions()
        .filter(|question| question.repo == slug)
        .map(|question| {
            let thread = question.thread.clone();
            let offered = issues
                .iter()
                .find(|issue| issue.stage == Stage::Triage && question.is_about(&project.repo, &issue.issue_id));
            let effect = match offered {
                Some(issue) => Effect::RecheckIssueQuestion { issue_id: issue.issue_id.clone(), thread },
                None => Effect::WithdrawIssueQuestion { thread },
            };
            Intent { repo: project.repo.clone(), key: None, effect }
        })
        .collect()
}
