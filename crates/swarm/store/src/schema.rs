//! SQLite WAL schema initialization for `swarm` tables inside `egregore.db`.

use egregore_contracts::{Error, Result};
use rusqlite::Connection;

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

CREATE TABLE IF NOT EXISTS persistent_agents (
    name                  TEXT PRIMARY KEY,
    lifecycle             TEXT NOT NULL CHECK (lifecycle IN ('resident', 'on_demand')),
    state                 TEXT NOT NULL CHECK (state IN ('sleeping', 'starting', 'working', 'warm_idle', 'attached', 'error')),
    terminal_address      TEXT,
    active_session_id     TEXT,
    session_harness       TEXT,
    session_model         TEXT,
    last_context_tokens   INTEGER NOT NULL DEFAULT 0,
    handoff_note          TEXT,
    handoff_session_id    TEXT,
    last_wake_at          INTEGER,
    last_turn_ended_at    INTEGER,
    idle_until            INTEGER,
    consecutive_failures  INTEGER NOT NULL DEFAULT 0,
    refused_wakes_today   INTEGER NOT NULL DEFAULT 0,
    refused_day_utc       TEXT,
    updated_at            INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS agent_mailbox (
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
    status                TEXT NOT NULL CHECK (status IN ('pending', 'in_flight', 'answered', 'declined', 'abstained', 'expired')),
    close_reason          TEXT,
    closed_at             INTEGER,
    reoffer_count         INTEGER NOT NULL DEFAULT 0,
    UNIQUE (agent_name, source, dedupe_key)
);

CREATE INDEX IF NOT EXISTS idx_agent_mailbox_pending
    ON agent_mailbox (agent_name, status, priority, next_eligible_at, arrived_at);

CREATE TABLE IF NOT EXISTS agent_wake_batches (
    batch_id              TEXT PRIMARY KEY,
    agent_name            TEXT NOT NULL,
    trigger_kind          TEXT NOT NULL CHECK (trigger_kind IN ('mailbox', 'schedule', 'alarm', 'manual', 'retry', 'reoffer')),
    fired_at              INTEGER NOT NULL,
    finished_at           INTEGER,
    outcome               TEXT NOT NULL CHECK (outcome IN ('running', 'completed', 'failed', 'rate_limited', 'silent')),
    attempt               INTEGER NOT NULL DEFAULT 1,
    answered_count        INTEGER NOT NULL DEFAULT 0,
    declined_count        INTEGER NOT NULL DEFAULT 0,
    abstained_count       INTEGER NOT NULL DEFAULT 0,
    untouched_count       INTEGER NOT NULL DEFAULT 0,
    input_tokens          INTEGER NOT NULL DEFAULT 0,
    cache_read_tokens     INTEGER NOT NULL DEFAULT 0,
    output_tokens         INTEGER NOT NULL DEFAULT 0,
    cost_microusd         INTEGER NOT NULL DEFAULT 0,
    error_text            TEXT
);

CREATE INDEX IF NOT EXISTS idx_agent_wake_batches_agent_fired
    ON agent_wake_batches (agent_name, fired_at DESC);

CREATE TABLE IF NOT EXISTS agent_schedules (
    agent_name            TEXT PRIMARY KEY,
    launched_at           INTEGER NOT NULL,
    last_fired_at         INTEGER,
    last_boundary         INTEGER NOT NULL DEFAULT 0,
    next_due_at           INTEGER
);

CREATE TABLE IF NOT EXISTS agent_alarms (
    id                    TEXT PRIMARY KEY,
    agent_name            TEXT NOT NULL,
    fire_at               INTEGER NOT NULL,
    reason                TEXT NOT NULL,
    created_by            TEXT NOT NULL,
    status                TEXT NOT NULL CHECK (status IN ('pending', 'fired', 'cancelled')),
    created_at            INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_agent_alarms_due
    ON agent_alarms (status, fire_at);

CREATE TABLE IF NOT EXISTS agent_pacing (
    agent_name            TEXT NOT NULL,
    peer_id               TEXT NOT NULL,
    thread_id             TEXT NOT NULL,
    consecutive_replies   INTEGER NOT NULL DEFAULT 0,
    last_reply_at         INTEGER NOT NULL,
    next_wake_at          INTEGER NOT NULL,
    PRIMARY KEY (agent_name, peer_id, thread_id)
);

CREATE TABLE IF NOT EXISTS agent_quiet_list (
    agent_name            TEXT NOT NULL,
    peer_id               TEXT NOT NULL,
    reason                TEXT NOT NULL DEFAULT '',
    created_at            INTEGER NOT NULL,
    PRIMARY KEY (agent_name, peer_id)
);

CREATE TABLE IF NOT EXISTS agent_briefings (
    id                    TEXT PRIMARY KEY,
    agent_name            TEXT NOT NULL,
    brief_key             TEXT NOT NULL,
    body                  TEXT NOT NULL,
    expires_at            INTEGER,
    created_at            INTEGER NOT NULL,
    UNIQUE (agent_name, brief_key)
);

CREATE TABLE IF NOT EXISTS agent_action_ledger (
    id                    TEXT PRIMARY KEY,
    agent_name            TEXT NOT NULL,
    batch_id              TEXT,
    action_kind           TEXT NOT NULL,
    target_ref            TEXT NOT NULL,
    status                TEXT NOT NULL CHECK (status IN ('recorded', 'verified', 'failed')),
    detail_json           TEXT NOT NULL DEFAULT '{}',
    created_at            INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_agent_action_ledger_agent_time
    ON agent_action_ledger (agent_name, created_at DESC);
";

/// Initializes the `swarm` v1 schema inside `egregore.db`.
pub(crate) fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA_SQL).map_err(|err| Error::Database(err.to_string()))?;
    conn.execute("INSERT OR IGNORE INTO schema_migrations (component, version, applied_at) VALUES ('swarm', 1, 0)", [])
        .map_err(|err| Error::Database(err.to_string()))?;
    Ok(())
}
