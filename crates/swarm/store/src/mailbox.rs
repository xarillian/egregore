//! Durable per-agent mailbox operations backed by `archon_mailbox`.

use egregore_contracts::{Error, Result};
use egregore_swarm_core::{ActionStatus, ItemClosure, MailboxItem, MailboxPriority, MailboxStatus, PeerRole};
use rusqlite::{OptionalExtension as _, Row, params};

use crate::policy::insert_action;
use crate::{SwarmStore, db_err, next_prefixed_id, to_i64, to_u32, to_u64, write_transaction};

/// The `action_kind` of a dismissal in `archon_action_ledger`.
const DISMISSED_ACTION: &str = "mailbox_dismissed";

/// Input payload for inserting a new durable mailbox item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMailboxItem {
    pub agent_name: String,
    pub source: String,
    pub dedupe_key: String,
    pub priority: MailboxPriority,
    pub peer_id: Option<String>,
    pub peer_role: Option<PeerRole>,
    pub thread_id: Option<String>,
    pub reply_channel: Option<String>,
    pub title: String,
    pub body: String,
    pub payload_json: String,
    pub arrived_at: u64,
    pub next_eligible_at: u64,
}

/// Result of attempting to insert a mailbox item with deduplication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnqueueResult {
    Queued { item_id: String },
    Deduplicated { item_id: String },
}

/// Whether releasing untouched batch items increments `reoffer_count`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReofferCountUpdate {
    Keep,
    Increment,
}

/// Counts of pending mailbox items split by priority.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PendingMailboxCounts {
    pub waking: u32,
    pub passive: u32,
}

impl SwarmStore {
    /// Enqueues an item into `archon_mailbox`, deduplicating on `(agent_name, source, dedupe_key)`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `agent_name`, `source`, or `dedupe_key` is empty, or
    /// [`Error::Database`] on SQLite failure.
    pub fn enqueue_item(&self, item: &NewMailboxItem) -> Result<EnqueueResult> {
        if item.agent_name.trim().is_empty() || item.source.trim().is_empty() || item.dedupe_key.trim().is_empty() {
            return Err(Error::Validation(
                "mailbox item `agent_name`, `source`, and `dedupe_key` must not be empty".to_owned(),
            ));
        }
        // Look before taking the write lock, because every tick offers the replies on the board again.
        if let Some(item_id) = self.id_of_duplicate(item)? {
            return Ok(EnqueueResult::Deduplicated { item_id });
        }
        let tx = write_transaction(&self.conn)?;
        if let Some(item_id) = self.id_of_duplicate(item)? {
            return Ok(EnqueueResult::Deduplicated { item_id });
        }

        let item_id = next_prefixed_id(&tx, "archon_mailbox", "mbx")?;
        let arrived = to_i64(item.arrived_at, "arrived_at")?;
        let eligible = to_i64(item.next_eligible_at, "next_eligible_at")?;
        let payload = if item.payload_json.trim().is_empty() { "{}" } else { item.payload_json.as_str() };
        self.conn
            .execute(
                "INSERT INTO archon_mailbox (
                    id, agent_name, source, dedupe_key, priority, peer_id, peer_role, thread_id,
                    reply_channel, title, body, payload_json, arrived_at, next_eligible_at, status
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, 'pending')",
                params![
                    item_id,
                    item.agent_name,
                    item.source,
                    item.dedupe_key,
                    item.priority.as_str(),
                    item.peer_id.as_deref(),
                    item.peer_role.map(PeerRole::as_str),
                    item.thread_id.as_deref(),
                    item.reply_channel.as_deref(),
                    item.title,
                    item.body,
                    payload,
                    arrived,
                    eligible
                ],
            )
            .map_err(|err| db_err(&err))?;
        tx.commit().map_err(|err| db_err(&err))?;
        Ok(EnqueueResult::Queued { item_id })
    }

    fn id_of_duplicate(&self, item: &NewMailboxItem) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT id FROM archon_mailbox WHERE agent_name = ?1 AND source = ?2 AND dedupe_key = ?3",
                params![item.agent_name, item.source, item.dedupe_key],
                |r| r.get(0),
            )
            .optional()
            .map_err(|err| db_err(&err))
    }

    /// Reads one mailbox item by its ID.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn get_mailbox_item(&self, item_id: &str) -> Result<Option<MailboxItem>> {
        let row = self
            .conn
            .query_row(
                "SELECT id, agent_name, source, dedupe_key, priority, peer_id, peer_role, thread_id,
                        reply_channel, title, body, payload_json, arrived_at, next_eligible_at,
                        batch_id, status, close_reason, closed_at, reoffer_count
                 FROM archon_mailbox
                 WHERE id = ?1",
                params![item_id],
                read_mailbox_row,
            )
            .optional()
            .map_err(|err| db_err(&err))?;
        row.map(decode_mailbox_row).transpose()
    }

    /// Lists all `pending` mailbox items for `agent_name`, ordered oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn list_pending_items(&self, agent_name: &str) -> Result<Vec<MailboxItem>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, agent_name, source, dedupe_key, priority, peer_id, peer_role, thread_id,
                        reply_channel, title, body, payload_json, arrived_at, next_eligible_at,
                        batch_id, status, close_reason, closed_at, reoffer_count
                 FROM archon_mailbox
                 WHERE agent_name = ?1 AND status = 'pending'
                 ORDER BY arrived_at ASC, rowid ASC",
            )
            .map_err(|err| db_err(&err))?;
        let rows = stmt.query_map(params![agent_name], read_mailbox_row).map_err(|err| db_err(&err))?;
        let mut items = Vec::new();
        for row in rows {
            items.push(decode_mailbox_row(row.map_err(|err| db_err(&err))?)?);
        }
        Ok(items)
    }

    /// Takes the pending items from `source` out of the batch `batch_id`, whose retries ran out, so that they wake the
    /// archon as new items do, at `next_eligible_at` or at their own later time.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn requeue_items_from(&self, source: &str, batch_id: &str, next_eligible_at: u64) -> Result<()> {
        let eligible = to_i64(next_eligible_at, "next_eligible_at")?;
        self.conn
            .execute(
                "UPDATE archon_mailbox
                 SET batch_id = NULL, next_eligible_at = MAX(next_eligible_at, ?3)
                 WHERE source = ?1 AND batch_id = ?2 AND status = 'pending'",
                params![source, batch_id, eligible],
            )
            .map(drop)
            .map_err(|err| db_err(&err))
    }

    /// Lists the threads that the `pending` and `in_flight` items of every agent from `source` are about.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn open_threads_from(&self, source: &str) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT DISTINCT thread_id FROM archon_mailbox
                 WHERE source = ?1 AND status IN ('pending', 'in_flight') AND thread_id IS NOT NULL",
            )
            .map_err(|err| db_err(&err))?;
        let rows = stmt.query_map(params![source], |row| row.get(0)).map_err(|err| db_err(&err))?;
        rows.map(|row| row.map_err(|err| db_err(&err))).collect()
    }

    /// Lists mailbox items assigned to `batch_id`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn list_items_for_batch(&self, batch_id: &str) -> Result<Vec<MailboxItem>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, agent_name, source, dedupe_key, priority, peer_id, peer_role, thread_id,
                        reply_channel, title, body, payload_json, arrived_at, next_eligible_at,
                        batch_id, status, close_reason, closed_at, reoffer_count
                 FROM archon_mailbox
                 WHERE batch_id = ?1
                 ORDER BY arrived_at ASC, rowid ASC",
            )
            .map_err(|err| db_err(&err))?;
        let rows = stmt.query_map(params![batch_id], read_mailbox_row).map_err(|err| db_err(&err))?;
        let mut items = Vec::new();
        for row in rows {
            items.push(decode_mailbox_row(row.map_err(|err| db_err(&err))?)?);
        }
        Ok(items)
    }

    /// Lists recent mailbox items for `agent_name` newest first, bounded by `limit`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn list_recent_items(&self, agent_name: &str, limit: usize) -> Result<Vec<MailboxItem>> {
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, agent_name, source, dedupe_key, priority, peer_id, peer_role, thread_id,
                        reply_channel, title, body, payload_json, arrived_at, next_eligible_at,
                        batch_id, status, close_reason, closed_at, reoffer_count
                 FROM archon_mailbox
                 WHERE agent_name = ?1
                 ORDER BY arrived_at DESC, rowid DESC
                 LIMIT ?2",
            )
            .map_err(|err| db_err(&err))?;
        let rows = stmt.query_map(params![agent_name, limit_i64], read_mailbox_row).map_err(|err| db_err(&err))?;
        let mut items = Vec::new();
        for row in rows {
            items.push(decode_mailbox_row(row.map_err(|err| db_err(&err))?)?);
        }
        Ok(items)
    }

    /// Marks `item_ids` as `in_flight` under `batch_id` inside a transaction.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn claim_items_for_batch(&self, item_ids: &[String], batch_id: &str) -> Result<usize> {
        let tx = write_transaction(&self.conn)?;
        let mut claimed = 0_usize;
        for item_id in item_ids {
            let changed = tx
                .execute(
                    "UPDATE archon_mailbox
                     SET status = 'in_flight', batch_id = ?2
                     WHERE id = ?1 AND status = 'pending'",
                    params![item_id, batch_id],
                )
                .map_err(|err| db_err(&err))?;
            claimed = claimed.saturating_add(changed);
        }
        tx.commit().map_err(|err| db_err(&err))?;
        Ok(claimed)
    }

    /// Closes a mailbox item with an explicit disposition (`answered` or `dismissed`)
    /// and writes a matching entry into `archon_action_ledger`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if the item does not exist or belongs to another agent, or
    /// [`Error::Database`] on SQLite failure.
    pub fn close_item(
        &self,
        agent_name: &str,
        item_id: &str,
        closure: ItemClosure,
        reason: &str,
        closed_at: u64,
    ) -> Result<MailboxItem> {
        let tx = write_transaction(&self.conn)?;
        let item = self
            .get_mailbox_item(item_id)?
            .ok_or_else(|| Error::Validation(format!("mailbox item `{item_id}` not found")))?;
        if item.agent_name != agent_name {
            return Err(Error::Validation(format!(
                "mailbox item `{item_id}` belongs to `{}`, not `{agent_name}`",
                item.agent_name
            )));
        }
        let closed_i64 = to_i64(closed_at, "closed_at")?;
        self.conn
            .execute(
                "UPDATE archon_mailbox
                 SET status = ?2, close_reason = ?3, closed_at = ?4
                 WHERE id = ?1",
                params![item_id, closure.as_str(), reason, closed_i64],
            )
            .map_err(|err| db_err(&err))?;
        insert_action(
            &tx,
            &crate::NewActionEntry {
                agent_name,
                batch_id: item.batch_id.as_deref(),
                action_kind: &format!("mailbox_{}", closure.as_str()),
                target_ref: item_id,
                status: ActionStatus::Recorded,
                detail_json: "{}",
                created_at: closed_at,
            },
        )?;
        tx.commit().map_err(|err| db_err(&err))?;
        self.get_mailbox_item(item_id)?
            .ok_or_else(|| Error::Database(format!("mailbox item `{item_id}` disappeared after close")))
    }

    /// Dismisses a `pending` item of `agent_name`, records it in `archon_action_ledger`, and returns whether the item was
    /// pending. An item that a turn reads or that is closed stays as it is.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn dismiss_pending_item(&self, agent_name: &str, item_id: &str, reason: &str, closed_at: u64) -> Result<bool> {
        let closed = to_i64(closed_at, "closed_at")?;
        self.change_item(|| {
            let changed = self
                .conn
                .execute(
                    "UPDATE archon_mailbox
                     SET status = 'dismissed', close_reason = ?3, closed_at = ?4
                     WHERE id = ?1 AND agent_name = ?2 AND status = 'pending'",
                    params![item_id, agent_name, reason, closed],
                )
                .map_err(|err| db_err(&err))?;
            if changed > 0 {
                self.record_action(&crate::NewActionEntry {
                    agent_name,
                    batch_id: None,
                    action_kind: DISMISSED_ACTION,
                    target_ref: item_id,
                    status: ActionStatus::Recorded,
                    detail_json: "{}",
                    created_at: closed_at,
                })?;
            }
            Ok(changed > 0)
        })
    }

    /// Makes a dismissed item of `agent_name` pending again, removes the entry that its last dismissal wrote to
    /// `archon_action_ledger`, and returns whether the item was dismissed.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn reopen_item(&self, agent_name: &str, item_id: &str) -> Result<bool> {
        self.change_item(|| {
            let changed = self
                .conn
                .execute(
                    "UPDATE archon_mailbox
                     SET status = 'pending', close_reason = NULL, closed_at = NULL
                     WHERE id = ?1 AND agent_name = ?2 AND status = 'dismissed'",
                    params![item_id, agent_name],
                )
                .map_err(|err| db_err(&err))?;
            if changed > 0 {
                self.conn
                    .execute(
                        "DELETE FROM archon_action_ledger
                         WHERE rowid = (SELECT MAX(rowid) FROM archon_action_ledger
                                        WHERE agent_name = ?1 AND target_ref = ?2 AND action_kind = ?3)",
                        params![agent_name, item_id, DISMISSED_ACTION],
                    )
                    .map_err(|err| db_err(&err))?;
            }
            Ok(changed > 0)
        })
    }

    /// Deletes a `pending` item of `agent_name` that no turn can get yet at `now_epoch_secs`, and returns whether there
    /// was one.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn delete_held_item(&self, agent_name: &str, item_id: &str, now_epoch_secs: u64) -> Result<bool> {
        let now = to_i64(now_epoch_secs, "now_epoch_secs")?;
        self.conn
            .execute(
                "DELETE FROM archon_mailbox
                 WHERE id = ?1 AND agent_name = ?2 AND status = 'pending' AND next_eligible_at > ?3",
                params![item_id, agent_name, now],
            )
            .map(|deleted| deleted > 0)
            .map_err(|err| db_err(&err))
    }

    /// Runs `change` in one transaction, which an error rolls back.
    fn change_item(&self, change: impl FnOnce() -> Result<bool>) -> Result<bool> {
        let transaction = rusqlite::Transaction::new_unchecked(&self.conn, rusqlite::TransactionBehavior::Immediate)
            .map_err(|err| db_err(&err))?;
        let changed = change()?;
        transaction.commit().map_err(|err| db_err(&err))?;
        Ok(changed)
    }

    /// Returns any `in_flight` items from `batch_id` back to `pending` so retries or reoffers never drop them.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn release_untouched_batch_items(
        &self,
        batch_id: &str,
        next_eligible_at: u64,
        reoffer_update: ReofferCountUpdate,
    ) -> Result<u32> {
        let eligible = to_i64(next_eligible_at, "next_eligible_at")?;
        let inc = match reoffer_update {
            ReofferCountUpdate::Keep => 0_i64,
            ReofferCountUpdate::Increment => 1_i64,
        };
        let changed = self
            .conn
            .execute(
                "UPDATE archon_mailbox
                 SET status = 'pending',
                     next_eligible_at = ?2,
                     reoffer_count = reoffer_count + ?3
                 WHERE batch_id = ?1 AND status = 'in_flight'",
                params![batch_id, eligible, inc],
            )
            .map_err(|err| db_err(&err))?;
        u32::try_from(changed).map_err(|err| Error::Database(format!("released item count out of u32 range: {err}")))
    }

    /// Expires `pending` items older than `cutoff_epoch_secs` so dead queues do not grow unbounded.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn expire_stale_pending_items(&self, cutoff_epoch_secs: u64, expired_at: u64) -> Result<usize> {
        let cutoff = to_i64(cutoff_epoch_secs, "cutoff_epoch_secs")?;
        let now = to_i64(expired_at, "expired_at")?;
        self.conn
            .execute(
                "UPDATE archon_mailbox
                 SET status = 'expired', close_reason = 'expired after retention window', closed_at = ?2
                 WHERE status = 'pending' AND arrived_at < ?1",
                params![cutoff, now],
            )
            .map_err(|err| db_err(&err))
    }

    /// Counts pending `waking` and `passive` items for `agent_name`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn count_pending_by_priority(&self, agent_name: &str) -> Result<PendingMailboxCounts> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT priority, COUNT(*)
                 FROM archon_mailbox
                 WHERE agent_name = ?1 AND status = 'pending'
                 GROUP BY priority",
            )
            .map_err(|err| db_err(&err))?;
        let rows = stmt
            .query_map(params![agent_name], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .map_err(|err| db_err(&err))?;
        let mut counts = PendingMailboxCounts::default();
        for row in rows {
            let (priority_raw, count) = row.map_err(|err| db_err(&err))?;
            let value = to_u32(count, "pending_count")?;
            match MailboxPriority::parse(&priority_raw)? {
                MailboxPriority::Waking => counts.waking = value,
                MailboxPriority::Passive => counts.passive = value,
            }
        }
        Ok(counts)
    }
}

type RawMailboxRow = (
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
    String,
    String,
    i64,
    i64,
    Option<String>,
    String,
    Option<String>,
    Option<i64>,
    i64,
);

fn read_mailbox_row(r: &Row<'_>) -> rusqlite::Result<RawMailboxRow> {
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
        r.get(16)?,
        r.get(17)?,
        r.get(18)?,
    ))
}

fn decode_mailbox_row(row: RawMailboxRow) -> Result<MailboxItem> {
    Ok(MailboxItem {
        id: row.0,
        agent_name: row.1,
        source: row.2,
        dedupe_key: row.3,
        priority: MailboxPriority::parse(&row.4)?,
        peer_id: row.5,
        peer_role: row.6.as_deref().map(PeerRole::parse_lossy),
        thread_id: row.7,
        reply_channel: row.8,
        title: row.9,
        body: row.10,
        payload_json: row.11,
        arrived_at: to_u64(row.12, "arrived_at")?,
        next_eligible_at: to_u64(row.13, "next_eligible_at")?,
        batch_id: row.14,
        status: MailboxStatus::parse(&row.15)?,
        close_reason: row.16,
        closed_at: row.17.map(|v| to_u64(v, "closed_at")).transpose()?,
        reoffer_count: to_u32(row.18, "reoffer_count")?,
    })
}
