//! Which actions the operator can take on an issue now.

use egregore_contracts::issue_control::IssueActionKind;

use crate::daemon::work_state::Step;
use crate::ports::ChosenIssue;

/// Whether an agent works on an issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentPresence {
    Live,
    Absent,
}

/// What decides the actions on an issue.
#[derive(Debug, Clone, Copy)]
pub struct IssueStanding<'a> {
    /// `None` for an issue that the queue does not list.
    pub step: Option<Step>,
    pub agent: AgentPresence,
    pub chosen: Option<&'a ChosenIssue>,
}

impl IssueStanding<'_> {
    /// Returns why the operator cannot take `action` on the issue now, or `None` when they can.
    #[must_use]
    pub fn refusal(&self, action: IssueActionKind) -> Option<&'static str> {
        let is_paused = self.chosen.is_some_and(ChosenIssue::is_paused);
        let is_held = self.chosen.is_some_and(|chosen| chosen.choice.held_at.is_some());
        let is_removed = self.chosen.is_some_and(|chosen| chosen.choice.is_removed());
        let has_begun = !matches!(self.step, None | Some(Step::Queued));
        match action {
            // A person can move an issue to a started stage too.
            IssueActionKind::Start => has_begun.then_some("Work on this issue has already begun."),
            IssueActionKind::Pause if is_paused => Some("This issue is paused already."),
            IssueActionKind::Pause => {
                let can_pause = self.agent == AgentPresence::Live || self.step == Some(Step::SpecReview);
                (!can_pause).then_some("No agent works on this issue.")
            }
            IssueActionKind::Resume => (!is_paused).then_some("This issue is not paused."),
            IssueActionKind::Hold if is_held => Some("You hold this issue already."),
            IssueActionKind::Hold => match self.step {
                None => Some("The queue does not list this issue."),
                Some(Step::Merged) => Some("Its pull request merged already."),
                Some(Step::Queued | Step::Spec | Step::SpecReview | Step::Implementation | Step::PullRequest) => None,
            },
            IssueActionKind::Release => (!is_held).then_some("You do not hold this issue."),
            IssueActionKind::AddToQueue => {
                (self.step.is_some() && !is_removed).then_some("The queue lists this issue already.")
            }
            IssueActionKind::RemoveFromQueue if has_begun => {
                Some("egregore already started this issue. Pause it instead.")
            }
            // Issue triage can move an issue out of the tracker's listing and still ask the operator about it.
            IssueActionKind::RemoveFromQueue => is_removed.then_some("You removed this issue already."),
            IssueActionKind::BringBack => (!is_removed).then_some("You did not remove this issue."),
        }
    }

    /// Returns the actions that the daemon takes on a listed issue now. Leaves out a start while one stands, which another
    /// start would replace, and [`IssueActionKind::BringBack`], which takes a whole project.
    #[must_use]
    pub fn allowed_actions(&self) -> Vec<IssueActionKind> {
        let has_start = self.chosen.is_some_and(ChosenIssue::has_start);
        let is_offered = |action: &IssueActionKind| match action {
            IssueActionKind::Start => !has_start,
            IssueActionKind::Pause
            | IssueActionKind::Resume
            | IssueActionKind::Hold
            | IssueActionKind::Release
            | IssueActionKind::AddToQueue
            | IssueActionKind::RemoveFromQueue => true,
            IssueActionKind::BringBack => false,
        };
        IssueActionKind::ALL.into_iter().filter(is_offered).filter(|action| self.refusal(*action).is_none()).collect()
    }
}

#[cfg(test)]
mod tests {
    use egregore_contracts::issue_control::IssueActionKind::{
        self, AddToQueue, Hold, Pause, Release, RemoveFromQueue, Resume, Start,
    };
    use egregore_contracts::issue_control::{IssueTriageGate, SlotGate};

    use super::{AgentPresence, IssueStanding};
    use crate::daemon::work_state::Step;
    use crate::ports::{ChosenIssue, IssueAction, IssueChoice, StartChoice};

    fn allowed(step: Option<Step>, agent: AgentPresence, choice: IssueChoice) -> Vec<IssueActionKind> {
        let chosen = ChosenIssue { choice, change: None };
        IssueStanding { step, agent, chosen: Some(&chosen) }.allowed_actions()
    }

    #[test]
    fn each_step_allows_the_actions_that_can_still_change_it() {
        // Setup
        let steps = [
            (None, AgentPresence::Absent),
            (Some(Step::Queued), AgentPresence::Absent),
            (Some(Step::Spec), AgentPresence::Live),
            (Some(Step::SpecReview), AgentPresence::Absent),
            (Some(Step::Implementation), AgentPresence::Live),
            (Some(Step::Implementation), AgentPresence::Absent),
            (Some(Step::PullRequest), AgentPresence::Live),
            (Some(Step::Merged), AgentPresence::Absent),
        ];

        // Execute
        let allowed = steps.map(|(step, agent)| allowed(step, agent, IssueChoice::default()));

        // Assert
        let expected: [&[IssueActionKind]; 8] = [
            &[Start, AddToQueue, RemoveFromQueue],
            &[Start, Hold, RemoveFromQueue],
            &[Pause, Hold],
            &[Pause, Hold],
            &[Pause, Hold],
            &[Hold],
            &[Pause, Hold],
            &[],
        ];
        assert_eq!(allowed, expected.map(<[_]>::to_vec));
    }

    #[test]
    fn a_choice_that_stands_allows_only_what_takes_it_back() {
        // Setup
        let after = |action| IssueChoice::default().after(action, 100);
        let start = StartChoice { triage: IssueTriageGate::Respected, slots: SlotGate::Respected, at: 100 };

        // Execute
        let paused = allowed(Some(Step::Implementation), AgentPresence::Live, after(IssueAction::Pause));
        let held = allowed(Some(Step::PullRequest), AgentPresence::Absent, after(IssueAction::Hold));
        let started = allowed(Some(Step::Queued), AgentPresence::Absent, after(IssueAction::Start(start)));
        let removed = allowed(None, AgentPresence::Absent, after(IssueAction::RemoveFromQueue));

        // Assert
        assert_eq!(paused, [Resume, Hold]);
        assert_eq!(held, [Release]);
        assert_eq!(started, [Hold, RemoveFromQueue]);
        assert_eq!(removed, [Start, AddToQueue]);
    }
}
