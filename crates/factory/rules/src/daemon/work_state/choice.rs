//! What the operator's choice about an issue changes of its state.

use egregore_contracts::DaemonPollingState;
use egregore_contracts::issue_control::SlotGate;

use super::wait::{Wait, resolved};
use super::{Condition, Step, WaitsOn, WorkState, operator_hold, ordered};
use crate::daemon::slots::SkippedEntry;
use crate::ports::{ChosenIssue, PullRequestAction, PullRequestChange, PullRequestChangeState, StartChoice};

/// Where one issue is and what it waits for, before what the operator chose about it. A choice therefore shows at the
/// next read, without a pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnchosenState {
    pub step: Step,
    pub(super) waits: Vec<Wait>,
    /// The open pull request of an issue at [`Step::PullRequest`], or of one at [`Step::Implementation`] that the operator
    /// sent back.
    pub pull_request: Option<PullRequestHead>,
}

/// The version of a pull request that a state was read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestHead {
    pub number: u64,
    pub sha: String,
}

impl UnchosenState {
    /// Returns the state under what the operator chose about the issue, at `now` (Unix epoch seconds), and under
    /// `change`, which they made to its pull request since the state was read. `None` for a queued issue that they removed
    /// from the queue. A change of another head changes nothing.
    #[must_use]
    pub fn under(
        &self,
        chosen: Option<&ChosenIssue>,
        change: Option<&PullRequestChange>,
        now: u64,
    ) -> Option<WorkState> {
        if self.step == Step::Queued && chosen.is_some_and(ChosenIssue::is_left_out) {
            return None;
        }
        let is_own_hold = |condition: &Condition| {
            *condition == Condition::Merge && chosen.is_some_and(|chosen| chosen.choice.held_at.is_some())
        };
        let is_held = |condition: &Condition| operator_hold(condition).is_some() || is_own_hold(condition);
        let changed = change.and_then(|change| self.changed_by(change, is_held));
        let state = changed.as_ref().unwrap_or(self);
        let waits = chosen.map_or_else(|| state.waits.clone(), |chosen| under_choice(state, chosen, now));
        Some(WorkState {
            step: state.step,
            conditions: ordered(resolved(waits.clone(), DaemonPollingState::Polling)),
            standby_conditions: ordered(resolved(waits, DaemonPollingState::Paused)),
            pull_request: state.pull_request.as_ref().map(|head| head.number),
        })
    }

    /// Returns the state once `change` takes its pull request from the operator, or `None` when the change is about another
    /// head or no condition `is_held` picks waits for the operator.
    fn changed_by(&self, change: &PullRequestChange, is_held: impl Fn(&Condition) -> bool) -> Option<Self> {
        self.pull_request.as_ref().filter(|head| head.sha == change.pull_request.head_sha)?;
        let (held, mut waits): (Vec<_>, Vec<_>) =
            self.waits.iter().cloned().partition(|wait| wait.condition().is_some_and(&is_held));
        if held.is_empty() {
            return None;
        }
        let (step, wait) = match change.action {
            PullRequestAction::Approve => {
                let is_waiting = change.state == PullRequestChangeState::Waiting;
                let until = is_waiting.then(|| change.undo_until_ms.div_ceil(1000));
                (self.step, Wait::Now(Condition::Approving { until }))
            }
            PullRequestAction::SendBack => (Step::Implementation, Wait::Due(Some(Condition::Implementing))),
        };
        waits.push(wait);
        Some(Self { step, waits, pull_request: self.pull_request.clone() })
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
        let mergeable = UnchosenState {
            step: Step::PullRequest,
            waits: vec![Wait::Now(Condition::Merge)],
            pull_request: Some(PullRequestHead { number: 8, sha: "sha-8".to_owned() }),
        };
        let choices = [IssueAction::AddToQueue, IssueAction::Hold]
            .map(|action| ChosenIssue { choice: IssueChoice::default().after(action, 900), change: None });

        // Execute
        let conditions =
            choices.map(|chosen| mergeable.under(Some(&chosen), None, 1_000).map(|state| state.conditions));

        // Assert
        let expected = [Condition::Merge, Condition::HeldByOperator { until: None }];
        assert_eq!(conditions, expected.map(|condition| Some(vec![condition])));
    }
}
