//! How much of each harness's allowance is used, as `UsageViewer` on `factory.sock` serves it to the client and the
//! window. Every time is in Unix epoch seconds.

use crate::swarm::Cooldown;

/// The period that a limit covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitWindow {
    FiveHour,
    Week,
    /// The spending limit of an account.
    Spend,
}

impl LimitWindow {
    /// Returns the word that mods read.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FiveHour => "five_hour",
            Self::Week => "week",
            Self::Spend => "spend",
        }
    }
}

/// One limit of a harness's allowance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowanceLimit {
    pub window: LimitWindow,
    /// The models that share the limit, as the harness names them, or `None` when it covers them all.
    pub group: Option<String>,
    /// Passes 100 when an account may spend beyond the limit.
    pub used_percent: u32,
    /// `None` when the harness gives no reset time.
    pub resets_at: Option<u64>,
}

impl AllowanceLimit {
    /// Returns whether the limit has reset by `now`, so that `used_percent` no longer holds.
    #[must_use]
    pub fn has_reset(&self, now_epoch_secs: u64) -> bool {
        self.resets_at.is_some_and(|resets_at| resets_at <= now_epoch_secs)
    }

    /// Returns whether this reading of a limit was taken before `other`. Use only grows until the limit resets, so the
    /// earlier reading has an earlier reset, or the same reset and less use. Without both reset times, it returns false.
    #[must_use]
    pub fn is_older_than(&self, other: &Self) -> bool {
        self.resets_at
            .zip(other.resets_at)
            .is_some_and(|(own, others)| (own, self.used_percent) < (others, other.used_percent))
    }
}

/// The output tokens that one role wrote on a harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleTokens {
    pub role: String,
    /// The archon's name when `role` is `archon`.
    pub archon: Option<String>,
    pub output: u64,
}

/// What is known of one harness's use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessUsage {
    /// The harness, as `[harnesses.<name>]` spells it.
    pub id: String,
    /// Empty when nothing reports the harness's limits.
    pub limits: Vec<AllowanceLimit>,
    /// The running cooldowns of the harness `id` and its models.
    pub cooldowns: Vec<Cooldown>,
    pub tokens: Vec<RoleTokens>,
}
