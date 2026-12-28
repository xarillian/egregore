//! The active feed ranking weights.

pub use egregore_contracts::rank_weights::RankWeights;

use crate::ids::Seq;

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
