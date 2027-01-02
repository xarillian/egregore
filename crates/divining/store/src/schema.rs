//! SQLite WAL schema initialization for `divining` tables inside `egregore.db`.

use egregore_contracts::error::{Error, Result};
use egregore_divining_domain::RankWeights;
use rusqlite::{Connection, params};

use crate::migrate::table_has_column;
use crate::threads::OPERATOR_MENTIONS;
use crate::{DbResult, write_transaction};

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

CREATE INDEX IF NOT EXISTS idx_messages_thread ON messages(thread_id);

CREATE TABLE IF NOT EXISTS attachments (
    id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL REFERENCES threads(id),
    message_id TEXT REFERENCES messages(id),
    kind TEXT NOT NULL CHECK(kind IN ('file_request', 'spec_draft', 'poll', 'note')),
    payload_json TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_attachments_thread ON attachments(thread_id);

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
    rationale TEXT NOT NULL DEFAULT '',
    based_on_seq INTEGER NOT NULL DEFAULT 0,
    activated_at INTEGER NOT NULL,
    learned_at INTEGER NOT NULL DEFAULT 0
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_rank_weights_single_active
    ON rank_weights(active) WHERE active = 1;

CREATE TABLE IF NOT EXISTS reactions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    target_kind TEXT NOT NULL CHECK(target_kind IN ('thread', 'message')),
    thread_id TEXT REFERENCES threads(id),
    message_id TEXT REFERENCES messages(id),
    actor_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('upvote', 'downvote', 'pin', 'bookmark', 'dismiss')),
    created_at INTEGER NOT NULL,
    CHECK(
        (target_kind = 'thread' AND thread_id IS NOT NULL AND message_id IS NULL)
        OR (target_kind = 'message' AND message_id IS NOT NULL AND thread_id IS NULL)
    )
);

CREATE TABLE IF NOT EXISTS reminders (
    thread_id TEXT PRIMARY KEY NOT NULL REFERENCES threads(id),
    -- In seconds since the epoch. A reminder without it ends on a change.
    due_at INTEGER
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

CREATE TABLE IF NOT EXISTS questions (
    id TEXT PRIMARY KEY,
    at INTEGER NOT NULL,
    agent TEXT NOT NULL,
    repo TEXT NOT NULL,
    issue TEXT NOT NULL,
    question TEXT NOT NULL,
    why TEXT NOT NULL,
    thread_id TEXT REFERENCES threads(id),
    answer TEXT,
    answered_by TEXT,
    answered_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_questions_issue ON questions(repo, issue);

CREATE TABLE IF NOT EXISTS held_answers (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    thread_id TEXT NOT NULL REFERENCES threads(id),
    attachment_id TEXT REFERENCES attachments(id),
    action_json TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('waiting', 'applied', 'not_applied')),
    reaction_id INTEGER REFERENCES reactions(id) ON DELETE SET NULL,
    reason TEXT NOT NULL DEFAULT '',
    undo_until_ms INTEGER NOT NULL,
    undo_ms INTEGER NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS one_waiting_answer_per_attachment
    ON held_answers(attachment_id) WHERE state = 'waiting';

CREATE TABLE IF NOT EXISTS work_reactions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    work TEXT NOT NULL,
    revision TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('pin', 'dismiss')),
    undo_until_ms INTEGER NOT NULL,
    undo_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_work_reactions_work ON work_reactions(work);

CREATE VIEW IF NOT EXISTS open_approvals AS
SELECT t.id AS thread_id, t.created_at AS at, t.author_id AS agent, t.title AS title, a.payload_json AS files
FROM attachments a
JOIN threads t ON t.id = a.thread_id
LEFT JOIN attachment_verdicts v ON v.attachment_id = a.id
WHERE a.kind = 'file_request' AND v.attachment_id IS NULL AND t.status = 'open';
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
    let tx = write_transaction(conn)?;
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

/// Adds the verdict columns to `specs`, where the review of a revision now ends. Earlier releases recorded a review only
/// on the spec's board thread, and a review of any kind let the hand-over go ahead, so it approves the latest revision
/// of its episode. They also posted every spec to the board, and those threads close here, because a revision with an
/// open thread waits for the operator. The `divining` version 6 row marks it done.
fn move_spec_verdicts(conn: &Connection) -> Result<()> {
    let tx = write_transaction(conn)?;
    if !table_has_column(&tx, "specs", "verdict")? {
        tx.execute_batch(
            "ALTER TABLE specs ADD COLUMN verdict TEXT CHECK(verdict IN ('approved', 'denied'));
             ALTER TABLE specs ADD COLUMN verdict_by TEXT;
             ALTER TABLE specs ADD COLUMN verdict_reason TEXT;
             ALTER TABLE specs ADD COLUMN verdict_at INTEGER;
             UPDATE specs SET verdict = 'approved', verdict_by = v.actor_id, verdict_reason = v.note,
                 verdict_at = v.resolved_at
             FROM attachments a JOIN attachment_verdicts v ON v.attachment_id = a.id
             WHERE a.kind = 'spec_draft'
                 AND json_extract(a.payload_json, '$.repo') = specs.repo
                 AND json_extract(a.payload_json, '$.issue') = specs.issue
                 AND json_extract(a.payload_json, '$.episode') = specs.episode
                 AND specs.revision = (SELECT MAX(s.revision) FROM specs s WHERE s.repo = specs.repo
                     AND s.issue = specs.issue AND s.episode = specs.episode);
             UPDATE threads SET status = 'archived' WHERE status = 'open'
                 AND id IN (SELECT thread_id FROM attachments WHERE kind = 'spec_draft');
             INSERT OR IGNORE INTO schema_migrations (component, version, applied_at) VALUES ('divining', 6, 0);",
        )
        .db()?;
    }
    tx.commit().db()
}

/// Adds what a learning pass records to `rank_weights`, copies over what each approved proposal recorded, and drops
/// `weight_proposals`, which an older binary creates again. The events behind a rejected proposal count as used, so no
/// pass applies what the operator refused. `source_proposal_id` stays in an upgraded database, because a daemon still
/// running that binary selects it until it restarts. The `divining` version 7 row marks it done.
fn drop_weight_proposals(conn: &Connection) -> Result<()> {
    let tx = write_transaction(conn)?;
    if !table_has_column(&tx, "rank_weights", "based_on_seq")? {
        tx.execute_batch(
            "ALTER TABLE rank_weights ADD COLUMN rationale TEXT NOT NULL DEFAULT '';
             ALTER TABLE rank_weights ADD COLUMN based_on_seq INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE rank_weights ADD COLUMN learned_at INTEGER NOT NULL DEFAULT 0;
             UPDATE rank_weights SET rationale = p.rationale, based_on_seq = p.based_on_seq, learned_at = activated_at
             FROM weight_proposals p WHERE p.id = rank_weights.source_proposal_id;
             UPDATE rank_weights SET based_on_seq = MAX(based_on_seq,
                 (SELECT COALESCE(MAX(based_on_seq), 0) FROM weight_proposals WHERE status = 'rejected'))
             WHERE active = 1;",
        )
        .db()?;
    }
    tx.execute_batch(
        "DROP TABLE IF EXISTS weight_proposals;
         INSERT OR IGNORE INTO schema_migrations (component, version, applied_at) VALUES ('divining', 7, 0);",
    )
    .db()?;
    tx.commit().db()
}

/// Adds `threads.blocks_work`, and turns each `snooze` reaction into a reminder that ends on a change. A thread
/// with activity since its snooze returns to the feed instead, because it has changed already. The statements run each
/// time the database opens, because a daemon that still runs an older binary can write a snooze until it restarts. The
/// `divining` version 9 row marks the first run.
fn replace_snoozes(conn: &Connection) -> Result<()> {
    let tx = write_transaction(conn)?;
    if !table_has_column(&tx, "threads", "blocks_work")? {
        // It stays NULL until a pass of the daemon records which threads block work.
        tx.execute_batch("ALTER TABLE threads ADD COLUMN blocks_work INTEGER;").db()?;
    }
    // Delete the held snoozes, because `HeldAction` no longer decodes them.
    tx.execute_batch(
        "INSERT OR IGNORE INTO reminders (thread_id, due_at)
         SELECT t.id, NULL FROM reactions r JOIN threads t ON t.id = r.thread_id
         WHERE r.target_kind = 'thread' AND r.kind = 'snooze' AND t.status = 'open'
         GROUP BY t.id HAVING t.last_activity_at <= MAX(r.created_at);
         DELETE FROM held_answers WHERE json_extract(action_json, '$.reaction') = 'snooze';
         DELETE FROM reactions WHERE kind = 'snooze';
         INSERT OR IGNORE INTO schema_migrations (component, version, applied_at) VALUES ('divining', 9, 0);",
    )
    .db()?;
    tx.commit().db()
}

/// Places the cursor of [`OPERATOR_MENTIONS`] after every event the database holds, so that no agent hears a reply from
/// before the upgrade. The `divining` version 10 row marks it done.
fn start_mentions_after_old_replies(conn: &Connection) -> Result<()> {
    let tx = write_transaction(conn)?;
    let started = tx
        .execute(
            "INSERT OR IGNORE INTO schema_migrations (component, version, applied_at) VALUES ('divining', 10, 0)",
            [],
        )
        .db()?;
    if started > 0 {
        tx.execute(
            "INSERT OR REPLACE INTO subscription_checkpoints (consumer, last_verdict_seq, updated_at)
             SELECT ?1, COALESCE(MAX(seq), 0), 0 FROM thread_events",
            params![OPERATOR_MENTIONS],
        )
        .db()?;
    }
    tx.commit().db()
}

/// Adds `threads.parent_kind`, which says what `parent_ref` names. The references of older threads keep `NULL`, because
/// the author and the attachments of a thread only suggest whether one names an issue or a pull request. The `divining`
/// version 11 row marks it done.
fn add_parent_kind(conn: &Connection) -> Result<()> {
    let tx = write_transaction(conn)?;
    if !table_has_column(&tx, "threads", "parent_kind")? {
        tx.execute_batch(
            "ALTER TABLE threads ADD COLUMN parent_kind TEXT CHECK(parent_kind IN ('issue', 'pull_request'));",
        )
        .db()?;
    }
    tx.execute(
        "INSERT OR IGNORE INTO schema_migrations (component, version, applied_at) VALUES ('divining', 11, 0)",
        [],
    )
    .db()?;
    tx.commit().db()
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
    move_spec_verdicts(conn)?;
    drop_weight_proposals(conn)?;
    // `SCHEMA_SQL` creates the tables that these versions added: `held_answers` in 8 and `work_reactions` in 12.
    conn.execute(
        "INSERT OR IGNORE INTO schema_migrations (component, version, applied_at)
         VALUES ('divining', 8, 0), ('divining', 12, 0)",
        [],
    )
    .db()?;
    replace_snoozes(conn)?;
    start_mentions_after_old_replies(conn)?;
    add_parent_kind(conn)?;
    crate::search::init_search_index(conn)?;
    let active_count: i64 =
        conn.query_row("SELECT COUNT(*) FROM rank_weights WHERE active = 1", [], |r| r.get(0)).db()?;
    if active_count == 0 {
        let weights_json = serde_json::to_string(&RankWeights::default())
            .map_err(|err| Error::Database(format!("failed to serialize default rank weights: {err}")))?;
        conn.execute(
            "INSERT INTO rank_weights (weights_json, active, activated_at) VALUES (?1, 1, 0)",
            params![weights_json],
        )
        .db()?;
    }
    Ok(())
}
