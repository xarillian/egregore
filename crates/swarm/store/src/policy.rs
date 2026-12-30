//! Durable schedules, pairwise pacing, muted peers, briefings, action ledger, and self-scheduled alarms.

use egregore_contracts::{Error, Result};
use egregore_swarm_core::{
    ActionLedgerEntry, ActionStatus, AgentAlarm, AgentBriefing, AgentScheduleState, AlarmStatus, MutedPeer,
    PacingRecord,
};
use rusqlite::{OptionalExtension as _, Transaction, params};

use crate::{SwarmStore, db_err, next_prefixed_id, to_i64, to_u32, to_u64, write_transaction};

/// Input payload for recording an outbound action in `archon_action_ledger`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewActionEntry<'a> {
    pub agent_name: &'a str,
    pub batch_id: Option<&'a str>,
    pub action_kind: &'a str,
    pub target_ref: &'a str,
    pub status: ActionStatus,
    pub detail_json: &'a str,
    pub created_at: u64,
}

impl SwarmStore {
    /// Reads the durable schedule row for `agent_name`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn get_schedule(&self, agent_name: &str) -> Result<Option<AgentScheduleState>> {
        let row = self
            .conn
            .query_row(
                "SELECT agent_name, launched_at, last_fired_at, last_boundary, next_due_at
                 FROM archon_schedules
                 WHERE agent_name = ?1",
                params![agent_name],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, Option<i64>>(4)?,
                    ))
                },
            )
            .optional()
            .map_err(|err| db_err(&err))?;
        row.map(|(name, launched, last_fired, boundary, next_due)| {
            Ok(AgentScheduleState {
                agent_name: name,
                launched_at: to_u64(launched, "launched_at")?,
                last_fired_at: last_fired.map(|v| to_u64(v, "last_fired_at")).transpose()?,
                last_boundary: to_u64(boundary, "last_boundary")?,
                next_due_at: next_due.map(|v| to_u64(v, "next_due_at")).transpose()?,
            })
        })
        .transpose()
    }

    /// Inserts or updates an agent's schedule cursor.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn upsert_schedule(&self, schedule: &AgentScheduleState) -> Result<()> {
        let launched = to_i64(schedule.launched_at, "launched_at")?;
        let last_fired = schedule.last_fired_at.map(|v| to_i64(v, "last_fired_at")).transpose()?;
        let boundary = to_i64(schedule.last_boundary, "last_boundary")?;
        let next_due = schedule.next_due_at.map(|v| to_i64(v, "next_due_at")).transpose()?;
        self.conn
            .execute(
                "INSERT INTO archon_schedules (agent_name, launched_at, last_fired_at, last_boundary, next_due_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(agent_name) DO UPDATE SET
                     launched_at = excluded.launched_at,
                     last_fired_at = excluded.last_fired_at,
                     last_boundary = excluded.last_boundary,
                     next_due_at = excluded.next_due_at",
                params![schedule.agent_name, launched, last_fired, boundary, next_due],
            )
            .map_err(|err| db_err(&err))?;
        Ok(())
    }

    /// Deletes the schedule cursor of `agent_name`, which has no schedule any more.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn forget_schedule(&self, agent_name: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM archon_schedules WHERE agent_name = ?1", params![agent_name])
            .map_err(|err| db_err(&err))?;
        Ok(())
    }

    /// Reads one pairwise pacing record.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn get_pacing(&self, agent_name: &str, peer_id: &str, thread_id: &str) -> Result<Option<PacingRecord>> {
        let row = self
            .conn
            .query_row(
                "SELECT agent_name, peer_id, thread_id, consecutive_replies, last_reply_at, next_wake_at
                 FROM archon_pacing
                 WHERE agent_name = ?1 AND peer_id = ?2 AND thread_id = ?3",
                params![agent_name, peer_id, thread_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, i64>(5)?,
                    ))
                },
            )
            .optional()
            .map_err(|err| db_err(&err))?;
        row.map(|(agent, peer, thread, replies, last_reply, next_wake)| {
            Ok(PacingRecord {
                agent_name: agent,
                peer_id: peer,
                thread_id: thread,
                consecutive_replies: to_u32(replies, "consecutive_replies")?,
                last_reply_at: to_u64(last_reply, "last_reply_at")?,
                next_wake_at: to_u64(next_wake, "next_wake_at")?,
            })
        })
        .transpose()
    }

    /// Lists all pairwise pacing records for `agent_name`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn list_pacing(&self, agent_name: &str) -> Result<Vec<PacingRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT agent_name, peer_id, thread_id, consecutive_replies, last_reply_at, next_wake_at
                 FROM archon_pacing
                 WHERE agent_name = ?1
                 ORDER BY next_wake_at DESC, peer_id ASC, thread_id ASC",
            )
            .map_err(|err| db_err(&err))?;
        let rows = stmt
            .query_map(params![agent_name], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            })
            .map_err(|err| db_err(&err))?;
        let mut records = Vec::new();
        for row in rows {
            let (agent, peer, thread, replies, last_reply, next_wake) = row.map_err(|err| db_err(&err))?;
            records.push(PacingRecord {
                agent_name: agent,
                peer_id: peer,
                thread_id: thread,
                consecutive_replies: to_u32(replies, "consecutive_replies")?,
                last_reply_at: to_u64(last_reply, "last_reply_at")?,
                next_wake_at: to_u64(next_wake, "next_wake_at")?,
            });
        }
        Ok(records)
    }

    /// Inserts or updates a pairwise pacing record.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn upsert_pacing(&self, record: &PacingRecord) -> Result<()> {
        let replies = i64::from(record.consecutive_replies);
        let last_reply = to_i64(record.last_reply_at, "last_reply_at")?;
        let next_wake = to_i64(record.next_wake_at, "next_wake_at")?;
        self.conn
            .execute(
                "INSERT INTO archon_pacing (agent_name, peer_id, thread_id, consecutive_replies, last_reply_at, next_wake_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(agent_name, peer_id, thread_id) DO UPDATE SET
                     consecutive_replies = excluded.consecutive_replies,
                     last_reply_at = excluded.last_reply_at,
                     next_wake_at = excluded.next_wake_at",
                params![record.agent_name, record.peer_id, record.thread_id, replies, last_reply, next_wake],
            )
            .map_err(|err| db_err(&err))?;
        Ok(())
    }

    /// Adds or updates a muted peer for `agent_name`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `peer_id` is empty or [`Error::Database`] on SQLite failure.
    pub fn add_muted_peer(&self, agent_name: &str, peer_id: &str, reason: &str, created_at: u64) -> Result<()> {
        if peer_id.trim().is_empty() {
            return Err(Error::Validation("muted peer_id must not be empty".to_owned()));
        }
        let created = to_i64(created_at, "created_at")?;
        self.conn
            .execute(
                "INSERT INTO archon_muted_peers (agent_name, peer_id, reason, created_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(agent_name, peer_id) DO UPDATE SET
                     reason = excluded.reason,
                     created_at = excluded.created_at",
                params![agent_name, peer_id, reason, created],
            )
            .map_err(|err| db_err(&err))?;
        Ok(())
    }

    /// Removes `peer_id` from `agent_name`'s muted peers.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn remove_muted_peer(&self, agent_name: &str, peer_id: &str) -> Result<bool> {
        let deleted = self
            .conn
            .execute(
                "DELETE FROM archon_muted_peers WHERE agent_name = ?1 AND peer_id = ?2",
                params![agent_name, peer_id],
            )
            .map_err(|err| db_err(&err))?;
        Ok(deleted > 0)
    }

    /// Lists all muted peers for `agent_name` ordered by `peer_id`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn list_muted_peers(&self, agent_name: &str) -> Result<Vec<MutedPeer>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT agent_name, peer_id, reason, created_at
                 FROM archon_muted_peers
                 WHERE agent_name = ?1
                 ORDER BY peer_id ASC",
            )
            .map_err(|err| db_err(&err))?;
        let rows = stmt
            .query_map(params![agent_name], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?))
            })
            .map_err(|err| db_err(&err))?;
        let mut peers = Vec::new();
        for row in rows {
            let (agent, peer, reason, created) = row.map_err(|err| db_err(&err))?;
            peers.push(MutedPeer {
                agent_name: agent,
                peer_id: peer,
                reason,
                created_at: to_u64(created, "created_at")?,
            });
        }
        Ok(peers)
    }

    /// Creates or replaces a keyed operator briefing for `agent_name`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `brief_key` or `body` is empty, or [`Error::Database`] on SQLite failure.
    pub fn set_briefing(
        &self,
        agent_name: &str,
        brief_key: &str,
        body: &str,
        expires_at: Option<u64>,
        created_at: u64,
    ) -> Result<AgentBriefing> {
        if brief_key.trim().is_empty() || body.trim().is_empty() {
            return Err(Error::Validation("briefing `brief_key` and `body` must not be empty".to_owned()));
        }
        let expires = expires_at.map(|v| to_i64(v, "expires_at")).transpose()?;
        let created = to_i64(created_at, "created_at")?;
        let tx = write_transaction(&self.conn)?;
        let id = next_prefixed_id(&tx, "archon_briefings", "brf")?;
        self.conn
            .execute(
                "INSERT INTO archon_briefings (id, agent_name, brief_key, body, expires_at, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(agent_name, brief_key) DO UPDATE SET
                     body = excluded.body,
                     expires_at = excluded.expires_at,
                     created_at = excluded.created_at",
                params![id, agent_name, brief_key, body, expires, created],
            )
            .map_err(|err| db_err(&err))?;
        tx.commit().map_err(|err| db_err(&err))?;
        let row = self
            .conn
            .query_row(
                "SELECT id, agent_name, brief_key, body, expires_at, created_at
                 FROM archon_briefings
                 WHERE agent_name = ?1 AND brief_key = ?2",
                params![agent_name, brief_key],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, Option<i64>>(4)?,
                        r.get::<_, i64>(5)?,
                    ))
                },
            )
            .map_err(|err| db_err(&err))?;
        Ok(AgentBriefing {
            id: row.0,
            agent_name: row.1,
            brief_key: row.2,
            body: row.3,
            expires_at: row.4.map(|v| to_u64(v, "expires_at")).transpose()?,
            created_at: to_u64(row.5, "created_at")?,
        })
    }

    /// Removes one briefing by key for `agent_name`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn clear_briefing(&self, agent_name: &str, brief_key: &str) -> Result<bool> {
        let deleted = self
            .conn
            .execute(
                "DELETE FROM archon_briefings WHERE agent_name = ?1 AND brief_key = ?2",
                params![agent_name, brief_key],
            )
            .map_err(|err| db_err(&err))?;
        Ok(deleted > 0)
    }

    /// Lists active (unexpired at `now_epoch_secs`) briefings for `agent_name`, ordered by key.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn list_active_briefings(&self, agent_name: &str, now_epoch_secs: u64) -> Result<Vec<AgentBriefing>> {
        let now = to_i64(now_epoch_secs, "now_epoch_secs")?;
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, agent_name, brief_key, body, expires_at, created_at
                 FROM archon_briefings
                 WHERE agent_name = ?1 AND (expires_at IS NULL OR expires_at > ?2)
                 ORDER BY brief_key ASC",
            )
            .map_err(|err| db_err(&err))?;
        let rows = stmt
            .query_map(params![agent_name, now], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            })
            .map_err(|err| db_err(&err))?;
        let mut briefings = Vec::new();
        for row in rows {
            let (id, agent, key, body, expires, created) = row.map_err(|err| db_err(&err))?;
            briefings.push(AgentBriefing {
                id,
                agent_name: agent,
                brief_key: key,
                body,
                expires_at: expires.map(|v| to_u64(v, "expires_at")).transpose()?,
                created_at: to_u64(created, "created_at")?,
            });
        }
        Ok(briefings)
    }

    /// Appends one entry to `archon_action_ledger`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn record_action(&self, entry: &NewActionEntry<'_>) -> Result<ActionLedgerEntry> {
        let tx = write_transaction(&self.conn)?;
        let recorded = insert_action(&tx, entry)?;
        tx.commit().map_err(|err| db_err(&err))?;
        Ok(recorded)
    }

    /// Lists recent action ledger entries for `agent_name`, newest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn list_recent_actions(&self, agent_name: &str, limit: usize) -> Result<Vec<ActionLedgerEntry>> {
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, agent_name, batch_id, action_kind, target_ref, status, detail_json, created_at
                 FROM archon_action_ledger
                 WHERE agent_name = ?1
                 ORDER BY created_at DESC, rowid DESC
                 LIMIT ?2",
            )
            .map_err(|err| db_err(&err))?;
        let rows = stmt
            .query_map(params![agent_name, limit_i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, i64>(7)?,
                ))
            })
            .map_err(|err| db_err(&err))?;
        let mut entries = Vec::new();
        for row in rows {
            let (id, agent, batch_id, action_kind, target_ref, status_raw, detail_json, created) =
                row.map_err(|err| db_err(&err))?;
            entries.push(ActionLedgerEntry {
                id,
                agent_name: agent,
                batch_id,
                action_kind,
                target_ref,
                status: ActionStatus::parse(&status_raw)?,
                detail_json,
                created_at: to_u64(created, "created_at")?,
            });
        }
        Ok(entries)
    }

    /// Maximum pending self-scheduled alarms permitted per persistent agent.
    pub const MAX_PENDING_ALARMS_PER_AGENT: usize = 32;

    /// The `created_by` of an alarm that the daemon schedules. No archon can have this name.
    pub const DAEMON: &str = "daemon";

    /// Schedules a one-shot alarm for `agent_name` to fire at `fire_at` with `reason`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `reason` is empty or the agent already holds
    /// [`Self::MAX_PENDING_ALARMS_PER_AGENT`] pending alarms, or [`Error::Database`] on SQLite failure. Alarms created by
    /// [`Self::DAEMON`] neither count nor are refused.
    pub fn schedule_alarm(
        &self,
        agent_name: &str,
        fire_at: u64,
        reason: &str,
        created_by: &str,
        now_epoch_secs: u64,
    ) -> Result<AgentAlarm> {
        let trimmed_reason = reason.trim();
        if trimmed_reason.is_empty() {
            return Err(Error::Validation("alarm `reason` must not be empty".to_owned()));
        }
        let tx = write_transaction(&self.conn)?;
        let pending_count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM archon_alarms
                 WHERE agent_name = ?1 AND status = 'pending' AND created_by <> ?2",
                params![agent_name, Self::DAEMON],
                |r| r.get(0),
            )
            .map_err(|err| db_err(&err))?;
        let pending_usize = usize::try_from(pending_count).unwrap_or(usize::MAX);
        if created_by != Self::DAEMON && pending_usize >= Self::MAX_PENDING_ALARMS_PER_AGENT {
            return Err(Error::Validation(format!(
                "persistent agent `{agent_name}` already has {} pending alarms (limit {})",
                pending_usize,
                Self::MAX_PENDING_ALARMS_PER_AGENT
            )));
        }
        let id = next_prefixed_id(&tx, "archon_alarms", "alm")?;
        let fire_i64 = to_i64(fire_at, "fire_at")?;
        let now_i64 = to_i64(now_epoch_secs, "created_at")?;
        self.conn
            .execute(
                "INSERT INTO archon_alarms (id, agent_name, fire_at, reason, created_by, status, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6)",
                params![id, agent_name, fire_i64, trimmed_reason, created_by, now_i64],
            )
            .map_err(|err| db_err(&err))?;
        tx.commit().map_err(|err| db_err(&err))?;
        Ok(AgentAlarm {
            id,
            agent_name: agent_name.to_owned(),
            fire_at,
            reason: trimmed_reason.to_owned(),
            created_by: created_by.to_owned(),
            status: AlarmStatus::Pending,
            created_at: now_epoch_secs,
        })
    }

    /// Cancels a pending alarm `alarm_id` owned by `agent_name`, returning whether a row changed.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn cancel_alarm(&self, agent_name: &str, alarm_id: &str) -> Result<bool> {
        let changed = self
            .conn
            .execute(
                "UPDATE archon_alarms
                 SET status = 'cancelled'
                 WHERE id = ?1 AND agent_name = ?2 AND status = 'pending'",
                params![alarm_id, agent_name],
            )
            .map_err(|err| db_err(&err))?;
        Ok(changed > 0)
    }

    /// Marks `alarm_ids` as `fired` once their wake batch starts, returning the number of rows updated.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn mark_alarms_fired(&self, alarm_ids: &[String]) -> Result<usize> {
        let mut updated = 0_usize;
        for id in alarm_ids {
            let changed = self
                .conn
                .execute("UPDATE archon_alarms SET status = 'fired' WHERE id = ?1 AND status = 'pending'", params![id])
                .map_err(|err| db_err(&err))?;
            updated = updated.saturating_add(changed);
        }
        Ok(updated)
    }

    /// Reads pending rows from `archon_alarms` for `agent_name`, ordered soonest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn list_pending_alarms(&self, agent_name: &str) -> Result<Vec<AgentAlarm>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, agent_name, fire_at, reason, created_by, status, created_at
                 FROM archon_alarms
                 WHERE agent_name = ?1 AND status = 'pending'
                 ORDER BY fire_at ASC, rowid ASC",
            )
            .map_err(|err| db_err(&err))?;
        let rows = stmt
            .query_map(params![agent_name], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, i64>(6)?,
                ))
            })
            .map_err(|err| db_err(&err))?;
        let mut alarms = Vec::new();
        for row in rows {
            let (id, agent, fire_at, reason, created_by, status_raw, created_at) = row.map_err(|err| db_err(&err))?;
            alarms.push(AgentAlarm {
                id,
                agent_name: agent,
                fire_at: to_u64(fire_at, "fire_at")?,
                reason,
                created_by,
                status: AlarmStatus::parse(&status_raw)?,
                created_at: to_u64(created_at, "created_at")?,
            });
        }
        Ok(alarms)
    }
}

/// Appends `entry` as [`SwarmStore::record_action`] does, inside `tx`.
pub(crate) fn insert_action(tx: &Transaction<'_>, entry: &NewActionEntry<'_>) -> Result<ActionLedgerEntry> {
    let id = next_prefixed_id(tx, "archon_action_ledger", "act")?;
    let created = to_i64(entry.created_at, "created_at")?;
    let detail = if entry.detail_json.trim().is_empty() { "{}" } else { entry.detail_json };
    tx.execute(
        "INSERT INTO archon_action_ledger (id, agent_name, batch_id, action_kind, target_ref, status, detail_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            id,
            entry.agent_name,
            entry.batch_id,
            entry.action_kind,
            entry.target_ref,
            entry.status.as_str(),
            detail,
            created
        ],
    )
    .map_err(|err| db_err(&err))?;
    Ok(ActionLedgerEntry {
        id,
        agent_name: entry.agent_name.to_owned(),
        batch_id: entry.batch_id.map(str::to_owned),
        action_kind: entry.action_kind.to_owned(),
        target_ref: entry.target_ref.to_owned(),
        status: entry.status,
        detail_json: detail.to_owned(),
        created_at: entry.created_at,
    })
}
