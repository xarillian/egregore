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
    /// When the agent went to rest (Unix epoch seconds), or `0` when `hc` did not say.
    pub rested_at: u64,
}

impl UsageLimitPause {
    /// Returns the pause the agent in `terminal` shows, or `None` when it lacks stage labels or shows no limit.
    #[must_use]
    pub fn paused(terminal: &TerminalInfo) -> Option<Self> {
        let limit = terminal.activity.usage_limit.clone()?;
        let agent = LabelledAgent::read(terminal)?;
        Some(Self { agent, limit, rested_at: terminal.activity.status_since_epoch_secs.unwrap_or(0) })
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
