//! Generic terminal activity tracking (zero stage, PR, or CI predicates).

pub use egregore_contracts::advance_activity;

/// Formats a duration in seconds compactly (`45s`, `12m`, `3h05m`).
#[must_use]
pub fn format_duration(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3_600 {
        format!("{}m", secs / 60)
    } else {
        let hours = secs / 3_600;
        let minutes = (secs % 3_600) / 60;
        format!("{hours}h{minutes:02}m")
    }
}

/// Generic observation of a live terminal's quiet duration against its harness window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityObservation {
    pub terminal: String,
    pub state: String,
    pub quiet_since: u64,
    pub observed_at: u64,
    pub usage_limit_resets_at: Option<u64>,
}

impl ActivityObservation {
    /// Returns how many seconds the terminal has shown unchanged activity.
    #[must_use]
    pub const fn quiet_secs(&self) -> u64 {
        self.observed_at.saturating_sub(self.quiet_since)
    }

    /// Returns whether the terminal rests at a usage limit whose reset time is still ahead.
    #[must_use]
    pub fn waits_out_usage_limit(&self) -> bool {
        self.usage_limit_resets_at.is_some_and(|at| at > self.observed_at)
    }

    /// Returns whether the terminal has stayed quiet for at least `window_secs` while not waiting out a usage limit.
    #[must_use]
    pub fn is_quiet_for(&self, window_secs: u64) -> bool {
        !self.waits_out_usage_limit() && self.quiet_secs() >= window_secs
    }
}

#[cfg(test)]
mod tests {
    use super::{ActivityObservation, format_duration};

    #[test]
    fn quiet_detection_respects_usage_limit_reset_window() {
        // Setup
        let limited = ActivityObservation {
            terminal: "t1".to_owned(),
            state: "idle".to_owned(),
            quiet_since: 100,
            observed_at: 2_000,
            usage_limit_resets_at: Some(2_500),
        };
        let expired = ActivityObservation { usage_limit_resets_at: Some(1_500), ..limited.clone() };

        // Execute & Assert
        assert!(!limited.is_quiet_for(60));
        assert!(expired.is_quiet_for(60));
        assert_eq!(format_duration(limited.quiet_secs()), "31m");
    }
}
