//! Active feed ranking weights and atomic proposal approval.

use egregore_contracts::error::{Error, Result};
use egregore_contracts::ids::Seq;
use egregore_divining_domain::{ActiveRankWeights, ProposalDecision, ProposalStatus, RankWeights, WeightProposal};
use rusqlite::{OptionalExtension as _, Row, params};

use crate::{DiviningStore, db_err, to_i64, to_u64};

impl DiviningStore {
    /// Returns the single currently active [`ActiveRankWeights`] row.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] if no active weights row exists or JSON decoding fails.
    pub fn active_weights(&self) -> Result<ActiveRankWeights> {
        let row: Option<(i64, String, Option<String>, i64)> = self
            .conn
            .query_row(
                "SELECT id, weights_json, source_proposal_id, activated_at FROM rank_weights WHERE active = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(|e| db_err(&e))?;
        let Some((id, json, source_proposal_id, activated_at)) = row else {
            return Err(Error::Database("no active rank_weights row found".to_owned()));
        };
        let weights: RankWeights = serde_json::from_str(&json)
            .map_err(|err| Error::Database(format!("invalid active rank_weights JSON: {err}")))?;
        Ok(ActiveRankWeights { id, weights, source_proposal_id, activated_at: to_u64(activated_at, "activated_at")? })
    }

    /// Inserts a pending [`WeightProposal`] without altering active weights.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `weights` fail validation or `proposer_id` is empty, or
    /// [`Error::Database`] on SQLite failure.
    pub fn propose_weights(
        &self,
        proposer_id: &str,
        weights: &RankWeights,
        rationale: &str,
        based_on_seq: Seq,
        created_at: u64,
    ) -> Result<WeightProposal> {
        let proposer = proposer_id.trim();
        if proposer.is_empty() {
            return Err(Error::Validation("proposer_id must not be empty".to_owned()));
        }
        weights.validate()?;
        let next: i64 = self
            .conn
            .query_row("SELECT COALESCE(MAX(rowid), 0) + 1 FROM weight_proposals", [], |r| r.get(0))
            .map_err(|e| db_err(&e))?;
        let id = format!("wp-{next}");
        let weights_json = serde_json::to_string(weights)
            .map_err(|err| Error::Database(format!("failed to encode rank weights: {err}")))?;
        self.conn
            .execute(
                "INSERT INTO weight_proposals
                 (id, proposer_id, weights_json, rationale, based_on_seq, status, created_at, resolved_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6, NULL)",
                params![
                    id,
                    proposer,
                    weights_json,
                    rationale.trim(),
                    to_i64(based_on_seq.value(), "based_on_seq")?,
                    to_i64(created_at, "created_at")?,
                ],
            )
            .map_err(|e| db_err(&e))?;
        Ok(WeightProposal {
            id,
            proposer_id: proposer.to_owned(),
            weights: weights.clone(),
            rationale: rationale.trim().to_owned(),
            based_on_seq,
            status: ProposalStatus::Pending,
            created_at,
            resolved_at: None,
        })
    }

    /// Lists all weight proposals ordered newest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure or [`Error::Validation`] if stored fields are malformed.
    pub fn list_weight_proposals(&self) -> Result<Vec<WeightProposal>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, proposer_id, weights_json, rationale, based_on_seq, status, created_at, resolved_at
                 FROM weight_proposals ORDER BY created_at DESC, id DESC",
            )
            .map_err(|e| db_err(&e))?;
        let rows = stmt
            .query_map([], read_proposal_row)
            .map_err(|e| db_err(&e))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| db_err(&e))?;
        rows.into_iter().map(decode_proposal_row).collect()
    }

    /// Resolves a pending proposal. On [`ProposalDecision::Approve`], atomically deactivates the
    /// previous active row in `rank_weights` and inserts the approved weights as the sole active row.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if the proposal is missing or already resolved, or
    /// [`Error::Database`] on SQLite failure.
    pub fn resolve_weight_proposal(
        &self,
        proposal_id: &str,
        decision: ProposalDecision,
        resolved_at: u64,
    ) -> Result<WeightProposal> {
        let tx = self.conn.unchecked_transaction().map_err(|e| db_err(&e))?;
        let row = tx
            .query_row(
                "SELECT id, proposer_id, weights_json, rationale, based_on_seq, status, created_at, resolved_at
                 FROM weight_proposals WHERE id = ?1",
                params![proposal_id],
                read_proposal_row,
            )
            .optional()
            .map_err(|e| db_err(&e))?;
        let Some(raw) = row else {
            return Err(Error::Validation(format!("weight proposal `{proposal_id}` was not found")));
        };
        let mut proposal = decode_proposal_row(raw)?;
        if proposal.status != ProposalStatus::Pending {
            return Err(Error::Validation(format!("weight proposal `{proposal_id}` is already resolved")));
        }

        let new_status = match decision {
            ProposalDecision::Approve => ProposalStatus::Approved,
            ProposalDecision::Reject => ProposalStatus::Rejected,
        };
        let resolved_i64 = to_i64(resolved_at, "resolved_at")?;
        tx.execute(
            "UPDATE weight_proposals SET status = ?1, resolved_at = ?2 WHERE id = ?3",
            params![new_status.as_str(), resolved_i64, proposal_id],
        )
        .map_err(|e| db_err(&e))?;

        if decision == ProposalDecision::Approve {
            let weights_json = serde_json::to_string(&proposal.weights)
                .map_err(|err| Error::Database(format!("failed to encode rank weights: {err}")))?;
            tx.execute("UPDATE rank_weights SET active = 0 WHERE active = 1", []).map_err(|e| db_err(&e))?;
            tx.execute(
                "INSERT INTO rank_weights (weights_json, active, source_proposal_id, activated_at)
                 VALUES (?1, 1, ?2, ?3)",
                params![weights_json, proposal_id, resolved_i64],
            )
            .map_err(|e| db_err(&e))?;
        }
        tx.commit().map_err(|e| db_err(&e))?;
        proposal.status = new_status;
        proposal.resolved_at = Some(resolved_at);
        Ok(proposal)
    }
}

type RawProposalRow = (String, String, String, String, i64, String, i64, Option<i64>);

fn read_proposal_row(r: &Row<'_>) -> rusqlite::Result<RawProposalRow> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?))
}

fn decode_proposal_row(row: RawProposalRow) -> Result<WeightProposal> {
    let weights: RankWeights = serde_json::from_str(&row.2)
        .map_err(|err| Error::Database(format!("invalid proposal `{}` weights JSON: {err}", row.0)))?;
    Ok(WeightProposal {
        id: row.0,
        proposer_id: row.1,
        weights,
        rationale: row.3,
        based_on_seq: Seq::new(to_u64(row.4, "based_on_seq")?),
        status: ProposalStatus::parse(&row.5)?,
        created_at: to_u64(row.6, "created_at")?,
        resolved_at: row.7.map(|ts| to_u64(ts, "resolved_at")).transpose()?,
    })
}
