//! Agents paused at their harness's usage limit, which the stall watch leaves to resume by themselves.

use super::LabelledAgent;
use crate::daemon::world::WorldView;
use crate::ports::{TerminalInfo, UsageLimit};

/// An agent whose session shows its harness reached a usage limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageLimitPause {
    pub agent: LabelledAgent,
    pub limit: UsageLimit,
    /// When the agent went to rest (Unix epoch seconds).
    pub rested_at: u64,
}

/// A pause the ledger holds with its reset time (both in Unix epoch seconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordedPause {
    pub resets_at: u64,
    /// When the agent went to rest.
    pub rested_at: u64,
}

impl RecordedPause {
    /// Returns the ledger event naming this pause, which [`Self::parse`] reads back.
    #[must_use]
    pub fn event(&self) -> String {
        format!("until {}, resting since {}", self.resets_at, self.rested_at)
    }

    /// Reads a ledger event, or returns `None` for one that lacks a reset time or a rest time.
    #[must_use]
    pub fn parse(event: &str) -> Option<Self> {
        let (resets_at, rested_at) = event.strip_prefix("until ")?.split_once(", resting since ")?;
        Some(Self { resets_at: resets_at.parse().ok()?, rested_at: rested_at.parse().ok()? })
    }
}

impl UsageLimitPause {
    /// Returns the pause the agent in `terminal` shows, or `None` when it lacks stage labels or a rest time, shows no
    /// limit, or shows one whose reset has passed. A passed reset is not recorded, since its cooldown would end at once
    /// and could cut short a longer one.
    ///
    /// A notice without a reset time has passed its reset when the ledger holds a pause from the same rest whose reset
    /// has passed. An agent that worked since has a new rest time, so its notice names a new limit.
    #[must_use]
    pub fn paused(world: &WorldView<'_>, terminal: &TerminalInfo) -> Option<Self> {
        let limit = terminal.activity.usage_limit.clone()?;
        let agent = LabelledAgent::read(terminal)?;
        let rested_at = terminal.activity.status_since_epoch_secs?;
        let now = world.snapshot.now_epoch_secs;
        let has_reset = match limit.resets_at {
            Some(at) => at <= now,
            None => world
                .ledger
                .usage_limit_pauses
                .get(&agent.stall_subject())
                .is_some_and(|pauses| pauses.iter().any(|p| p.rested_at == rested_at && p.resets_at <= now)),
        };
        (!has_reset).then_some(Self { agent, limit, rested_at })
    }

    /// Returns the ledger event naming this pause, so a later pause of the same agent gets its own log line.
    #[must_use]
    pub fn event(&self) -> String {
        match self.limit.resets_at {
            Some(resets_at) => RecordedPause { resets_at, rested_at: self.rested_at }.event(),
            None => format!("no reset time, resting since {}", self.rested_at),
        }
    }
}
