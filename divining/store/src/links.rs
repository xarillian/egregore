//! External bridge message links and polling cursors.

use egregore_contracts::error::Result;
use egregore_contracts::ids::{MessageId, ThreadId};
use egregore_divining_domain::ExternalLink;
use rusqlite::{OptionalExtension as _, params};

use crate::{DiviningStore, db_err};

impl DiviningStore {
    /// Stores or updates a mapping between a thread/message and an external bridge message.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure.
    pub fn record_external_link(&self, link: &ExternalLink) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO external_links (thread_id, message_id, bridge, external_channel_id, external_message_id)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(thread_id, bridge, external_channel_id, external_message_id) DO UPDATE SET
                     message_id = excluded.message_id",
                params![
                    link.thread_id.as_str(),
                    link.message_id.as_ref().map(MessageId::as_str),
                    link.bridge,
                    link.external_channel_id,
                    link.external_message_id,
                ],
            )
            .map_err(|e| db_err(&e))?;
        Ok(())
    }

    /// Lists all external links recorded for `bridge`.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure or validation error if IDs are malformed.
    pub fn list_external_links(&self, bridge: &str) -> Result<Vec<ExternalLink>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT thread_id, message_id, bridge, external_channel_id, external_message_id
                 FROM external_links WHERE bridge = ?1 ORDER BY thread_id ASC",
            )
            .map_err(|e| db_err(&e))?;
        let rows = stmt
            .query_map(params![bridge], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })
            .map_err(|e| db_err(&e))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| db_err(&e))?;
        rows.into_iter()
            .map(|(tid, mid, bridge, channel_id, msg_id)| {
                Ok(ExternalLink {
                    thread_id: ThreadId::parse(&tid)?,
                    message_id: mid.as_deref().map(MessageId::parse).transpose()?,
                    bridge,
                    external_channel_id: channel_id,
                    external_message_id: msg_id,
                })
            })
            .collect()
    }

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
            .map_err(|e| db_err(&e))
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
            .map_err(|e| db_err(&e))?;
        Ok(())
    }
}
