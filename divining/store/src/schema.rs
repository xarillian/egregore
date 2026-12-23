//! SQLite WAL schema initialization for `divining` tables inside `egregore.db`.

use egregore_contracts::error::{Error, Result};
use egregore_divining_domain::RankWeights;
use rusqlite::{Connection, params};

use crate::DbResult;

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

CREATE TABLE IF NOT EXISTS specs (
    id TEXT PRIMARY KEY,
    repo TEXT NOT NULL,
    issue TEXT NOT NULL,
    episode INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    commit_sha TEXT NOT NULL DEFAULT '',
    author_id TEXT NOT NULL,
    body TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE(repo, issue, episode, revision)
);

CREATE INDEX IF NOT EXISTS idx_specs_lookup ON specs(repo, issue, episode, revision DESC);

CREATE TABLE IF NOT EXISTS boards (
    id TEXT PRIMARY KEY,
    slug TEXT NOT NULL UNIQUE,
    project_scope TEXT NOT NULL DEFAULT '',
    description TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS threads (
    id TEXT PRIMARY KEY,
    board_id TEXT NOT NULL REFERENCES boards(id),
    author_id TEXT NOT NULL,
    author_role TEXT NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'open' CHECK(status IN ('open', 'resolved', 'archived')),
    urgency TEXT NOT NULL DEFAULT 'normal' CHECK(urgency IN ('normal', 'blocking', 'urgent')),
    parent_ref TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    last_activity_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS messages (
    id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL REFERENCES threads(id),
    parent_message_id TEXT REFERENCES messages(id),
    author_id TEXT NOT NULL,
    author_role TEXT NOT NULL,
    body TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS attachments (
    id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL REFERENCES threads(id),
    message_id TEXT REFERENCES messages(id),
    kind TEXT NOT NULL CHECK(kind IN ('file_request', 'spec_draft', 'poll', 'note')),
    payload_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS thread_events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    thread_id TEXT NOT NULL REFERENCES threads(id),
    event_kind TEXT NOT NULL CHECK(event_kind IN ('thread_posted', 'reply_posted', 'attachment_resolved')),
    message_id TEXT REFERENCES messages(id),
    attachment_id TEXT REFERENCES attachments(id),
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS attachment_verdicts (
    attachment_id TEXT PRIMARY KEY REFERENCES attachments(id),
    seq INTEGER UNIQUE NOT NULL,
    actor_id TEXT NOT NULL,
    actor_role TEXT NOT NULL,
    verdict TEXT NOT NULL CHECK(verdict IN ('approve', 'refuse', 'revise', 'choice', 'ack')),
    choice TEXT,
    note TEXT NOT NULL DEFAULT '',
    message_id TEXT REFERENCES messages(id),
    resolved_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS rank_weights (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    weights_json TEXT NOT NULL,
    active INTEGER NOT NULL CHECK(active IN (0, 1)),
    source_proposal_id TEXT,
    activated_at INTEGER NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_rank_weights_single_active
    ON rank_weights(active) WHERE active = 1;

CREATE TABLE IF NOT EXISTS weight_proposals (
    id TEXT PRIMARY KEY,
    proposer_id TEXT NOT NULL,
    weights_json TEXT NOT NULL,
    rationale TEXT NOT NULL DEFAULT '',
    based_on_seq INTEGER NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending' CHECK(status IN ('pending', 'approved', 'rejected')),
    created_at INTEGER NOT NULL,
    resolved_at INTEGER
);

CREATE TABLE IF NOT EXISTS reactions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    target_kind TEXT NOT NULL CHECK(target_kind IN ('thread', 'message')),
    thread_id TEXT REFERENCES threads(id),
    message_id TEXT REFERENCES messages(id),
    actor_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('upvote', 'downvote', 'pin', 'bookmark', 'dismiss', 'snooze')),
    created_at INTEGER NOT NULL,
    CHECK(
        (target_kind = 'thread' AND thread_id IS NOT NULL AND message_id IS NULL)
        OR (target_kind = 'message' AND message_id IS NOT NULL AND thread_id IS NULL)
    )
);

CREATE TABLE IF NOT EXISTS bridge_cursors (
    bridge TEXT NOT NULL,
    external_channel_id TEXT NOT NULL,
    cursor TEXT NOT NULL,
    PRIMARY KEY (bridge, external_channel_id)
);

CREATE TABLE IF NOT EXISTS operator_reads (
    thread_id TEXT PRIMARY KEY REFERENCES threads(id),
    read_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS attention_log (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    high_frequency INTEGER NOT NULL CHECK(high_frequency IN (0, 1)),
    thread_id TEXT,
    board_id TEXT,
    dwell_ms INTEGER NOT NULL DEFAULT 0,
    metadata_json TEXT NOT NULL DEFAULT '{}',
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS subscription_checkpoints (
    consumer TEXT PRIMARY KEY,
    last_verdict_seq INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS thread_tags (
    thread_id TEXT NOT NULL REFERENCES threads(id),
    tag TEXT NOT NULL,
    set_by TEXT NOT NULL CHECK(set_by IN ('author', 'board')),
    PRIMARY KEY (thread_id, tag)
);

-- File requests posted before tags existed wait on the operator too.
INSERT OR IGNORE INTO thread_tags (thread_id, tag, set_by)
SELECT DISTINCT thread_id, 'approval', 'board' FROM attachments WHERE kind = 'file_request';
";

/// Renames the role the person running egregore held, `maintainer`, to `operator` in rows written before the rename.
/// The `divining` version 2 row marks it done.
fn rename_maintainer_role(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "BEGIN IMMEDIATE;
         UPDATE threads SET author_role = 'operator' WHERE author_role = 'maintainer';
         UPDATE messages SET author_role = 'operator' WHERE author_role = 'maintainer';
         UPDATE attachment_verdicts SET actor_role = 'operator' WHERE actor_role = 'maintainer';
         INSERT OR IGNORE INTO schema_migrations (component, version, applied_at) VALUES ('divining', 2, 0);
         COMMIT;",
    )
    .db()
}

/// Rebuilds `thread_events` in a database created before `thread_posted` events, because `SQLite` cannot alter a
/// `CHECK` constraint. Seqs carry over, and the `AUTOINCREMENT` counter stays where it was.
fn allow_thread_posted_events(conn: &Connection) -> Result<()> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate).db()?;
    let table_sql: String = tx
        .query_row("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'thread_events'", [], |r| r.get(0))
        .db()?;
    if !table_sql.contains("'thread_posted'") {
        tx.execute_batch(
            "CREATE TABLE thread_events_rebuilt (
                 seq INTEGER PRIMARY KEY AUTOINCREMENT,
                 thread_id TEXT NOT NULL REFERENCES threads(id),
                 event_kind TEXT NOT NULL CHECK(event_kind IN ('thread_posted', 'reply_posted', 'attachment_resolved')),
                 message_id TEXT REFERENCES messages(id),
                 attachment_id TEXT REFERENCES attachments(id),
                 created_at INTEGER NOT NULL
             );
             INSERT INTO thread_events_rebuilt SELECT seq, thread_id, event_kind, message_id, attachment_id, created_at
                 FROM thread_events;
             UPDATE sqlite_sequence SET seq = (SELECT seq FROM sqlite_sequence WHERE name = 'thread_events')
                 WHERE name = 'thread_events_rebuilt'
                 AND EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'thread_events');
             DROP TABLE thread_events;
             ALTER TABLE thread_events_rebuilt RENAME TO thread_events;
             INSERT OR IGNORE INTO schema_migrations (component, version, applied_at) VALUES ('divining', 3, 0);",
        )
        .db()?;
    }
    tx.commit().db()
}

/// Drops `external_links`, which only the removed Discord bridge used. The `divining` version 4 row marks it done.
fn drop_external_links(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "BEGIN IMMEDIATE;
         DROP TABLE IF EXISTS external_links;
         INSERT OR IGNORE INTO schema_migrations (component, version, applied_at) VALUES ('divining', 4, 0);
         COMMIT;",
    )
    .db()
}

/// Drops `attention_checkpoints`, which only the `oneironautics` copy of the attention log used. The `divining` version 5
/// row marks it done.
fn drop_attention_checkpoints(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "BEGIN IMMEDIATE;
         DROP TABLE IF EXISTS attention_checkpoints;
         INSERT OR IGNORE INTO schema_migrations (component, version, applied_at) VALUES ('divining', 5, 0);
         COMMIT;",
    )
    .db()
}

/// Initializes the `divining` schema inside `egregore.db` and seeds default active `rank_weights` when empty.
pub(crate) fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA_SQL).db()?;
    conn.execute(
        "INSERT OR IGNORE INTO schema_migrations (component, version, applied_at) VALUES ('divining', 1, 0)",
        [],
    )
    .db()?;
    rename_maintainer_role(conn)?;
    allow_thread_posted_events(conn)?;
    drop_external_links(conn)?;
    drop_attention_checkpoints(conn)?;
    crate::search::init_search_index(conn)?;
    let active_count: i64 =
        conn.query_row("SELECT COUNT(*) FROM rank_weights WHERE active = 1", [], |r| r.get(0)).db()?;
    if active_count == 0 {
        let weights_json = serde_json::to_string(&RankWeights::default())
            .map_err(|err| Error::Database(format!("failed to serialize default rank weights: {err}")))?;
        conn.execute(
            "INSERT INTO rank_weights (weights_json, active, source_proposal_id, activated_at) VALUES (?1, 1, NULL, 0)",
            params![weights_json],
        )
        .db()?;
    }
    Ok(())
}
