//! A wait before the daemon's polling state says how it reads.

use egregore_contracts::DaemonPollingState;

use super::Condition;

/// One thing an issue waits for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Wait {
    /// It holds the issue, or is under way.
    Now(Condition),
    /// Work that nothing else holds. While the daemon polls it reads as the condition, if there is one, and while it
    /// does not, as [`Condition::PollingPaused`].
    Due(Option<Condition>),
}

impl Wait {
    /// Returns `hold` while something holds the work, and otherwise its wait for the daemon to start `working`.
    pub(super) fn unless_held(hold: Option<Condition>, working: Option<Condition>) -> Self {
        hold.map_or(Self::Due(working), Self::Now)
    }

    /// Returns what the wait reads as while the daemon polls.
    pub(super) fn condition(&self) -> Option<&Condition> {
        match self {
            Self::Now(condition) => Some(condition),
            Self::Due(working) => working.as_ref(),
        }
    }
}

/// Returns the conditions `waits` read as while the daemon is in `polling`, in the order of the waits.
pub(super) fn resolved(waits: Vec<Wait>, polling: DaemonPollingState) -> Vec<Condition> {
    let read = |wait| match (wait, polling) {
        (Wait::Now(condition), _) => Some(condition),
        (Wait::Due(working), DaemonPollingState::Polling) => working,
        (Wait::Due(_), DaemonPollingState::Paused) => Some(Condition::PollingPaused),
    };
    waits.into_iter().filter_map(read).collect()
}
