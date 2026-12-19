//! What the operator has read: the last time they opened, answered, or posted on each thread. A thread whose
//! `last_activity_at` is later than its read time shows as unread on the board.

use std::collections::BTreeMap;

use egregore_contracts::error::Result;
use egregore_contracts::ids::ThreadId;
use rusqlite::{Connection, params};

use crate::{DiviningStore, db_err, to_u64};

/// Records that the operator read `thread_id` at `at`, keeping the later time when one is already on record.
pub(crate) fn mark_read(conn: &Connection, thread_id: &str, at: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO operator_reads (thread_id, read_at) VALUES (?1, ?2)
         ON CONFLICT(thread_id) DO UPDATE SET read_at = MAX(read_at, excluded.read_at)",
        params![thread_id, at],
    )
    .map_err(|e| db_err(&e))
    .map(drop)
}

impl DiviningStore {
    /// Returns when the operator last read each thread they have read.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on `SQLite` failure, or a validation error for a malformed row.
    pub fn operator_reads(&self) -> Result<BTreeMap<ThreadId, u64>> {
        let mut stmt = self.conn.prepare("SELECT thread_id, read_at FROM operator_reads").map_err(|e| db_err(&e))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .map_err(|e| db_err(&e))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| db_err(&e))?;
        rows.into_iter().map(|(thread, at)| Ok((ThreadId::parse(&thread)?, to_u64(at, "read_at")?))).collect()
    }
}
