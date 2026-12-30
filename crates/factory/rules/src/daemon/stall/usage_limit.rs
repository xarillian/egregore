//! Agents paused at their harness's usage limit, which the stall watch leaves to resume by themselves.

use super::LabelledAgent;
use crate::daemon::effect::{EffectKey, EffectKind};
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

    /// Returns whether `later` can come from the notice behind this pause: a clock time gives the same reset after each
    /// rest, and a countdown gives the same time between rest and reset.
    const fn shows_same_notice(&self, later: &Self) -> bool {
        self.resets_at == later.resets_at
            || self.resets_at.abs_diff(self.rested_at) == later.resets_at.abs_diff(later.rested_at)
    }
}

/// A cooldown that the operator ended before its time (both in Unix epoch seconds).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndedCooldown {
    pub ended_at: u64,
    /// When the cooldown would have ended.
    pub until: u64,
}

impl EndedCooldown {
    /// Returns the ledger key of this end on `harness`. Its event holds both times, so two ends of cooldowns with the
    /// same `until` are both recorded.
    #[must_use]
    pub fn key(&self, harness: &str) -> EffectKey {
        EffectKey { kind: EffectKind::CooldownEnded, subject: harness.to_owned(), event: self.event() }
    }

    /// Returns the ledger event naming this end, which [`Self::parse`] reads back.
    #[must_use]
    pub fn event(&self) -> String {
        format!("ended at {}, until {}", self.ended_at, self.until)
    }

    /// Reads a ledger event, or returns `None` for one that lacks either time.
    #[must_use]
    pub fn parse(event: &str) -> Option<Self> {
        let (ended_at, until) = event.strip_prefix("ended at ")?.split_once(", until ")?;
        Some(Self { ended_at: ended_at.parse().ok()?, until: until.parse().ok()? })
    }

    /// Returns whether the limit that `terminal` shows since it went to rest at `rested_at` is from before this end,
    /// so that it starts no cooldown. `recorded` holds the terminal's recorded pauses.
    ///
    /// A terminal that rested again after the end can still show the old notice. The notice is old when its reset
    /// matches the ended cooldown or a pause from before the end.
    #[must_use]
    pub fn covers(
        &self,
        terminal: &TerminalInfo,
        limit: &UsageLimit,
        rested_at: u64,
        recorded: &[RecordedPause],
    ) -> bool {
        if rested_at <= self.ended_at {
            return true;
        }
        let started_before = terminal.activity.started_at_epoch_secs.is_none_or(|started| started <= self.ended_at);
        let is_old = |resets_at| {
            let shown = RecordedPause { resets_at, rested_at };
            let mut before = recorded.iter().filter(|pause| pause.rested_at <= self.ended_at);
            resets_at == self.until || before.any(|pause| pause.shows_same_notice(&shown))
        };
        started_before && limit.resets_at.is_some_and(is_old)
    }
}

impl UsageLimitPause {
    /// Returns the pause the agent in `terminal` shows, or `None` when it lacks stage labels or a rest time, shows no
    /// limit, or shows one whose reset has passed or whose cooldown the operator ended.
    #[must_use]
    pub fn paused(world: &WorldView<'_>, terminal: &TerminalInfo) -> Option<Self> {
        let agent = LabelledAgent::read(terminal)?;
        let recorded = world.ledger.usage_limit_pauses.get(&agent.stall_subject()).map_or(&[][..], Vec::as_slice);
        let ended = world.ledger.ended_cooldowns.get(&agent.harness).map_or(&[][..], Vec::as_slice);
        let (limit, rested_at) = running_limit(terminal, recorded, ended, world.snapshot.now_epoch_secs)?;
        Some(Self { agent, limit, rested_at })
    }

    /// Returns the ledger event naming this pause, so a later pause of the same agent gets its own log line.
    #[must_use]
    pub fn event(&self) -> String {
        pause_event(&self.limit, self.rested_at)
    }
}

/// Returns the usage limit `terminal` shows and when its session went to rest, unless it shows no limit or rest time,
/// the limit's reset has passed at `now`, or one of the `ended` cooldowns of its harness covers the limit. A passed
/// reset is not recorded, since its cooldown would end at once and could cut short a longer one.
///
/// A notice without a reset time has passed its reset when `recorded` holds a pause from the same rest whose reset has
/// passed. A session that worked since has a new rest time, so its notice names a new limit.
pub(crate) fn running_limit(
    terminal: &TerminalInfo,
    recorded: &[RecordedPause],
    ended: &[EndedCooldown],
    now: u64,
) -> Option<(UsageLimit, u64)> {
    let limit = terminal.activity.usage_limit.clone()?;
    let rested_at = terminal.activity.status_since_epoch_secs?;
    let has_reset = match limit.resets_at {
        Some(at) => at <= now,
        None => recorded.iter().any(|pause| pause.rested_at == rested_at && pause.resets_at <= now),
    };
    let is_old = has_reset || ended.iter().any(|end| end.covers(terminal, &limit, rested_at, recorded));
    (!is_old).then_some((limit, rested_at))
}

/// Returns the ledger event of a pause at `limit` by a session that went to rest at `rested_at`.
pub(crate) fn pause_event(limit: &UsageLimit, rested_at: u64) -> String {
    match limit.resets_at {
        Some(resets_at) => RecordedPause { resets_at, rested_at }.event(),
        None => format!("no reset time, resting since {rested_at}"),
    }
}
