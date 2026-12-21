//! Bridge polling cursors.

use egregore_contracts::error::Result;
use rusqlite::{OptionalExtension as _, params};

use crate::{DbResult, DiviningStore};

impl DiviningStore {
    /// Returns the stored polling cursor for `(bridge, external_channel_id)`.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure.
    pub fn bridge_cursor(&self, bridge: &str, external_channel_id: &str) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT cursor FROM bridge_cursors WHERE bridge = ?1 AND external_channel_id = ?2",
                params![bridge, external_channel_id],
                |r| r.get(0),
            )
            .optional()
            .db()
    }

    /// Updates the stored polling cursor for `(bridge, external_channel_id)`.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure.
    pub fn set_bridge_cursor(&self, bridge: &str, external_channel_id: &str, cursor: &str) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO bridge_cursors (bridge, external_channel_id, cursor)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(bridge, external_channel_id) DO UPDATE SET cursor = excluded.cursor",
                params![bridge, external_channel_id, cursor],
            )
            .db()?;
        Ok(())
    }
}
