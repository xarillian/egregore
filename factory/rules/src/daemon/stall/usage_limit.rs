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
    /// limit, or shows one whose reset has passed.
    #[must_use]
    pub fn paused(world: &WorldView<'_>, terminal: &TerminalInfo) -> Option<Self> {
        let agent = LabelledAgent::read(terminal)?;
        let recorded = world.ledger.usage_limit_pauses.get(&agent.stall_subject()).map_or(&[][..], Vec::as_slice);
        let (limit, rested_at) = running_limit(terminal, recorded, world.snapshot.now_epoch_secs)?;
        Some(Self { agent, limit, rested_at })
    }

    /// Returns the ledger event naming this pause, so a later pause of the same agent gets its own log line.
    #[must_use]
    pub fn event(&self) -> String {
        pause_event(&self.limit, self.rested_at)
    }
}

/// Returns the usage limit `terminal` shows and when its session went to rest, unless it shows no limit or rest time or
/// the limit's reset has passed at `now`. A passed reset is not recorded, since its cooldown would end at once and could
/// cut short a longer one.
///
/// A notice without a reset time has passed its reset when `recorded` holds a pause from the same rest whose reset has
/// passed. A session that worked since has a new rest time, so its notice names a new limit.
pub(crate) fn running_limit(
    terminal: &TerminalInfo,
    recorded: &[RecordedPause],
    now: u64,
) -> Option<(UsageLimit, u64)> {
    let limit = terminal.activity.usage_limit.clone()?;
    let rested_at = terminal.activity.status_since_epoch_secs?;
    let has_reset = match limit.resets_at {
        Some(at) => at <= now,
        None => recorded.iter().any(|pause| pause.rested_at == rested_at && pause.resets_at <= now),
    };
    (!has_reset).then_some((limit, rested_at))
}

/// Returns the ledger event of a pause at `limit` by a session that went to rest at `rested_at`.
pub(crate) fn pause_event(limit: &UsageLimit, rested_at: u64) -> String {
    match limit.resets_at {
        Some(resets_at) => RecordedPause { resets_at, rested_at }.event(),
        None => format!("no reset time, resting since {rested_at}"),
    }
}
