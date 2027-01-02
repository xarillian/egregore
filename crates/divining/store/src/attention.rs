//! The log of what the operator does on the board, and its retention.

use egregore_contracts::error::Result;
use egregore_contracts::ids::{BoardId, Cursor, Seq, ThreadId};
use egregore_divining_domain::{EngagementEvent, EngagementKind, NewEngagementEvent};
use egregore_divining_rank::{AttentionSignals, EngagementTally};
use rusqlite::params;

use crate::reads::mark_read;
use crate::{DbResult, DiviningStore, sql_limit, to_i64, to_u32, to_u64, write_transaction};

/// How long high-frequency attention rows (impressions, skips, and dwell samples) are kept.
pub(crate) const ATTENTION_RETENTION_SECS: u64 = 30 * 24 * 60 * 60;

/// Reads a stored kind. A snooze from before reminders reads as one, and stays in the log as it is, because a daemon that
/// still runs an older binary cannot read `reminder_set`.
fn read_kind(raw: &str) -> Result<EngagementKind> {
    if raw == "thread_snoozed" { Ok(EngagementKind::ReminderSet) } else { EngagementKind::parse(raw) }
}

impl DiviningStore {
    /// Appends a batch of engagement events atomically and returns the highest recorded [`Seq`]. An event without a
    /// board gets the board of its thread.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure.
    pub fn record_engagement(&self, events: &[NewEngagementEvent]) -> Result<Seq> {
        if events.is_empty() {
            return self.latest_attention_seq();
        }
        let tx = write_transaction(&self.conn)?;
        let mut last_seq = 0_u64;
        for event in events {
            let high = i64::from(u8::from(event.kind.is_high_frequency()));
            tx.execute(
                "INSERT INTO attention_log (kind, high_frequency, thread_id, board_id, dwell_ms, metadata_json, created_at)
                 VALUES (?1, ?2, ?3, COALESCE(?4, (SELECT board_id FROM threads WHERE id = ?3)), ?5, ?6, ?7)",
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
                kind: read_kind(&raw_kind)?,
                thread_id: raw_tid.as_deref().map(ThreadId::parse).transpose()?,
                board_id: raw_bid.as_deref().map(BoardId::parse).transpose()?,
                dwell_ms: to_u64(raw_dwell, "dwell_ms")?,
                metadata_json,
                created_at: to_u64(raw_created, "created_at")?,
            });
        }
        Ok(events)
    }

    /// Tallies the attention events of the last 30 days into the signals the feed ranks by. An engagement on a thread also
    /// counts toward that thread's author.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure or validation error if stored fields are
    /// malformed.
    pub fn attention_signals(&self, now_epoch_secs: u64) -> Result<AttentionSignals> {
        // Older skips are pruned and older opens are not, so counting those opens would raise their affinity over time.
        let oldest = now_epoch_secs.saturating_sub(ATTENTION_RETENTION_SECS);
        let mut stmt = self
            .conn
            .prepare(
                "SELECT a.kind, a.board_id, a.thread_id, t.author_id, COUNT(*)
                 FROM attention_log a
                 LEFT JOIN threads t ON t.id = a.thread_id
                 WHERE a.created_at >= ?1
                 GROUP BY a.kind, a.board_id, a.thread_id, t.author_id",
            )
            .db()?;
        let rows = stmt
            .query_map(params![to_i64(oldest, "created_at")?], |r| {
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
                    kind: read_kind(&raw_kind)?,
                    board_id: raw_bid.as_deref().map(BoardId::parse).transpose()?,
                    thread_id: raw_tid.as_deref().map(ThreadId::parse).transpose()?,
                    thread_author,
                    count: to_u32(raw_count, "attention tally")?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(AttentionSignals::from_tallies(&tallies))
    }

    /// Deletes impressions, skips, and dwell samples older than 30 days, and returns how many it deleted.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure.
    pub fn prune_high_frequency_attention(&self, now_epoch_secs: u64) -> Result<usize> {
        let oldest = now_epoch_secs.saturating_sub(ATTENTION_RETENTION_SECS);
        self.conn
            .execute(
                "DELETE FROM attention_log WHERE high_frequency = 1 AND created_at < ?1",
                params![to_i64(oldest, "created_at")?],
            )
            .db()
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
