//! Agents paused at their harness's usage limit, which the stall watch leaves to resume by themselves.

use super::LabelledAgent;
use crate::ports::{TerminalInfo, UsageLimit};

/// An agent whose session shows its harness reached a usage limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageLimitPause {
    pub agent: LabelledAgent,
    pub limit: UsageLimit,
    /// When the agent went to rest (Unix epoch seconds).
    pub rested_at: u64,
}

impl UsageLimitPause {
    /// Returns the pause the agent in `terminal` shows at `now`, or `None` when it lacks stage labels or a rest time,
    /// shows no limit, or shows one whose reset has passed.
    #[must_use]
    pub fn paused(terminal: &TerminalInfo, now: u64) -> Option<Self> {
        let limit = running_limit(terminal, now)?;
        let agent = LabelledAgent::read(terminal)?;
        Some(Self { agent, limit, rested_at: terminal.activity.status_since_epoch_secs? })
    }

    /// Returns the ledger event naming this pause, so a later pause of the same agent gets its own log line.
    #[must_use]
    pub fn event(&self) -> String {
        pause_event(&self.limit, self.rested_at)
    }
}

/// Returns the usage limit `terminal` shows, unless its reset has passed at `now`. A passed reset is not recorded, since
/// its cooldown would end at once and could cut short a longer one.
pub(crate) fn running_limit(terminal: &TerminalInfo, now: u64) -> Option<UsageLimit> {
    terminal.activity.usage_limit.clone().filter(|limit| limit.resets_at.is_none_or(|at| at > now))
}

/// Returns the ledger event of a pause at `limit` by an agent that went to rest at `rested_at`.
pub(crate) fn pause_event(limit: &UsageLimit, rested_at: u64) -> String {
    match limit.resets_at {
        Some(at) => format!("until {at}"),
        None => format!("no reset time, resting since {rested_at}"),
    }
}
