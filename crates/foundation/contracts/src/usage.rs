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

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::{AllowanceLimit, LimitWindow};

    fn week(resets_at: Option<u64>) -> AllowanceLimit {
        AllowanceLimit { window: LimitWindow::Week, group: None, used_percent: 40, resets_at }
    }

    proptest! {
        #[test]
        fn a_limit_has_reset_from_the_second_of_its_reset_on(resets_at in 1..u64::MAX, later in any::<u64>()) {
            let limit = week(Some(resets_at));

            prop_assert!(!limit.has_reset(resets_at - 1));
            prop_assert!(limit.has_reset(resets_at));
            prop_assert!(limit.has_reset(resets_at.saturating_add(later)));
        }

        #[test]
        fn a_limit_without_a_reset_time_never_resets(now in any::<u64>()) {
            prop_assert!(!week(None).has_reset(now));
        }
    }

    #[test]
    fn each_window_has_the_word_that_the_mod_api_declares() {
        // Setup
        let windows = [LimitWindow::FiveHour, LimitWindow::Week, LimitWindow::Spend];

        // Execute
        let words = windows.map(LimitWindow::as_str);

        // Assert
        assert_eq!(words, ["five_hour", "week", "spend"]);
    }
}
