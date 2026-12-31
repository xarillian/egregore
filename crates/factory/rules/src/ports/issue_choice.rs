//! What the operator chose about single issues, and the port that stores it.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub use egregore_contracts::issue_control::{IssueActionKind, IssueChangeState, IssueTriageGate, SlotGate};

use crate::error::Result;

use super::{IssueId, RepoId};

/// The operator's word on whether the queue lists an issue, whatever `[pickup]` matches. Times are Unix epoch seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueChoice {
    Added {
        at: u64,
    },
    /// The operator added it, and a claim took it since. The queue goes on listing it.
    Taken,
    Removed {
        at: u64,
    },
}

/// The operator's order to start an issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartChoice {
    pub triage: IssueTriageGate,
    pub slots: SlotGate,
    /// When the operator asked (Unix epoch seconds).
    pub at: u64,
}

impl StartChoice {
    #[must_use]
    pub fn skips_triage(self) -> bool {
        self.triage == IssueTriageGate::Skipped
    }

    #[must_use]
    pub fn skips_slots(self) -> bool {
        self.slots == SlotGate::Skipped
    }
}

/// What the operator chose about one issue.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueChoice {
    pub queue: Option<QueueChoice>,
    /// When the operator paused it (Unix epoch seconds).
    pub paused_at: Option<u64>,
    /// When the operator held its pull request (Unix epoch seconds).
    pub held_at: Option<u64>,
    /// The start that no claim has taken yet.
    pub start: Option<StartChoice>,
    /// The slot gate of the start that the last claim took, for the launch that takes over the issue's spec.
    pub handover_slots: SlotGate,
}

/// What the operator does to an issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueAction {
    Start(StartChoice),
    Pause,
    Resume,
    Hold,
    Release,
    AddToQueue,
    RemoveFromQueue,
    BringBack,
}

impl IssueAction {
    #[must_use]
    pub const fn kind(self) -> IssueActionKind {
        match self {
            Self::Start(_) => IssueActionKind::Start,
            Self::Pause => IssueActionKind::Pause,
            Self::Resume => IssueActionKind::Resume,
            Self::Hold => IssueActionKind::Hold,
            Self::Release => IssueActionKind::Release,
            Self::AddToQueue => IssueActionKind::AddToQueue,
            Self::RemoveFromQueue => IssueActionKind::RemoveFromQueue,
            Self::BringBack => IssueActionKind::BringBack,
        }
    }

    /// Returns whether the action applies only once it can no longer be undone.
    #[must_use]
    pub const fn waits(self) -> bool {
        self.kind().waits()
    }
}

impl IssueChoice {
    /// Returns the choice once `action`, taken at `at` (Unix epoch seconds), applies to this one.
    ///
    /// A start also resumes the issue and adds it to the queue. A removal drops a start that no claim took.
    #[must_use]
    pub const fn after(mut self, action: IssueAction, at: u64) -> Self {
        match action {
            IssueAction::Start(start) => {
                self.queue = Some(QueueChoice::Added { at: start.at });
                self.paused_at = None;
                self.start = Some(start);
            }
            IssueAction::Pause => self.paused_at = Some(at),
            IssueAction::Resume => self.paused_at = None,
            IssueAction::Hold => self.held_at = Some(at),
            IssueAction::Release => self.held_at = None,
            IssueAction::AddToQueue => self.queue = Some(QueueChoice::Added { at }),
            IssueAction::RemoveFromQueue => {
                self.queue = Some(QueueChoice::Removed { at });
                self.start = None;
            }
            IssueAction::BringBack => self.queue = None,
        }
        self
    }

    /// Returns the choice once a claim took its start.
    #[must_use]
    pub fn claimed(mut self) -> Self {
        self.handover_slots = self.start.take().map_or(SlotGate::Respected, |start| start.slots);
        self.queue = self.queue.map(|queue| match queue {
            QueueChoice::Added { .. } | QueueChoice::Taken => QueueChoice::Taken,
            QueueChoice::Removed { .. } => queue,
        });
        self
    }

    #[must_use]
    pub const fn is_removed(&self) -> bool {
        matches!(self.queue, Some(QueueChoice::Removed { .. }))
    }

    /// Returns whether the queue lists the issue whatever `[pickup]` matches.
    #[must_use]
    pub const fn is_added(&self) -> bool {
        matches!(self.queue, Some(QueueChoice::Added { .. } | QueueChoice::Taken))
    }

    /// Returns when the operator added the issue to the queue, or `None` when they did not or a claim took it since.
    #[must_use]
    pub const fn added_at(&self) -> Option<u64> {
        match self.queue {
            Some(QueueChoice::Added { at }) => Some(at),
            Some(QueueChoice::Taken | QueueChoice::Removed { .. }) | None => None,
        }
    }
}

/// The last change of an issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueChange {
    /// Never used twice, so the ID of an earlier change undoes nothing.
    pub id: u64,
    pub repo: RepoId,
    pub issue: IssueId,
    pub action: IssueAction,
    /// The choice that an undo restores.
    pub before: IssueChoice,
    /// When the change can no longer be undone (milliseconds since the Unix epoch).
    pub undo_until_ms: u64,
    pub undo_ms: u64,
    pub state: IssueChangeState,
}

impl IssueChange {
    /// Returns whether a new change of kind `next` applies this one, which waits, before its own. One of the same kind takes
    /// its place without applying it, so that an undo takes back both.
    #[must_use]
    pub fn is_settled_by(&self, next: IssueActionKind) -> bool {
        self.state == IssueChangeState::Waiting && self.action.kind() != next
    }
}

/// The time in which a change can be undone, in milliseconds since the Unix epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UndoTime {
    pub from_ms: u64,
    pub length_ms: u64,
}

impl UndoTime {
    #[must_use]
    pub const fn until_ms(self) -> u64 {
        self.from_ms.saturating_add(self.length_ms)
    }

    /// Returns when the change is made, in Unix epoch seconds.
    #[must_use]
    pub const fn from_secs(self) -> u64 {
        self.from_ms / 1000
    }
}

/// What the operator chose about an issue, with the last change of it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChosenIssue {
    pub choice: IssueChoice,
    pub change: Option<IssueChange>,
}

impl ChosenIssue {
    /// Returns when the undo time of a `kind` change ends (Unix epoch seconds, rounded up), while it runs at `now`.
    fn undo_of(&self, kind: IssueActionKind, now: u64) -> Option<u64> {
        let change = self.change.as_ref().filter(|change| change.action.kind() == kind)?;
        let runs = change.state == IssueChangeState::Applied && change.undo_until_ms > now.saturating_mul(1000);
        runs.then(|| change.undo_until_ms.div_ceil(1000))
    }

    /// Returns when the undo time of adding the issue ends, while it runs at `now` (Unix epoch seconds).
    #[must_use]
    pub fn just_added(&self, now: u64) -> Option<u64> {
        self.undo_of(IssueActionKind::AddToQueue, now).or_else(|| self.undo_of(IssueActionKind::BringBack, now))
    }

    /// Returns when the undo time of releasing the pull request ends, while it runs at `now` (Unix epoch seconds).
    #[must_use]
    pub fn just_released(&self, now: u64) -> Option<u64> {
        self.undo_of(IssueActionKind::Release, now)
    }

    #[must_use]
    pub const fn is_paused(&self) -> bool {
        self.choice.paused_at.is_some()
    }

    /// Returns whether the pull request may not merge at `now` (Unix epoch seconds): the operator holds it, or can
    /// still undo its release.
    #[must_use]
    pub fn is_held(&self, now: u64) -> bool {
        self.choice.held_at.is_some() || self.just_released(now).is_some()
    }

    /// Returns whether the queue lists the issue whatever `[pickup]` matches: the operator added it, or started it.
    #[must_use]
    pub fn is_in_queue(&self) -> bool {
        self.choice.is_added() || self.has_start()
    }

    /// Returns whether the queue leaves the issue out until something claims it: the operator removed it, and has not
    /// started it since.
    #[must_use]
    pub fn is_left_out(&self) -> bool {
        self.choice.is_removed() && !self.has_start()
    }

    /// Returns whether the operator started the issue, and no claim took the start.
    #[must_use]
    pub fn has_start(&self) -> bool {
        self.has_start_that(|_| true)
    }

    /// Returns whether a start of the issue `skips` something, whether it is due or waits for its undo time.
    #[must_use]
    pub fn has_start_that(&self, skips: fn(StartChoice) -> bool) -> bool {
        self.choice.start.is_some_and(skips) || self.waiting_start().is_some_and(|(start, _)| skips(start))
    }

    /// Returns the start that waits for its undo time, with when that ends (Unix epoch seconds, rounded up).
    #[must_use]
    pub fn waiting_start(&self) -> Option<(StartChoice, u64)> {
        let change = self.change.as_ref().filter(|change| change.state == IssueChangeState::Waiting)?;
        let IssueAction::Start(start) = change.action else { return None };
        Some((start, change.undo_until_ms.div_ceil(1000)))
    }
}

/// The issues that the operator chose something about.
pub type ChosenIssues = BTreeMap<(RepoId, IssueId), ChosenIssue>;

/// Persistence port for the operator's choices about single issues. Each write is one transaction.
pub trait IssueChoiceStore {
    /// Returns the choice about each issue, with its last change.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on query failure or a stored row that does not parse.
    fn chosen_issues(&self) -> Result<ChosenIssues>;

    /// Records `action` on `issue` and returns the change. Applies it now unless [`IssueAction::waits`].
    ///
    /// Settles the issue's earlier change first: applies one that [`IssueChange::is_settled_by`] the action, and forgets
    /// any other that did not apply.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn change_issue(&self, repo: &RepoId, issue: &IssueId, action: IssueAction, undo: UndoTime) -> Result<IssueChange>;

    /// Records [`IssueAction::BringBack`] on each issue of `repo` that the operator removed and has not started since, and
    /// returns the changes.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn bring_back_removed(&self, repo: &RepoId, undo: UndoTime) -> Result<Vec<IssueChange>>;

    /// Applies the waiting change `id` and returns it, or `None` when it was undone, replaced, or applied before.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn settle_issue_change(&self, id: u64) -> Result<Option<IssueChange>>;

    /// Undoes the change `id` and returns it: restores the choice before one that applied, and drops one that did not.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::too_late_to_undo`] when the change was replaced or its undo time ended before
    /// `now_ms`, or [`crate::error::Error::Database`] on storage failure.
    fn undo_issue_change(&self, id: u64, now_ms: u64) -> Result<IssueChange>;

    /// Makes the change `id`, which the daemon did not apply, wait for a new undo time, and returns it.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Validation`] when no such change exists, or [`crate::error::Error::Database`] on
    /// storage failure.
    fn send_issue_change_again(&self, id: u64, undo: UndoTime) -> Result<IssueChange>;

    /// Marks each waiting change as not applied, for what an earlier daemon left behind.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn mark_issue_changes_not_applied(&self) -> Result<()>;

    /// Ends the start of `issue` once a claim took it. The hand-over of its spec keeps the slot gate.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn take_start(&self, repo: &RepoId, issue: &IssueId) -> Result<()>;

    /// Forgets the choices about the issues of `repo` that the ledger has as closed. A choice stays while a pull request of
    /// the issue is open, so that a hold keeps it from merging.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] on storage failure.
    fn drop_choices_of_closed_issues(&self, repo: &RepoId) -> Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: StartChoice = StartChoice { triage: IssueTriageGate::Skipped, slots: SlotGate::Respected, at: 900 };

    /// Returns an issue whose last change, `action`, can be undone until millisecond 1,005,500.
    fn changed(action: IssueAction, state: IssueChangeState) -> ChosenIssue {
        let change = IssueChange {
            id: 1,
            repo: RepoId::parse("acme/app").expect("repo"),
            issue: IssueId::GitHub(7),
            action,
            before: IssueChoice::default(),
            undo_until_ms: 1_005_500,
            undo_ms: 10_000,
            state,
        };
        ChosenIssue { choice: IssueChoice::default(), change: Some(change) }
    }

    #[test]
    fn only_a_start_and_a_resume_wait_for_the_undo_time() {
        // Setup
        let actions = [
            IssueAction::Start(START),
            IssueAction::Pause,
            IssueAction::Resume,
            IssueAction::Hold,
            IssueAction::Release,
            IssueAction::AddToQueue,
            IssueAction::RemoveFromQueue,
            IssueAction::BringBack,
        ];

        // Execute
        let waiting = actions.map(IssueAction::waits);

        // Assert
        assert_eq!(waiting, [true, false, true, false, false, false, false, false]);
    }

    #[test]
    fn a_new_change_applies_the_one_before_it_only_when_that_waits_and_is_of_another_kind() {
        // Setup
        let resume = |state| changed(IssueAction::Resume, state).change.expect("change");
        let cases = [
            (IssueChangeState::Waiting, IssueActionKind::Hold),
            (IssueChangeState::Waiting, IssueActionKind::Resume),
            (IssueChangeState::Applied, IssueActionKind::Hold),
            (IssueChangeState::Applied, IssueActionKind::Resume),
            (IssueChangeState::NotApplied, IssueActionKind::Hold),
        ];

        // Execute
        let settled = cases.map(|(state, next)| resume(state).is_settled_by(next));

        // Assert
        assert_eq!(settled, [true, false, false, false, false]);
    }

    #[test]
    fn an_undo_time_starts_in_the_second_of_its_change_and_ends_its_length_later() {
        // Setup
        let undo = UndoTime { from_ms: 900_500, length_ms: 10_000 };

        // Execute
        let times = (undo.from_secs(), undo.until_ms());

        // Assert
        assert_eq!(times, (900, 910_500));
    }

    #[test]
    fn a_released_pull_request_stays_held_until_its_release_can_no_longer_be_undone() {
        // Setup
        let released = changed(IssueAction::Release, IssueChangeState::Applied);
        let held = ChosenIssue { choice: IssueChoice::default().after(IssueAction::Hold, 900), change: None };
        let paused = changed(IssueAction::Pause, IssueChangeState::Applied);

        // Execute
        let ends = [1_005, 1_006].map(|now| released.just_released(now));
        let is_held = [&released, &held, &paused].map(|chosen| [1_005, 1_006].map(|now| chosen.is_held(now)));

        // Assert
        assert_eq!(ends, [Some(1_006), None]);
        assert_eq!(is_held, [[true, false], [true, true], [false, false]]);
    }

    #[test]
    fn the_queue_lists_an_issue_that_the_operator_added_or_whose_start_still_waits() {
        // Setup
        let added = ChosenIssue { choice: IssueChoice::default().after(IssueAction::AddToQueue, 900), change: None };
        let start = IssueAction::Start(START);
        let starts = [IssueChangeState::Waiting, IssueChangeState::Applied, IssueChangeState::NotApplied]
            .map(|state| changed(start, state));

        // Execute
        let waiting = starts.each_ref().map(ChosenIssue::waiting_start);
        let listed = starts.each_ref().map(ChosenIssue::is_in_queue);

        // Assert
        assert_eq!(waiting, [Some((START, 1_006)), None, None]);
        assert_eq!(listed, [true, false, false]);
        assert!(added.is_in_queue());
    }
}
