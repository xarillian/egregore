//! What the operator's choice about an issue changes of its state.

use egregore_contracts::DaemonPollingState;
use egregore_contracts::issue_control::SlotGate;

use super::wait::{Wait, resolved};
use super::{Condition, Step, WaitsOn, WorkState, ordered};
use crate::daemon::slots::SkippedEntry;
use crate::ports::{ChosenIssue, StartChoice};

/// Where one issue is and what it waits for, before what the operator chose about it. A choice therefore shows at the
/// next read, without a pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnchosenState {
    pub step: Step,
    pub(super) waits: Vec<Wait>,
    /// The open pull request of an issue at [`Step::PullRequest`].
    pub pull_request: Option<u64>,
}

impl UnchosenState {
    /// Returns the state under what the operator chose about the issue, at `now` (Unix epoch seconds). `None` for a
    /// queued issue that they removed from the queue.
    #[must_use]
    pub fn under(&self, chosen: Option<&ChosenIssue>, now: u64) -> Option<WorkState> {
        if self.step == Step::Queued && chosen.is_some_and(ChosenIssue::is_left_out) {
            return None;
        }
        let waits = chosen.map_or_else(|| self.waits.clone(), |chosen| under_choice(self, chosen, now));
        Some(WorkState {
            step: self.step,
            conditions: ordered(resolved(waits.clone(), DaemonPollingState::Polling)),
            standby_conditions: ordered(resolved(waits, DaemonPollingState::Paused)),
            pull_request: self.pull_request,
        })
    }
}

fn under_choice(state: &UnchosenState, chosen: &ChosenIssue, now: u64) -> Vec<Wait> {
    let mut waits = state.waits.clone();
    match state.step {
        Step::Queued => {
            if chosen.has_start() {
                waits = started(waits, chosen);
            } else if let Some(until) = chosen.just_added(now) {
                waits.retain(|wait| !matches!(wait, Wait::Launch | Wait::Now(Condition::NotReady { .. })));
                waits.push(Wait::Now(Condition::JustAdded { until }));
            }
        }
        Step::PullRequest if chosen.is_held(now) => {
            let until = if chosen.choice.held_at.is_some() { None } else { chosen.just_released(now) };
            waits = waits.into_iter().map(|wait| held(wait, until)).collect();
        }
        Step::Spec | Step::SpecReview | Step::Implementation | Step::PullRequest | Step::Merged => {}
    }
    if chosen.choice.handover_slots == SlotGate::Skipped {
        waits = waits.into_iter().map(handed_over_without_slot).collect();
    }
    if chosen.is_paused() && state.step != Step::Merged {
        waits.retain(goes_on_while_paused);
        waits.push(Wait::Now(Condition::PausedByOperator));
    }
    waits
}

/// Returns the waits of a queued issue that the operator started: what a start skips no longer holds it. A new start can
/// wait for its undo time while the one before it is due.
fn started(waits: Vec<Wait>, chosen: &ChosenIssue) -> Vec<Wait> {
    let until = chosen.waiting_start().map(|(_, until)| until);
    let skips_triage = chosen.has_start_that(StartChoice::skips_triage);
    let skips_slots = chosen.has_start_that(StartChoice::skips_slots);
    let holds = |wait: &Wait| match wait {
        Wait::Now(hold) => !((skips_triage && is_triage_hold(hold)) || (skips_slots && is_slot_hold(hold))),
        Wait::Due(_) | Wait::Launch | Wait::HandOver(_) | Wait::Start(_) => false,
    };
    let mut waits: Vec<Wait> = waits.into_iter().filter(holds).collect();
    let shown = until.is_some() || waits.is_empty();
    waits.push(Wait::Start(shown.then_some(Condition::Starting { until })));
    waits
}

/// Returns whether issue triage, or what stands in for it, keeps an issue from its start.
const fn is_triage_hold(hold: &Condition) -> bool {
    matches!(hold, Condition::NotReady { .. } | Condition::UntrustedReady { .. } | Condition::StartWithOperator { .. })
}

/// Returns whether only full pools or a full project hold the work, and no cooldown.
fn is_slot_hold(hold: &Condition) -> bool {
    let is_full = |skipped: &[SkippedEntry]| skipped.iter().any(|entry| entry.reason.is_full_pool());
    matches!(hold, Condition::ProjectFull { .. })
        || matches!(hold, Condition::NoFreeSlot { skipped, .. } if is_full(skipped))
}

fn handed_over_without_slot(wait: Wait) -> Wait {
    match wait {
        Wait::HandOver(Some(hold)) if is_slot_hold(&hold) => Wait::HandOver(None),
        Wait::Now(_) | Wait::Due(_) | Wait::Launch | Wait::HandOver(_) | Wait::Start(_) => wait,
    }
}

/// Returns `wait`, or the operator's hold in place of the merge. `until` is when the undo time of a release ends.
fn held(wait: Wait, until: Option<u64>) -> Wait {
    if wait.condition() == Some(&Condition::Merge) { Wait::Now(Condition::HeldByOperator { until }) } else { wait }
}

/// Returns whether `wait` ends without an agent. Only an agent ends one that names no condition, apart from a triage run
/// on a head whose CI failed.
fn goes_on_while_paused(wait: &Wait) -> bool {
    wait.condition().is_some_and(|condition| condition.waits_on() != WaitsOn::Agent && !holds_agent(condition))
}

/// Returns whether `condition` holds only the start of an agent, or a message to one.
const fn holds_agent(condition: &Condition) -> bool {
    matches!(
        condition,
        Condition::NoFreeSlot { .. }
            | Condition::ProjectFull { .. }
            | Condition::AtMemoryLimit
            | Condition::AgentWithoutSlot { .. }
            | Condition::CiRepairDelay { .. }
            | Condition::NoAgent { .. }
            | Condition::Starting { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::{IssueAction, IssueChoice};

    #[test]
    fn only_a_hold_keeps_a_mergeable_pull_request_from_merging() {
        // Setup
        let mergeable =
            UnchosenState { step: Step::PullRequest, waits: vec![Wait::Now(Condition::Merge)], pull_request: Some(8) };
        let choices = [IssueAction::AddToQueue, IssueAction::Hold]
            .map(|action| ChosenIssue { choice: IssueChoice::default().after(action, 900), change: None });

        // Execute
        let conditions = choices.map(|chosen| mergeable.under(Some(&chosen), 1_000).map(|state| state.conditions));

        // Assert
        let expected = [Condition::Merge, Condition::HeldByOperator { until: None }];
        assert_eq!(conditions, expected.map(|condition| Some(vec![condition])));
    }
}
