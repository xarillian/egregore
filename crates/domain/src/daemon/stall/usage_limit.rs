//! Agents paused at their harness's usage limit, which the stall watch leaves to resume by themselves.

use super::LabelledAgent;
use crate::ports::{TerminalInfo, UsageLimit};

/// Effect kind recording an agent first seen paused at its harness's usage limit.
pub const USAGE_LIMIT: &str = "usage-limit";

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
    /// shows no limit, or shows one whose reset has passed. A passed reset is not recorded, since its cooldown would
    /// end at once and could cut short a longer one.
    #[must_use]
    pub fn paused(terminal: &TerminalInfo, now: u64) -> Option<Self> {
        let limit = terminal.activity.usage_limit.clone().filter(|limit| limit.resets_at.is_none_or(|at| at > now))?;
        let agent = LabelledAgent::read(terminal)?;
        Some(Self { agent, limit, rested_at: terminal.activity.status_since_epoch_secs? })
    }

    /// Returns the ledger event naming this pause, so a later pause of the same agent gets its own log line.
    #[must_use]
    pub fn event(&self) -> String {
        match self.limit.resets_at {
            Some(at) => format!("until {at}"),
            None => format!("no reset time, resting since {}", self.rested_at),
        }
    }
}
