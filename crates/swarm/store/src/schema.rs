//! SQLite WAL schema initialization for `swarm` tables inside `egregore.db`.

use egregore_contracts::{Error, Result};
use rusqlite::Connection;

use crate::{db_err, write_transaction};

const SCHEMA_SQL: &str = r"
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA busy_timeout = 5000;
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS schema_migrations (
    component TEXT NOT NULL,
    version INTEGER NOT NULL,
    applied_at INTEGER NOT NULL,
    PRIMARY KEY (component, version)
);

CREATE TABLE IF NOT EXISTS archons (
    name                  TEXT PRIMARY KEY,
    lifecycle             TEXT NOT NULL CHECK (lifecycle IN ('resident', 'on_demand')),
    state                 TEXT NOT NULL CHECK (state IN ('sleeping', 'starting', 'working', 'error')),
    terminal_address      TEXT,
    active_session_id     TEXT,
    session_harness       TEXT,
    session_model         TEXT,
    last_context_tokens   INTEGER NOT NULL DEFAULT 0,
    last_wake_at          INTEGER,
    last_turn_ended_at    INTEGER,
    consecutive_failures  INTEGER NOT NULL DEFAULT 0,
    refused_wakes_today   INTEGER NOT NULL DEFAULT 0,
    refused_day_utc       TEXT,
    updated_at            INTEGER NOT NULL,
    retired_at            INTEGER
);

CREATE TABLE IF NOT EXISTS archon_mailbox (
    id                    TEXT PRIMARY KEY,
    agent_name            TEXT NOT NULL,
    source                TEXT NOT NULL,
    dedupe_key            TEXT NOT NULL,
    priority              TEXT NOT NULL CHECK (priority IN ('waking', 'passive')),
    peer_id               TEXT,
    peer_role             TEXT,
    thread_id             TEXT,
    reply_channel         TEXT,
    title                 TEXT NOT NULL DEFAULT '',
    body                  TEXT NOT NULL,
    payload_json          TEXT NOT NULL DEFAULT '{}',
    arrived_at            INTEGER NOT NULL,
    next_eligible_at      INTEGER NOT NULL,
    batch_id              TEXT,
    status                TEXT NOT NULL CHECK (status IN ('pending', 'in_flight', 'answered', 'dismissed', 'expired')),
    close_reason          TEXT,
    closed_at             INTEGER,
    reoffer_count         INTEGER NOT NULL DEFAULT 0,
    UNIQUE (agent_name, source, dedupe_key)
);

CREATE INDEX IF NOT EXISTS idx_archon_mailbox_pending
    ON archon_mailbox (agent_name, status, priority, next_eligible_at, arrived_at);

CREATE TABLE IF NOT EXISTS archon_wake_batches (
    batch_id              TEXT PRIMARY KEY,
    agent_name            TEXT NOT NULL,
    trigger_kind          TEXT NOT NULL CHECK (trigger_kind IN ('mailbox', 'schedule', 'alarm', 'manual', 'retry', 'reoffer')),
    wake_source           TEXT NOT NULL DEFAULT 'exempt' CHECK (wake_source IN ('other_agent', 'exempt')),
    fired_at              INTEGER NOT NULL,
    finished_at           INTEGER,
    outcome               TEXT NOT NULL CHECK (outcome IN ('running', 'completed', 'failed', 'rate_limited', 'silent')),
    attempt               INTEGER NOT NULL DEFAULT 1,
    answered_count        INTEGER NOT NULL DEFAULT 0,
    dismissed_count       INTEGER NOT NULL DEFAULT 0,
    untouched_count       INTEGER NOT NULL DEFAULT 0,
    input_tokens          INTEGER NOT NULL DEFAULT 0,
    cache_read_tokens     INTEGER NOT NULL DEFAULT 0,
    output_tokens         INTEGER NOT NULL DEFAULT 0,
    cost_microusd         INTEGER NOT NULL DEFAULT 0,
    error_text            TEXT
);

CREATE INDEX IF NOT EXISTS idx_archon_wake_batches_agent_fired
    ON archon_wake_batches (agent_name, fired_at DESC);

CREATE TABLE IF NOT EXISTS archon_schedules (
    agent_name            TEXT PRIMARY KEY,
    launched_at           INTEGER NOT NULL,
    last_fired_at         INTEGER,
    last_boundary         INTEGER NOT NULL DEFAULT 0,
    next_due_at           INTEGER
);

CREATE TABLE IF NOT EXISTS archon_alarms (
    id                    TEXT PRIMARY KEY,
    agent_name            TEXT NOT NULL,
    fire_at               INTEGER NOT NULL,
    reason                TEXT NOT NULL,
    created_by            TEXT NOT NULL,
    status                TEXT NOT NULL CHECK (status IN ('pending', 'fired', 'cancelled')),
    created_at            INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_archon_alarms_due
    ON archon_alarms (status, fire_at);

CREATE TABLE IF NOT EXISTS archon_pacing (
    agent_name            TEXT NOT NULL,
    peer_id               TEXT NOT NULL,
    thread_id             TEXT NOT NULL,
    consecutive_replies   INTEGER NOT NULL DEFAULT 0,
    last_reply_at         INTEGER NOT NULL,
    next_wake_at          INTEGER NOT NULL,
    PRIMARY KEY (agent_name, peer_id, thread_id)
);

CREATE TABLE IF NOT EXISTS archon_muted_peers (
    agent_name            TEXT NOT NULL,
    peer_id               TEXT NOT NULL,
    reason                TEXT NOT NULL DEFAULT '',
    created_at            INTEGER NOT NULL,
    PRIMARY KEY (agent_name, peer_id)
);

CREATE TABLE IF NOT EXISTS archon_briefings (
    id                    TEXT PRIMARY KEY,
    agent_name            TEXT NOT NULL,
    brief_key             TEXT NOT NULL,
    body                  TEXT NOT NULL,
    expires_at            INTEGER,
    created_at            INTEGER NOT NULL,
    UNIQUE (agent_name, brief_key)
);

CREATE TABLE IF NOT EXISTS archon_action_ledger (
    id                    TEXT PRIMARY KEY,
    agent_name            TEXT NOT NULL,
    batch_id              TEXT,
    action_kind           TEXT NOT NULL,
    target_ref            TEXT NOT NULL,
    status                TEXT NOT NULL CHECK (status IN ('recorded', 'verified', 'failed')),
    detail_json           TEXT NOT NULL DEFAULT '{}',
    created_at            INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_archon_action_ledger_agent_time
    ON archon_action_ledger (agent_name, created_at DESC);
";

/// Initializes the `swarm` v4 schema inside `egregore.db`.
pub(crate) fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA_SQL).map_err(|err| Error::Database(err.to_string()))?;
    ensure_column(
        conn,
        "archon_wake_batches",
        "wake_source",
        "TEXT NOT NULL DEFAULT 'exempt' CHECK (wake_source IN ('other_agent', 'exempt'))",
    )?;
    ensure_column(conn, "archons", "retired_at", "INTEGER")?;
    ensure_column(conn, "archon_wake_batches", "start_turns", "INTEGER")?;
    ensure_column(conn, "archon_wake_batches", "start_cost_microusd", "INTEGER")?;
    conn.execute(
        "INSERT OR IGNORE INTO schema_migrations (component, version, applied_at)
         VALUES ('swarm', 1, 0), ('swarm', 2, 0)",
        [],
    )
    .map_err(|err| Error::Database(err.to_string()))?;
    forget_sessions_of_old_homes(conn)?;
    forget_daemon_owned_sessions(conn)
}

/// Clears each archon's stored session once, in version 3. Before it, a session could live in a temporary or host
/// home, which the sandbox every archon now runs in does not have.
fn forget_sessions_of_old_homes(conn: &Connection) -> Result<()> {
    migrate_once(conn, 3, |tx| {
        tx.execute("UPDATE archons SET active_session_id = NULL", []).map(drop).map_err(|err| db_err(&err))
    })
}

/// Moves archons once, in version 4, from the sessions that the daemon ran to Herdr terminals: it puts each one that the
/// daemon kept warm or attached to rest, and drops the handoff note, which compaction replaces.
fn forget_daemon_owned_sessions(conn: &Connection) -> Result<()> {
    migrate_once(conn, 4, |tx| {
        tx.execute("UPDATE archons SET state = 'sleeping' WHERE state IN ('warm_idle', 'attached')", [])
            .map_err(|err| db_err(&err))?;
        for column in ["handoff_note", "handoff_session_id", "idle_until"] {
            if has_column(tx, "archons", column)? {
                tx.execute(&format!("ALTER TABLE archons DROP COLUMN {column}"), []).map_err(|err| db_err(&err))?;
            }
        }
        Ok(())
    })
}

/// Runs `migrate` and records `version` in one transaction, unless the database has that version already.
fn migrate_once(conn: &Connection, version: u32, migrate: impl FnOnce(&Connection) -> Result<()>) -> Result<()> {
    let tx = write_transaction(conn)?;
    let recorded = tx
        .execute(
            "INSERT OR IGNORE INTO schema_migrations (component, version, applied_at) VALUES ('swarm', ?1, 0)",
            [version],
        )
        .map_err(|err| db_err(&err))?;
    if recorded > 0 {
        migrate(&tx)?;
    }
    tx.commit().map_err(|err| db_err(&err))
}

fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)", [table, column], |row| {
        row.get(0)
    })
    .map_err(|err| db_err(&err))
}

fn ensure_column(conn: &Connection, table: &str, column: &str, definition: &str) -> Result<()> {
    if !has_column(conn, table, column)? {
        conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"), [])
            .map_err(|err| Error::Database(err.to_string()))?;
    }
    Ok(())
}
