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
    /// The launch of a queued issue that nothing holds. While the daemon does not poll, it reads as
    /// [`Condition::PollingPaused`].
    Launch,
    /// The launch of the agent that builds an approved spec, and what holds it. While the daemon does not poll, one that
    /// nothing holds reads as [`Condition::PollingPaused`].
    HandOver(Option<Condition>),
    /// The operator's start of the issue. While the daemon polls it reads as the condition, if there is one, and while it
    /// does not, as [`Condition::StartsOnPlay`].
    Start(Option<Condition>),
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
            Self::Due(shown) | Self::Start(shown) | Self::HandOver(shown) => shown.as_ref(),
            Self::Launch => None,
        }
    }
}

/// Returns the conditions `waits` read as while the daemon is in `polling`, in the order of the waits.
pub(super) fn resolved(waits: Vec<Wait>, polling: DaemonPollingState) -> Vec<Condition> {
    let read = |wait| match wait {
        Wait::Now(condition) | Wait::HandOver(Some(condition)) => Some(condition),
        Wait::Due(_) | Wait::Launch | Wait::HandOver(None) if polling.stands_by() => Some(Condition::PollingPaused),
        Wait::Start(_) if polling.stands_by() => Some(Condition::StartsOnPlay),
        Wait::Due(working) | Wait::Start(working) => working,
        Wait::Launch | Wait::HandOver(None) => None,
    };
    waits.into_iter().filter_map(read).collect()
}
