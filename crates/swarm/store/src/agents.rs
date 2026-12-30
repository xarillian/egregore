//! CRUD operations for the `archons` table.

use egregore_contracts::Result;
use egregore_swarm_core::{AgentLifecycle, ArchonRecord, ArchonState};
use rusqlite::{OptionalExtension as _, Row, params};

use crate::{SwarmStore, db_err, to_i64, to_u32, to_u64};

/// Parameters recorded when a persistent agent finishes a turn cleanly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnCompletionUpdate {
    pub state: ArchonState,
    pub last_context_tokens: u64,
    pub turn_ended_at: u64,
    pub idle_until: Option<u64>,
}

/// Active harness session binding for a persistent agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionBinding {
    pub terminal_address: Option<String>,
    pub session_id: Option<String>,
    pub harness: Option<String>,
    pub model: Option<String>,
    pub updated_at: u64,
}

impl SwarmStore {
    /// Ensures a row exists for `name` with `lifecycle`, updating `lifecycle` and `updated_at` if already present. A
    /// retired agent returns with its session, handoff note, and history.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure.
    pub fn ensure_agent(&self, name: &str, lifecycle: AgentLifecycle, updated_at: u64) -> Result<ArchonRecord> {
        let now = to_i64(updated_at, "updated_at")?;
        self.conn
            .execute(
                "INSERT INTO archons (name, lifecycle, state, updated_at)
                 VALUES (?1, ?2, 'sleeping', ?3)
                 ON CONFLICT(name) DO UPDATE SET lifecycle = excluded.lifecycle, updated_at = excluded.updated_at,
                                                 retired_at = NULL",
                params![name, lifecycle.as_str(), now],
            )
            .map_err(|err| db_err(&err))?;
        self.get_agent(name)?
            .ok_or_else(|| egregore_contracts::Error::Database(format!("persistent agent `{name}` disappeared")))
    }

    /// Retires `name`, which left the config: it leaves [`Self::list_agents`] and loses its schedule cursor, so it starts
    /// a new interval when it returns. The row keeps everything else.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure.
    pub fn retire_archon(&self, name: &str, now_epoch_secs: u64) -> Result<()> {
        let now = to_i64(now_epoch_secs, "retired_at")?;
        let tx = self.conn.unchecked_transaction().map_err(|err| db_err(&err))?;
        tx.execute("UPDATE archons SET retired_at = ?2, updated_at = ?2 WHERE name = ?1", params![name, now])
            .map_err(|err| db_err(&err))?;
        tx.execute("DELETE FROM archon_schedules WHERE agent_name = ?1", params![name]).map_err(|err| db_err(&err))?;
        tx.commit().map_err(|err| db_err(&err))
    }

    /// Reads one persistent agent row by name, retired or not.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure or invalid stored values.
    pub fn get_agent(&self, name: &str) -> Result<Option<ArchonRecord>> {
        let row = self
            .conn
            .query_row(
                "SELECT name, lifecycle, state, terminal_address, active_session_id, session_harness,
                        session_model, last_context_tokens, handoff_note, handoff_session_id,
                        last_wake_at, last_turn_ended_at, idle_until,
                        consecutive_failures, refused_wakes_today, refused_day_utc, updated_at,
                        retired_at
                 FROM archons
                 WHERE name = ?1",
                params![name],
                read_agent_row,
            )
            .optional()
            .map_err(|err| db_err(&err))?;
        row.map(decode_agent_row).transpose()
    }

    /// Lists the persistent agent rows that are not retired, ordered by name.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure.
    pub fn list_agents(&self) -> Result<Vec<ArchonRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT name, lifecycle, state, terminal_address, active_session_id, session_harness,
                        session_model, last_context_tokens, handoff_note, handoff_session_id,
                        last_wake_at, last_turn_ended_at, idle_until,
                        consecutive_failures, refused_wakes_today, refused_day_utc, updated_at,
                        retired_at
                 FROM archons
                 WHERE retired_at IS NULL
                 ORDER BY name ASC",
            )
            .map_err(|err| db_err(&err))?;
        let rows = stmt.query_map([], read_agent_row).map_err(|err| db_err(&err))?;
        let mut agents = Vec::new();
        for row in rows {
            agents.push(decode_agent_row(row.map_err(|err| db_err(&err))?)?);
        }
        Ok(agents)
    }

    /// Updates a persistent agent's state and optional `last_wake_at` timestamp.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure.
    pub fn set_agent_state(&self, name: &str, state: ArchonState, wake_at: Option<u64>, updated_at: u64) -> Result<()> {
        let updated = to_i64(updated_at, "updated_at")?;
        let wake = wake_at.map(|ts| to_i64(ts, "last_wake_at")).transpose()?;
        self.conn
            .execute(
                "UPDATE archons
                 SET state = ?2,
                     last_wake_at = COALESCE(?3, last_wake_at),
                     updated_at = ?4
                 WHERE name = ?1",
                params![name, state.as_str(), wake, updated],
            )
            .map_err(|err| db_err(&err))?;
        Ok(())
    }

    /// Updates a persistent agent's active session and terminal metadata.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure.
    pub fn update_session(&self, name: &str, binding: &SessionBinding) -> Result<()> {
        let updated = to_i64(binding.updated_at, "updated_at")?;
        self.conn
            .execute(
                "UPDATE archons
                 SET terminal_address = ?2,
                     active_session_id = ?3,
                     session_harness = ?4,
                     session_model = ?5,
                     updated_at = ?6
                 WHERE name = ?1",
                params![
                    name,
                    binding.terminal_address.as_deref(),
                    binding.session_id.as_deref(),
                    binding.harness.as_deref(),
                    binding.model.as_deref(),
                    updated
                ],
            )
            .map_err(|err| db_err(&err))?;
        Ok(())
    }

    /// Records a clean turn completion, resetting `consecutive_failures` to 0.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure.
    pub fn record_turn_completion(&self, name: &str, update: &TurnCompletionUpdate) -> Result<()> {
        let tokens = to_i64(update.last_context_tokens, "last_context_tokens")?;
        let ended = to_i64(update.turn_ended_at, "last_turn_ended_at")?;
        let idle = update.idle_until.map(|ts| to_i64(ts, "idle_until")).transpose()?;
        self.conn
            .execute(
                "UPDATE archons
                 SET state = ?2,
                     last_context_tokens = ?3,
                     last_turn_ended_at = ?4,
                     idle_until = ?5,
                     consecutive_failures = 0,
                     updated_at = ?4
                 WHERE name = ?1",
                params![name, update.state.as_str(), tokens, ended, idle],
            )
            .map_err(|err| db_err(&err))?;
        Ok(())
    }

    /// Increments `consecutive_failures` and moves the agent into [`ArchonState::Error`].
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure.
    pub fn record_agent_failure(&self, name: &str, updated_at: u64) -> Result<u32> {
        let updated = to_i64(updated_at, "updated_at")?;
        self.conn
            .execute(
                "UPDATE archons
                 SET state = 'error',
                     consecutive_failures = consecutive_failures + 1,
                     updated_at = ?2
                 WHERE name = ?1",
                params![name, updated],
            )
            .map_err(|err| db_err(&err))?;
        let failures: i64 = self
            .conn
            .query_row("SELECT consecutive_failures FROM archons WHERE name = ?1", params![name], |r| r.get(0))
            .map_err(|err| db_err(&err))?;
        to_u32(failures, "consecutive_failures")
    }

    /// Increments `refused_wakes_today`, resetting the counter when `day_utc` advances.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure.
    pub fn record_refused_wake(&self, name: &str, day_utc: &str, updated_at: u64) -> Result<u32> {
        let updated = to_i64(updated_at, "updated_at")?;
        self.conn
            .execute(
                "UPDATE archons
                 SET refused_wakes_today = CASE WHEN refused_day_utc = ?2 THEN refused_wakes_today + 1 ELSE 1 END,
                     refused_day_utc = ?2,
                     updated_at = ?3
                 WHERE name = ?1",
                params![name, day_utc, updated],
            )
            .map_err(|err| db_err(&err))?;
        let count: i64 = self
            .conn
            .query_row("SELECT refused_wakes_today FROM archons WHERE name = ?1", params![name], |r| r.get(0))
            .map_err(|err| db_err(&err))?;
        to_u32(count, "refused_wakes_today")
    }

    /// Saves the latest shift handoff note and the session ID that produced it.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure.
    pub fn save_handoff_note(&self, name: &str, note: &str, session_id: Option<&str>, updated_at: u64) -> Result<()> {
        let updated = to_i64(updated_at, "updated_at")?;
        self.conn
            .execute(
                "UPDATE archons
                 SET handoff_note = ?2,
                     handoff_session_id = ?3,
                     updated_at = ?4
                 WHERE name = ?1",
                params![name, note, session_id, updated],
            )
            .map_err(|err| db_err(&err))?;
        Ok(())
    }

    /// Recovers turns interrupted by a daemon crash or restart: closes `running` batches as `failed`,
    /// releases `in_flight` mailbox items back to `pending` at `now_epoch_secs`, and returns
    /// `working`/`starting`/`warm_idle`/`attached` agents to `sleeping`.
    ///
    /// Returns the number of agent rows reset to `sleeping`.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure.
    pub fn recover_interrupted_turns(&self, now_epoch_secs: u64) -> Result<usize> {
        let now = to_i64(now_epoch_secs, "now_epoch_secs")?;
        self.conn
            .execute(
                "UPDATE archon_wake_batches
                 SET outcome = 'failed',
                     finished_at = ?1,
                     error_text = COALESCE(error_text, 'daemon restarted while turn was in progress')
                 WHERE outcome = 'running'",
                params![now],
            )
            .map_err(|err| db_err(&err))?;
        self.conn
            .execute(
                "UPDATE archon_mailbox
                 SET status = 'pending',
                     batch_id = NULL,
                     next_eligible_at = ?1
                 WHERE status = 'in_flight'",
                params![now],
            )
            .map_err(|err| db_err(&err))?;
        let reset = self
            .conn
            .execute(
                "UPDATE archons
                 SET state = 'sleeping',
                     idle_until = NULL,
                     updated_at = ?1
                 WHERE state IN ('working', 'starting', 'warm_idle', 'attached')",
                params![now],
            )
            .map_err(|err| db_err(&err))?;
        Ok(reset)
    }

    /// Clears `active_session_id` for `name` so the next wake starts a fresh harness session.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on SQLite failure.
    pub fn clear_active_session(&self, name: &str, updated_at: u64) -> Result<()> {
        let updated = to_i64(updated_at, "updated_at")?;
        self.conn
            .execute(
                "UPDATE archons
                 SET active_session_id = NULL,
                     last_context_tokens = 0,
                     updated_at = ?2
                 WHERE name = ?1",
                params![name, updated],
            )
            .map_err(|err| db_err(&err))?;
        Ok(())
    }
}

type RawAgentRow = (
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    i64,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    i64,
    i64,
    Option<String>,
    i64,
    Option<i64>,
);

fn read_agent_row(r: &Row<'_>) -> rusqlite::Result<RawAgentRow> {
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
    ))
}

fn decode_agent_row(row: RawAgentRow) -> Result<ArchonRecord> {
    Ok(ArchonRecord {
        name: row.0,
        lifecycle: AgentLifecycle::parse(&row.1)?,
        state: ArchonState::parse(&row.2)?,
        terminal_address: row.3,
        active_session_id: row.4,
        session_harness: row.5,
        session_model: row.6,
        last_context_tokens: to_u64(row.7, "last_context_tokens")?,
        handoff_note: row.8,
        handoff_session_id: row.9,
        last_wake_at: row.10.map(|v| to_u64(v, "last_wake_at")).transpose()?,
        last_turn_ended_at: row.11.map(|v| to_u64(v, "last_turn_ended_at")).transpose()?,
        idle_until: row.12.map(|v| to_u64(v, "idle_until")).transpose()?,
        consecutive_failures: to_u32(row.13, "consecutive_failures")?,
        refused_wakes_today: to_u32(row.14, "refused_wakes_today")?,
        refused_day_utc: row.15,
        updated_at: to_u64(row.16, "updated_at")?,
        retired_at: row.17.map(|v| to_u64(v, "retired_at")).transpose()?,
    })
}
