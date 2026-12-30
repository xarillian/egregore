//! What the operator has read: the last time they opened, answered, or posted on each thread. A thread whose
//! `last_activity_at` is later than its read time shows as unread on the board.

use std::collections::BTreeMap;

use egregore_contracts::error::Result;
use egregore_contracts::ids::ThreadId;
use rusqlite::{Connection, OptionalExtension as _, params};

use crate::{DbResult, DiviningStore, to_u64};

/// Records that the operator read `thread_id` at `at`, keeping the later time when one is already on record.
pub(crate) fn mark_read(conn: &Connection, thread_id: &str, at: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO operator_reads (thread_id, read_at) VALUES (?1, ?2)
         ON CONFLICT(thread_id) DO UPDATE SET read_at = MAX(read_at, excluded.read_at)",
        params![thread_id, at],
    )
    .db()
    .map(drop)
}

/// Runs `write`, which calls [`mark_read`] on `thread_id`, and records that read at `at` instead of at the time `write`
/// gives. A later read already on record stays.
pub(crate) fn mark_read_as_of<T>(
    conn: &Connection,
    thread_id: &str,
    at: i64,
    write: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let before: Option<i64> = conn
        .query_row("SELECT read_at FROM operator_reads WHERE thread_id = ?1", [thread_id], |r| r.get(0))
        .optional()
        .db()?;
    let written = write()?;
    let read_at = before.map_or(at, |before| before.max(at));
    conn.execute("UPDATE operator_reads SET read_at = ?2 WHERE thread_id = ?1", params![thread_id, read_at]).db()?;
    Ok(written)
}

impl DiviningStore {
    /// Returns when the operator last read each thread they have read.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on `SQLite` failure, or a validation error for a malformed row.
    pub fn operator_reads(&self) -> Result<BTreeMap<ThreadId, u64>> {
        let mut stmt = self.conn.prepare("SELECT thread_id, read_at FROM operator_reads").db()?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?;
        rows.into_iter().map(|(thread, at)| Ok((ThreadId::parse(&thread)?, to_u64(at, "read_at")?))).collect()
    }
}
