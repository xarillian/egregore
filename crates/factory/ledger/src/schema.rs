use rusqlite::Connection;

use egregore_factory_rules::error::Result;

use super::{DbResult as _, write_transaction};

/// Pure-RAM tables retired from SQLite in ledger schema v2.
pub(crate) const RETIRED_RAM_TABLES: &[&str] = &[
    "agent_activity",
    "observed_prs",
    "observed_watch",
    "mirror_cursors",
    "held_messages",
    "harness_state",
    "model_cooldowns",
];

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


CREATE TABLE IF NOT EXISTS triage_verdicts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    repo TEXT NOT NULL,
    target_number INTEGER NOT NULL,
    head_sha TEXT,
    verdict TEXT NOT NULL,
    reasons_json TEXT NOT NULL,
    classifiers_json TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    sent_back_by TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
);

CREATE INDEX IF NOT EXISTS triage_verdicts_head ON triage_verdicts (repo, kind, target_number, head_sha);

CREATE TABLE IF NOT EXISTS overrides (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    head_sha TEXT NOT NULL,
    method TEXT NOT NULL,
    classifiers_json TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    UNIQUE(repo, pr_number, head_sha, method)
);

CREATE TABLE IF NOT EXISTS ci_failures (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    head_sha TEXT NOT NULL,
    workflow_name TEXT NOT NULL,
    failed_at TEXT NOT NULL,
    repair_attempts INTEGER NOT NULL DEFAULT 0,
    UNIQUE(repo, pr_number, head_sha)
);

CREATE TABLE IF NOT EXISTS verdict_handovers (
    repo TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    head_sha TEXT NOT NULL,
    state TEXT NOT NULL,
    description TEXT NOT NULL,
    creator TEXT,
    source TEXT NOT NULL DEFAULT 'forge',
    handed_over_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    PRIMARY KEY (repo, pr_number, head_sha)
);

CREATE TABLE IF NOT EXISTS snags (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    fingerprint TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL,
    repo TEXT NOT NULL,
    model TEXT NOT NULL,
    summary TEXT NOT NULL,
    hypothesis TEXT,
    occurrences INTEGER NOT NULL DEFAULT 1,
    github_issue_number INTEGER,
    reporter TEXT,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
);

CREATE TABLE IF NOT EXISTS daemon_actions (
    kind TEXT NOT NULL,
    subject TEXT NOT NULL,
    event TEXT NOT NULL,
    applied_at INTEGER NOT NULL,
    PRIMARY KEY (kind, subject, event)
);

CREATE TABLE IF NOT EXISTS fingerprints (
    repo TEXT NOT NULL,
    tracker_kind TEXT NOT NULL,
    issue TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    minted_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    PRIMARY KEY (repo, tracker_kind, issue)
);

CREATE TABLE IF NOT EXISTS pull_request_fingerprints (
    repo TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    fingerprint TEXT NOT NULL,
    minted_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    PRIMARY KEY (repo, pr_number)
);

CREATE TABLE IF NOT EXISTS archon_worktrees (
    repo TEXT NOT NULL,
    branch TEXT NOT NULL,
    archon TEXT NOT NULL,
    path TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    PRIMARY KEY (repo, branch)
);

CREATE TABLE IF NOT EXISTS resolutions (
    repo TEXT NOT NULL,
    issue TEXT NOT NULL,
    episode INTEGER NOT NULL,
    branch TEXT NOT NULL,
    resolved_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    PRIMARY KEY (repo, issue, episode)
);

CREATE TABLE IF NOT EXISTS branch_updates (
    repo TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    old_head_sha TEXT NOT NULL,
    default_tip_sha TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    was_approved INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (repo, pr_number, old_head_sha)
);

CREATE TABLE IF NOT EXISTS stacked_pull_requests (
    repo TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    base_ref TEXT NOT NULL,
    recorded_at INTEGER NOT NULL,
    PRIMARY KEY (repo, pr_number, base_ref)
);

CREATE TABLE IF NOT EXISTS issue_stages (
    repo TEXT NOT NULL,
    tracker_kind TEXT NOT NULL,
    issue TEXT NOT NULL,
    stage TEXT NOT NULL,
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    PRIMARY KEY (repo, tracker_kind, issue)
);

CREATE TABLE IF NOT EXISTS issue_choices (
    repo TEXT NOT NULL,
    tracker_kind TEXT NOT NULL,
    issue TEXT NOT NULL,
    choice_json TEXT NOT NULL,
    PRIMARY KEY (repo, tracker_kind, issue)
);

CREATE TABLE IF NOT EXISTS issue_changes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo TEXT NOT NULL,
    tracker_kind TEXT NOT NULL,
    issue TEXT NOT NULL,
    action_json TEXT NOT NULL,
    before_json TEXT NOT NULL,
    undo_until_ms INTEGER NOT NULL,
    undo_ms INTEGER NOT NULL,
    state TEXT NOT NULL,
    UNIQUE (repo, tracker_kind, issue)
);

CREATE TABLE IF NOT EXISTS pull_request_changes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    head_sha TEXT NOT NULL,
    tracker_kind TEXT,
    issue TEXT,
    action_json TEXT NOT NULL,
    undo_until_ms INTEGER NOT NULL,
    undo_ms INTEGER NOT NULL,
    applied_at INTEGER,
    state_json TEXT NOT NULL,
    UNIQUE (repo, pr_number)
);

CREATE TABLE IF NOT EXISTS daemon_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    polling INTEGER NOT NULL DEFAULT 1,
    stopped INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS stop_requests (
    terminal TEXT PRIMARY KEY,
    agent TEXT NOT NULL,
    asked_at INTEGER NOT NULL,
    resumed_at INTEGER
);
";

/// State tables added in ledger schema v3, the step and usage limit tables added in v5, the issues added in v8, the
/// reviews of changes added in v13, and the models of runs added in v14. Times are UTC text such as `2026-12-22T20:00:00Z`, so they sort and read as written.
const STATE_SQL: &str = r"
CREATE TABLE IF NOT EXISTS runs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo TEXT NOT NULL,
    issue TEXT,
    pull_request INTEGER,
    stage TEXT,
    agent TEXT,
    terminal TEXT,
    harness TEXT NOT NULL,
    model TEXT,
    effort TEXT,
    worktree TEXT NOT NULL,
    branch TEXT,
    state TEXT,
    state_since TEXT,
    status_message TEXT,
    started_at TEXT NOT NULL,
    ended_at TEXT,
    outcome TEXT,
    fingerprint TEXT,
    session_id TEXT,
    transcript TEXT
);

CREATE TABLE IF NOT EXISTS run_models (
    run INTEGER NOT NULL REFERENCES runs(id),
    model TEXT NOT NULL,
    PRIMARY KEY (run, model)
);

CREATE TABLE IF NOT EXISTS stalls (
    run INTEGER PRIMARY KEY REFERENCES runs(id),
    at TEXT NOT NULL,
    reason TEXT NOT NULL,
    next_step TEXT NOT NULL,
    report TEXT NOT NULL,
    last_message TEXT,
    head_sha TEXT,
    resume_timeouts INTEGER NOT NULL DEFAULT 0,
    resume_failure TEXT,
    thread TEXT,
    outcome TEXT,
    ended_at TEXT
);

CREATE TABLE IF NOT EXISTS pull_requests (
    repo TEXT NOT NULL,
    number INTEGER NOT NULL,
    issue INTEGER,
    head_sha TEXT NOT NULL,
    ci TEXT NOT NULL,
    review TEXT,
    state TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    title TEXT,
    url TEXT,
    merged_at TEXT,
    opened_at TEXT,
    PRIMARY KEY (repo, number)
);

CREATE TABLE IF NOT EXISTS issues (
    repo TEXT NOT NULL,
    issue TEXT NOT NULL,
    title TEXT NOT NULL,
    state TEXT NOT NULL,
    opened_at TEXT NOT NULL,
    closed_at TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (repo, issue)
);

CREATE TABLE IF NOT EXISTS issue_sources (
    repo TEXT PRIMARY KEY,
    source TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS waits (
    repo TEXT NOT NULL,
    work TEXT NOT NULL,
    condition TEXT NOT NULL,
    reason TEXT NOT NULL,
    waits_on TEXT NOT NULL,
    until TEXT,
    since TEXT NOT NULL,
    PRIMARY KEY (repo, work, condition)
);

CREATE TABLE IF NOT EXISTS faults (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo TEXT,
    call TEXT NOT NULL,
    error TEXT NOT NULL,
    first_seen TEXT NOT NULL,
    last_seen TEXT NOT NULL,
    count INTEGER NOT NULL DEFAULT 1,
    cleared_at TEXT
);

CREATE TABLE IF NOT EXISTS changes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    at TEXT NOT NULL,
    repo TEXT,
    subject TEXT NOT NULL,
    field TEXT NOT NULL,
    old TEXT,
    new TEXT,
    reason TEXT
);

CREATE INDEX IF NOT EXISTS changes_subject ON changes (repo, subject);

CREATE TABLE IF NOT EXISTS change_reads (
    reader TEXT PRIMARY KEY,
    last_id INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS issue_steps (
    repo TEXT NOT NULL,
    issue TEXT NOT NULL,
    step TEXT NOT NULL,
    waits_on TEXT,
    since TEXT NOT NULL,
    PRIMARY KEY (repo, issue)
);

CREATE TABLE IF NOT EXISTS step_changes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    at TEXT NOT NULL,
    repo TEXT NOT NULL,
    issue TEXT NOT NULL,
    old TEXT,
    new TEXT NOT NULL,
    waited_on TEXT
);

CREATE INDEX IF NOT EXISTS step_changes_issue ON step_changes (repo, issue);

CREATE TABLE IF NOT EXISTS usage_limits (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    at TEXT NOT NULL,
    harness TEXT NOT NULL,
    resets_at TEXT,
    UNIQUE (harness, resets_at)
);

CREATE TABLE IF NOT EXISTS change_reviews (
    repo TEXT NOT NULL,
    issue TEXT NOT NULL,
    episode INTEGER NOT NULL,
    number INTEGER NOT NULL,
    branch TEXT NOT NULL,
    commit_sha TEXT NOT NULL,
    author_harness TEXT NOT NULL,
    author_model TEXT,
    reviewer_harness TEXT,
    reviewer_model TEXT,
    terminal TEXT,
    state TEXT NOT NULL,
    failed_starts INTEGER NOT NULL DEFAULT 0,
    question_thread TEXT,
    question_case TEXT,
    answered_case TEXT,
    requested_at TEXT NOT NULL,
    started_at TEXT,
    ended_at TEXT,
    delivered_at TEXT,
    closed_at TEXT,
    PRIMARY KEY (repo, issue, episode, number)
);
CREATE INDEX IF NOT EXISTS change_reviews_unfinished ON change_reviews (repo, issue, episode)
    WHERE delivered_at IS NULL OR closed_at IS NULL;

CREATE TABLE IF NOT EXISTS review_findings (
    repo TEXT NOT NULL,
    issue TEXT NOT NULL,
    episode INTEGER NOT NULL,
    review INTEGER NOT NULL,
    number INTEGER NOT NULL,
    title TEXT NOT NULL,
    text TEXT NOT NULL,
    answer TEXT,
    reason TEXT,
    PRIMARY KEY (repo, issue, episode, review, number),
    FOREIGN KEY (repo, issue, episode, review) REFERENCES change_reviews (repo, issue, episode, number)
);
";

/// Copies the runs of earlier releases, which never recorded how a run ended. Releases before v2 stored
/// `started_at` as epoch seconds.
const COPY_LEGACY_RUNS_SQL: &str = r"
INSERT INTO runs (id, repo, issue, harness, model, effort, worktree, branch, started_at, ended_at, outcome)
SELECT id, repo, '#' || issue_number, harness, model, effort, worktree, branch,
       CASE WHEN started_at LIKE '%-%' THEN started_at
            ELSE strftime('%Y-%m-%dT%H:%M:%SZ', started_at, 'unixepoch') END,
       COALESCE(ended_at, strftime('%Y-%m-%dT%H:%M:%SZ', 'now')), COALESCE(outcome, 'unknown')
FROM legacy_runs;
DROP TABLE legacy_runs;
";

/// Runs the durable factory schema, adds columns introduced in earlier releases, applies v2 cleanup dropping
/// pure-RAM tables moved into daemon memory, and adds the state tables.
pub(crate) fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA_SQL).db()?;
    conn.execute(
        "INSERT OR IGNORE INTO schema_migrations (component, version, applied_at) VALUES ('ledger', 1, 0)",
        [],
    )
    .db()?;
    ensure_column(conn, "verdict_handovers", "creator", "TEXT")?;
    ensure_column(conn, "verdict_handovers", "source", "TEXT NOT NULL DEFAULT 'forge'")?;
    ensure_column(conn, "triage_verdicts", "description", "TEXT NOT NULL DEFAULT ''")?;
    ensure_column(conn, "triage_verdicts", "sent_back_by", "TEXT")?;
    ensure_column(conn, "branch_updates", "was_approved", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column(conn, "daemon_state", "stopped", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column(conn, "daemon_actions", "detail", "TEXT")?;
    ensure_column(conn, "snags", "reporter", "TEXT")?;
    drop_retired_ram_tables(conn)?;
    conn.execute(
        "INSERT OR IGNORE INTO schema_migrations (component, version, applied_at) VALUES ('ledger', 2, 0)",
        [],
    )
    .db()?;
    add_state_tables(conn)
}

/// Creates the state tables in one transaction, rebuilding a `runs` table that requires an issue number and, since v4,
/// a `waits` table that names no condition.
fn add_state_tables(conn: &Connection) -> Result<()> {
    let tx = write_transaction(conn)?;
    let has_legacy_runs = has_column(&tx, "runs", "issue_number")?;
    if has_legacy_runs {
        tx.execute_batch("ALTER TABLE runs RENAME TO legacy_runs;").db()?;
    }
    // Drop the old rows, which the next pass writes again.
    if !has_column(&tx, "waits", "condition")? {
        tx.execute_batch("DROP TABLE IF EXISTS waits;").db()?;
    }
    tx.execute_batch(STATE_SQL).db()?;
    for column in ["title", "url", "merged_at", "opened_at"] {
        ensure_column(&tx, "pull_requests", column, "TEXT")?;
    }
    for column in ["fingerprint", "session_id", "transcript"] {
        ensure_column(&tx, "runs", column, "TEXT")?;
    }
    ensure_column(&tx, "stalls", "resume_timeouts", "INTEGER NOT NULL DEFAULT 0")?;
    if has_legacy_runs {
        tx.execute_batch(COPY_LEGACY_RUNS_SQL).db()?;
    }
    tx.execute(
        "INSERT OR IGNORE INTO schema_migrations (component, version, applied_at)
         VALUES ('ledger', 3, 0), ('ledger', 4, 0), ('ledger', 5, 0), ('ledger', 6, 0), ('ledger', 7, 0),
                 ('ledger', 8, 0), ('ledger', 9, 0), ('ledger', 10, 0), ('ledger', 11, 0), ('ledger', 12, 0),
                 ('ledger', 13, 0), ('ledger', 14, 0)",
        [],
    )
    .db()?;
    tx.commit().db()
}

fn drop_retired_ram_tables(conn: &Connection) -> Result<()> {
    for table in RETIRED_RAM_TABLES {
        conn.execute(&format!("DROP TABLE IF EXISTS {table}"), []).db()?;
    }
    Ok(())
}

fn ensure_column(conn: &Connection, table: &str, column: &str, definition: &str) -> Result<()> {
    if !has_column(conn, table, column)? {
        conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"), []).db()?;
    }
    Ok(())
}

fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)", [table, column], |row| {
        row.get(0)
    })
    .db()
}
