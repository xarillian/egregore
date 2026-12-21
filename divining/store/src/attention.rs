//! Append-only attention log, consumer checkpoints, and safe retention pruning.

use egregore_contracts::error::Result;
use egregore_contracts::ids::{BoardId, Cursor, Seq, ThreadId};
use egregore_divining_domain::{EngagementEvent, EngagementKind, NewEngagementEvent};
use egregore_divining_rank::{AttentionSignals, EngagementTally};
use rusqlite::{OptionalExtension as _, params};

use crate::reads::mark_read;
use crate::{DbResult, DiviningStore, sql_limit, to_i64, to_u32, to_u64};

impl DiviningStore {
    /// Appends a batch of engagement events atomically and returns the highest recorded [`Seq`].
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure.
    pub fn record_engagement(&self, events: &[NewEngagementEvent]) -> Result<Seq> {
        if events.is_empty() {
            return self.latest_attention_seq();
        }
        let tx = self.conn.unchecked_transaction().db()?;
        let mut last_seq = 0_u64;
        for event in events {
            let high = i64::from(u8::from(event.kind.is_high_frequency()));
            tx.execute(
                "INSERT INTO attention_log (kind, high_frequency, thread_id, board_id, dwell_ms, metadata_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    event.kind.as_str(),
                    high,
                    event.thread_id.as_ref().map(ThreadId::as_str),
                    event.board_id.as_ref().map(BoardId::as_str),
                    to_i64(event.dwell_ms, "dwell_ms")?,
                    if event.metadata_json.trim().is_empty() { "{}" } else { event.metadata_json.as_str() },
                    to_i64(event.created_at, "created_at")?,
                ],
            )
            .db()?;
            last_seq = to_u64(tx.last_insert_rowid(), "attention_log.seq")?;
            if let Some(thread_id) = &event.thread_id
                && matches!(event.kind, EngagementKind::ThreadOpened | EngagementKind::ReplySent)
            {
                mark_read(&tx, thread_id.as_str(), to_i64(event.created_at, "created_at")?)?;
            }
        }
        tx.commit().db()?;
        Ok(Seq::new(last_seq))
    }

    /// Reads engagement events strictly after `cursor`, ordered by monotonic `seq`.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure or validation error if stored fields are malformed.
    pub fn read_attention_since(&self, cursor: Cursor, limit: u32) -> Result<Vec<EngagementEvent>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT seq, kind, thread_id, board_id, dwell_ms, metadata_json, created_at
                 FROM attention_log
                 WHERE seq > ?1
                 ORDER BY seq ASC
                 LIMIT ?2",
            )
            .db()?;
        let rows = stmt
            .query_map(params![to_i64(cursor.after_seq(), "cursor")?, sql_limit(limit)], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, i64>(6)?,
                ))
            })
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?;

        let mut events = Vec::with_capacity(rows.len());
        for (raw_seq, raw_kind, raw_tid, raw_bid, raw_dwell, metadata_json, raw_created) in rows {
            events.push(EngagementEvent {
                seq: Seq::new(to_u64(raw_seq, "seq")?),
                kind: EngagementKind::parse(&raw_kind)?,
                thread_id: raw_tid.as_deref().map(ThreadId::parse).transpose()?,
                board_id: raw_bid.as_deref().map(BoardId::parse).transpose()?,
                dwell_ms: to_u64(raw_dwell, "dwell_ms")?,
                metadata_json,
                created_at: to_u64(raw_created, "created_at")?,
            });
        }
        Ok(events)
    }

    /// Tallies the whole attention log into the signals the feed ranks by. An engagement on a thread also counts toward
    /// that thread's author.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure or validation error if stored fields are
    /// malformed.
    pub fn attention_signals(&self) -> Result<AttentionSignals> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT a.kind, a.board_id, a.thread_id, t.author_id, COUNT(*)
                 FROM attention_log a
                 LEFT JOIN threads t ON t.id = a.thread_id
                 GROUP BY a.kind, a.board_id, a.thread_id, t.author_id",
            )
            .db()?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?;
        let tallies = rows
            .into_iter()
            .map(|(raw_kind, raw_bid, raw_tid, thread_author, raw_count)| {
                Ok(EngagementTally {
                    kind: EngagementKind::parse(&raw_kind)?,
                    board_id: raw_bid.as_deref().map(BoardId::parse).transpose()?,
                    thread_id: raw_tid.as_deref().map(ThreadId::parse).transpose()?,
                    thread_author,
                    count: to_u32(raw_count, "attention tally")?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(AttentionSignals::from_tallies(&tallies))
    }

    /// Advances the stored attention checkpoint for `consumer` monotonically.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure.
    pub fn ack_attention_checkpoint(&self, consumer: &str, seq: Seq, updated_at: u64) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO attention_checkpoints (consumer, last_seq, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(consumer) DO UPDATE SET
                     last_seq = MAX(attention_checkpoints.last_seq, excluded.last_seq),
                     updated_at = excluded.updated_at",
                params![consumer, to_i64(seq.value(), "seq")?, to_i64(updated_at, "updated_at")?],
            )
            .db()?;
        Ok(())
    }

    /// Returns the last acknowledged attention cursor for `consumer`.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure.
    pub fn attention_checkpoint(&self, consumer: &str) -> Result<Cursor> {
        let raw: Option<i64> = self
            .conn
            .query_row("SELECT last_seq FROM attention_checkpoints WHERE consumer = ?1", params![consumer], |r| {
                r.get(0)
            })
            .optional()
            .db()?;
        match raw {
            Some(seq) => Ok(Cursor::new(to_u64(seq, "last_seq")?)),
            None => Ok(Cursor::START),
        }
    }

    /// Deletes high-frequency rows older than `older_than_epoch_secs` whose `seq` is at or below the
    /// minimum acknowledged checkpoint across all consumers. Returns `0` if no consumer checkpoint
    /// is registered yet so events are never dropped before being observed.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure.
    pub fn prune_high_frequency_attention(&self, older_than_epoch_secs: u64) -> Result<usize> {
        let min_seq: Option<i64> =
            self.conn.query_row("SELECT MIN(last_seq) FROM attention_checkpoints", [], |r| r.get(0)).db()?;
        let Some(safe_seq) = min_seq else {
            return Ok(0);
        };
        let deleted = self
            .conn
            .execute(
                "DELETE FROM attention_log WHERE high_frequency = 1 AND created_at < ?1 AND seq <= ?2",
                params![to_i64(older_than_epoch_secs, "older_than_epoch_secs")?, safe_seq],
            )
            .db()?;
        Ok(deleted)
    }

    /// Returns the highest sequence number currently in `attention_log`, or `0` if empty.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure.
    pub fn latest_attention_seq(&self) -> Result<Seq> {
        let max_seq: i64 =
            self.conn.query_row("SELECT COALESCE(MAX(seq), 0) FROM attention_log", [], |r| r.get(0)).db()?;
        Ok(Seq::new(to_u64(max_seq, "attention_log.seq")?))
    }
}
