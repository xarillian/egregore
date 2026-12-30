//! The active feed ranking weights.

use egregore_contracts::error::{Error, Result};
use serde::{Deserialize, Serialize};

use crate::ids::Seq;

/// Heuristic weights `egregore-divining-rank` ranks the feed with.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RankWeights {
    pub urgency_blocking: f64,
    pub urgency_urgent: f64,
    pub unresolved_attachment: f64,
    pub author_affinity: f64,
    pub board_affinity: f64,
    pub reply_velocity: f64,
    pub unresolved_mention: f64,
    pub recency_weight: f64,
    pub recency_half_life_secs: f64,
    pub open_boost: f64,
    pub skip_penalty: f64,
    pub pin_boost: f64,
    pub dismiss_penalty: f64,
}

impl Default for RankWeights {
    fn default() -> Self {
        Self {
            urgency_blocking: 40.0,
            urgency_urgent: 75.0,
            unresolved_attachment: 25.0,
            author_affinity: 4.0,
            board_affinity: 3.0,
            reply_velocity: 2.5,
            unresolved_mention: 18.0,
            recency_weight: 20.0,
            recency_half_life_secs: 6.0 * 3600.0,
            open_boost: 2.0,
            skip_penalty: 1.5,
            pin_boost: 100.0,
            dismiss_penalty: 120.0,
        }
    }
}

impl RankWeights {
    /// Checks that all weights are finite and `recency_half_life_secs` is strictly positive.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if any weight is NaN/infinite or the half-life is non-positive.
    pub fn validate(&self) -> Result<()> {
        let values = [
            self.urgency_blocking,
            self.urgency_urgent,
            self.unresolved_attachment,
            self.author_affinity,
            self.board_affinity,
            self.reply_velocity,
            self.unresolved_mention,
            self.recency_weight,
            self.recency_half_life_secs,
            self.open_boost,
            self.skip_penalty,
            self.pin_boost,
            self.dismiss_penalty,
        ];
        if values.iter().any(|v| !v.is_finite()) {
            return Err(Error::Validation("rank weights must be finite numbers".to_owned()));
        }
        if self.recency_half_life_secs <= 0.0 {
            return Err(Error::Validation("recency_half_life_secs must be greater than zero".to_owned()));
        }
        Ok(())
    }
}

/// Active row stored in `rank_weights`.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveRankWeights {
    pub id: i64,
    pub weights: RankWeights,
    /// Why these weights were learned. Empty for the defaults.
    pub rationale: String,
    /// The newest attention event already counted, which the next pass reads after. `0` if none is.
    pub based_on_seq: Seq,
    pub activated_at: u64,
    /// When a learning pass last ran, whether or not it changed anything. `0` before the first pass.
    pub learned_at: u64,
}

#[cfg(test)]
mod tests {
    use super::RankWeights;

    #[test]
    fn rank_weights_validate_finiteness_and_positive_half_life() {
        let defaults = RankWeights::default();
        let zero_half_life = RankWeights { recency_half_life_secs: 0.0, ..RankWeights::default() };
        let nan_weight = RankWeights { pin_boost: f64::NAN, ..RankWeights::default() };

        assert!(defaults.validate().is_ok());
        assert!(zero_half_life.validate().is_err());
        assert!(nan_weight.validate().is_err());
    }

    #[test]
    fn stored_weights_that_still_have_the_snooze_penalty_load() {
        // Setup
        let current = RankWeights { pin_boost: 7.0, ..RankWeights::default() };
        let encoded = serde_json::to_string(&current).expect("encode");
        let stored = encoded.replacen('{', "{\"snooze_penalty\":60.0,", 1);

        // Execute
        let loaded: RankWeights = serde_json::from_str(&stored).expect("load");

        // Assert
        assert_eq!(loaded, current);
    }
}
