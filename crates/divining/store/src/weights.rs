//! The active feed ranking weights and what each learning pass records on them.

use egregore_contracts::error::{Error, Result};
use egregore_contracts::ids::Seq;
use egregore_divining_domain::{ActiveRankWeights, RankWeights};
use egregore_divining_rank::LearnedWeights;
use rusqlite::{OptionalExtension as _, params};

use crate::{DbResult, DiviningStore, to_i64, to_u64};

impl DiviningStore {
    /// Returns the single currently active [`ActiveRankWeights`] row.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] if no active weights row exists or JSON decoding fails.
    pub fn active_weights(&self) -> Result<ActiveRankWeights> {
        let row: Option<(i64, String, String, i64, i64, i64)> = self
            .conn
            .query_row(
                "SELECT id, weights_json, rationale, based_on_seq, activated_at, learned_at
                 FROM rank_weights WHERE active = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()
            .db()?;
        let Some((id, json, rationale, based_on_seq, activated_at, learned_at)) = row else {
            return Err(Error::Database("no active rank_weights row found".to_owned()));
        };
        let weights: RankWeights = serde_json::from_str(&json)
            .map_err(|err| Error::Database(format!("invalid active rank_weights JSON: {err}")))?;
        Ok(ActiveRankWeights {
            id,
            weights,
            rationale,
            based_on_seq: Seq::new(to_u64(based_on_seq, "based_on_seq")?),
            activated_at: to_u64(activated_at, "activated_at")?,
            learned_at: to_u64(learned_at, "learned_at")?,
        })
    }

    /// Replaces the active row with `learned`, inside the caller's transaction.
    pub(crate) fn activate_learned_weights(
        &self,
        learned: &LearnedWeights,
        based_on_seq: Seq,
        now_epoch_secs: u64,
    ) -> Result<()> {
        let weights_json = serde_json::to_string(&learned.weights)
            .map_err(|err| Error::Database(format!("failed to encode rank weights: {err}")))?;
        self.conn.execute("UPDATE rank_weights SET active = 0 WHERE active = 1", []).db()?;
        self.conn
            .execute(
                "INSERT INTO rank_weights (weights_json, active, rationale, based_on_seq, activated_at, learned_at)
                 VALUES (?1, 1, ?2, ?3, ?4, ?4)",
                params![
                    weights_json,
                    learned.rationale,
                    to_i64(based_on_seq.value(), "based_on_seq")?,
                    to_i64(now_epoch_secs, "activated_at")?,
                ],
            )
            .db()?;
        Ok(())
    }

    /// Records on the active row that a learning pass ran and changed nothing.
    pub(crate) fn record_learning_pass(&self, now_epoch_secs: u64) -> Result<()> {
        self.conn
            .execute(
                "UPDATE rank_weights SET learned_at = ?1 WHERE active = 1",
                params![to_i64(now_epoch_secs, "learned_at")?],
            )
            .db()?;
        Ok(())
    }
}
