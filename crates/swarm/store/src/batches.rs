//! Durable wake batch history backed by `archon_wake_batches`.

use std::collections::BTreeSet;

use egregore_contracts::{Error, Result};
use egregore_swarm_core::{BatchOutcome, TriggerKind, WakeBatchRecord, WakeSource, WakeStart};
use rusqlite::{OptionalExtension as _, Row, params};

use crate::{SwarmStore, db_err, next_prefixed_id, to_i64, to_u32, to_u64, write_transaction};

/// Parameters recorded when starting a wake batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWakeBatch {
    pub agent_name: String,
    pub trigger_kind: TriggerKind,
    pub source: WakeSource,
    pub fired_at: u64,
    pub attempt: u32,
}

/// Metrics and disposition counts recorded when completing a wake batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishWakeBatch {
    pub finished_at: u64,
    pub outcome: BatchOutcome,
    pub answered_count: u32,
    pub dismissed_count: u32,
    pub untouched_count: u32,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub cost_microusd: u64,
    pub error_text: Option<String>,
}

impl SwarmStore {
    /// Inserts a new `running` wake batch row and returns it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn start_batch(&self, batch: &NewWakeBatch) -> Result<WakeBatchRecord> {
        let fired = to_i64(batch.fired_at, "fired_at")?;
        let attempt = i64::from(batch.attempt);
        let tx = write_transaction(&self.conn)?;
        let batch_id = next_prefixed_id(&tx, "archon_wake_batches", "batch")?;
        self.conn
            .execute(
                "INSERT INTO archon_wake_batches (batch_id, agent_name, trigger_kind, wake_source, fired_at, outcome, attempt)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'running', ?6)",
                params![batch_id, batch.agent_name, batch.trigger_kind.as_str(), batch.source.as_str(), fired, attempt],
            )
            .map_err(|err| db_err(&err))?;
        tx.commit().map_err(|err| db_err(&err))?;
        self.get_batch(&batch_id)?
            .ok_or_else(|| Error::Database(format!("wake batch `{batch_id}` disappeared after insert")))
    }

    /// Updates a wake batch row with final outcome, disposition counts, and token metrics.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `batch_id` does not exist or [`Error::Database`] on SQLite failure.
    pub fn finish_batch(&self, batch_id: &str, finish: &FinishWakeBatch) -> Result<WakeBatchRecord> {
        let finished = to_i64(finish.finished_at, "finished_at")?;
        let input_tokens = to_i64(finish.input_tokens, "input_tokens")?;
        let cache_read_tokens = to_i64(finish.cache_read_tokens, "cache_read_tokens")?;
        let output_tokens = to_i64(finish.output_tokens, "output_tokens")?;
        let cost_microusd = to_i64(finish.cost_microusd, "cost_microusd")?;
        let changed = self
            .conn
            .execute(
                "UPDATE archon_wake_batches
                 SET finished_at = ?2,
                     outcome = ?3,
                     answered_count = ?4,
                     dismissed_count = ?5,
                     untouched_count = ?6,
                     input_tokens = ?7,
                     cache_read_tokens = ?8,
                     output_tokens = ?9,
                     cost_microusd = ?10,
                     error_text = ?11
                 WHERE batch_id = ?1",
                params![
                    batch_id,
                    finished,
                    finish.outcome.as_str(),
                    i64::from(finish.answered_count),
                    i64::from(finish.dismissed_count),
                    i64::from(finish.untouched_count),
                    input_tokens,
                    cache_read_tokens,
                    output_tokens,
                    cost_microusd,
                    finish.error_text.as_deref()
                ],
            )
            .map_err(|err| db_err(&err))?;
        if changed == 0 {
            return Err(Error::Validation(format!("wake batch `{batch_id}` not found")));
        }
        self.get_batch(batch_id)?
            .ok_or_else(|| Error::Database(format!("wake batch `{batch_id}` disappeared after update")))
    }

    /// Records what the archon's terminal had counted before the wake of `batch_id` went to it, or with `None` that the wake
    /// did not go.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn record_wake_start(&self, batch_id: &str, start: Option<WakeStart>) -> Result<()> {
        let turns = start.map(|start| to_i64(start.turns, "start_turns")).transpose()?;
        let cost = start.map(|start| to_i64(start.cost_microusd, "start_cost_microusd")).transpose()?;
        self.conn
            .execute(
                "UPDATE archon_wake_batches SET start_turns = ?2, start_cost_microusd = ?3 WHERE batch_id = ?1",
                params![batch_id, turns, cost],
            )
            .map_err(|err| db_err(&err))?;
        Ok(())
    }

    /// Reads one wake batch by ID.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn get_batch(&self, batch_id: &str) -> Result<Option<WakeBatchRecord>> {
        let row = self
            .conn
            .query_row(
                "SELECT batch_id, agent_name, trigger_kind, wake_source, fired_at, finished_at, outcome, attempt,
                        answered_count, dismissed_count, untouched_count,
                        input_tokens, cache_read_tokens, output_tokens, cost_microusd, error_text,
                        start_turns, start_cost_microusd
                 FROM archon_wake_batches
                 WHERE batch_id = ?1",
                params![batch_id],
                read_batch_row,
            )
            .optional()
            .map_err(|err| db_err(&err))?;
        row.map(decode_batch_row).transpose()
    }

    /// Returns the names of the archons that have a running batch.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn archons_in_a_wake(&self) -> Result<BTreeSet<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT agent_name FROM archon_wake_batches WHERE outcome = ?1")
            .map_err(|err| db_err(&err))?;
        let names = stmt.query_map([BatchOutcome::Running.as_str()], |row| row.get(0)).map_err(|err| db_err(&err))?;
        names.collect::<rusqlite::Result<_>>().map_err(|err| db_err(&err))
    }

    /// Lists the most recent wake batches for `agent_name`, newest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn recent_batches(&self, agent_name: &str, limit: usize) -> Result<Vec<WakeBatchRecord>> {
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self
            .conn
            .prepare(
                "SELECT batch_id, agent_name, trigger_kind, wake_source, fired_at, finished_at, outcome, attempt,
                        answered_count, dismissed_count, untouched_count,
                        input_tokens, cache_read_tokens, output_tokens, cost_microusd, error_text,
                        start_turns, start_cost_microusd
                 FROM archon_wake_batches
                 WHERE agent_name = ?1
                 ORDER BY fired_at DESC, rowid DESC
                 LIMIT ?2",
            )
            .map_err(|err| db_err(&err))?;
        let rows = stmt.query_map(params![agent_name, limit_i64], read_batch_row).map_err(|err| db_err(&err))?;
        let mut batches = Vec::new();
        for row in rows {
            batches.push(decode_batch_row(row.map_err(|err| db_err(&err))?)?);
        }
        Ok(batches)
    }

    /// Counts batches fired for `agent_name` at or after `since_epoch_secs`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn count_wakes_since(&self, agent_name: &str, since_epoch_secs: u64) -> Result<u32> {
        let since = to_i64(since_epoch_secs, "since_epoch_secs")?;
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM archon_wake_batches WHERE agent_name = ?1 AND fired_at >= ?2",
                params![agent_name, since],
                |r| r.get(0),
            )
            .map_err(|err| db_err(&err))?;
        to_u32(count, "wakes_count")
    }

    /// Counts batches initiated by other agents for `agent_name` at or after `since_epoch_secs`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn count_agent_wakes_since(&self, agent_name: &str, since_epoch_secs: u64) -> Result<u32> {
        let since = to_i64(since_epoch_secs, "since_epoch_secs")?;
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM archon_wake_batches
                 WHERE agent_name = ?1 AND wake_source = 'other_agent' AND fired_at >= ?2",
                params![agent_name, since],
                |r| r.get(0),
            )
            .map_err(|err| db_err(&err))?;
        to_u32(count, "agent_wakes_count")
    }

    /// Counts `reoffer` batches fired for `agent_name` at or after `since_epoch_secs`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn count_reoffers_since(&self, agent_name: &str, since_epoch_secs: u64) -> Result<u32> {
        let since = to_i64(since_epoch_secs, "since_epoch_secs")?;
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM archon_wake_batches
                 WHERE agent_name = ?1 AND trigger_kind = 'reoffer' AND fired_at >= ?2",
                params![agent_name, since],
                |r| r.get(0),
            )
            .map_err(|err| db_err(&err))?;
        to_u32(count, "reoffers_count")
    }
}

type RawBatchRow = (
    String,
    String,
    String,
    String,
    i64,
    Option<i64>,
    String,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    Option<String>,
    RawWakeStart,
);

type RawWakeStart = (Option<i64>, Option<i64>);

fn read_batch_row(r: &Row<'_>) -> rusqlite::Result<RawBatchRow> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
        r.get(7)?,
        r.get(8)?,
        r.get(9)?,
        r.get(10)?,
        r.get(11)?,
        r.get(12)?,
        r.get(13)?,
        r.get(14)?,
        r.get(15)?,
        (r.get(16)?, r.get(17)?),
    ))
}

fn decode_batch_row(row: RawBatchRow) -> Result<WakeBatchRecord> {
    Ok(WakeBatchRecord {
        batch_id: row.0,
        agent_name: row.1,
        trigger_kind: TriggerKind::parse(&row.2)?,
        source: WakeSource::parse(&row.3)?,
        fired_at: to_u64(row.4, "fired_at")?,
        finished_at: row.5.map(|v| to_u64(v, "finished_at")).transpose()?,
        outcome: BatchOutcome::parse(&row.6)?,
        attempt: to_u32(row.7, "attempt")?,
        answered_count: to_u32(row.8, "answered_count")?,
        dismissed_count: to_u32(row.9, "dismissed_count")?,
        untouched_count: to_u32(row.10, "untouched_count")?,
        input_tokens: to_u64(row.11, "input_tokens")?,
        cache_read_tokens: to_u64(row.12, "cache_read_tokens")?,
        output_tokens: to_u64(row.13, "output_tokens")?,
        cost_microusd: to_u64(row.14, "cost_microusd")?,
        error_text: row.15,
        start: decode_wake_start(row.16)?,
    })
}

fn decode_wake_start((turns, cost_microusd): RawWakeStart) -> Result<Option<WakeStart>> {
    let (Some(turns), Some(cost)) = (turns, cost_microusd) else { return Ok(None) };
    Ok(Some(WakeStart { turns: to_u64(turns, "start_turns")?, cost_microusd: to_u64(cost, "start_cost_microusd")? }))
}
