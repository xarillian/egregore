//! Feed ranking weights and pending weight proposals.

pub use egregore_contracts::rank_weights::RankWeights;
use serde::{Deserialize, Serialize};

use crate::ids::Seq;
use crate::persisted::persisted_enum;

/// Active row stored in `rank_weights`.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveRankWeights {
    pub id: i64,
    pub weights: RankWeights,
    pub source_proposal_id: Option<String>,
    pub activated_at: u64,
}

persisted_enum! {
    /// Status of a pending or resolved weight proposal.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum ProposalStatus: "proposal status" {
        Pending = "pending",
        Approved = "approved",
        Rejected = "rejected",
    }
}

/// Decision applied by the operator when resolving a [`WeightProposal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProposalDecision {
    Approve,
    Reject,
}

/// Proposed update to [`RankWeights`] submitted via `RankWeightProposer`.
#[derive(Debug, Clone, PartialEq)]
pub struct WeightProposal {
    pub id: String,
    pub proposer_id: String,
    pub weights: RankWeights,
    pub rationale: String,
    pub based_on_seq: Seq,
    pub status: ProposalStatus,
    pub created_at: u64,
    pub resolved_at: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::ProposalStatus;

    #[test]
    fn proposal_statuses_parse_by_their_persisted_names() {
        assert_eq!(ProposalStatus::parse("pending").expect("pending"), ProposalStatus::Pending);
        assert_eq!(ProposalStatus::parse("approved").expect("approved"), ProposalStatus::Approved);
        assert_eq!(ProposalStatus::parse("rejected").expect("rejected"), ProposalStatus::Rejected);
        assert!(ProposalStatus::parse("queued").is_err());
    }
}
