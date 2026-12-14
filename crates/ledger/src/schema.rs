use rusqlite::Connection;

use egregore_domain::error::{Error, Result};

const SCHEMA_SQL: &str = r"
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS runs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo TEXT NOT NULL,
    issue_number INTEGER NOT NULL,
    harness TEXT NOT NULL,
    model TEXT NOT NULL,
    effort TEXT NOT NULL,
    worktree TEXT NOT NULL,
    branch TEXT NOT NULL,
    started_at TEXT NOT NULL,
    ended_at TEXT,
    outcome TEXT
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
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
);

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
    handed_over_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    PRIMARY KEY (repo, pr_number, head_sha)
);

CREATE TABLE IF NOT EXISTS harness_state (
    harness TEXT PRIMARY KEY,
    active_slots INTEGER NOT NULL DEFAULT 0,
    cooldown_until TEXT,
    last_error TEXT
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
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
);

CREATE TABLE IF NOT EXISTS digests (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    sent_at TEXT NOT NULL,
    cursor_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS daemon_actions (
    kind TEXT NOT NULL,
    subject TEXT NOT NULL,
    event TEXT NOT NULL,
    applied_at INTEGER NOT NULL,
    PRIMARY KEY (kind, subject, event)
);

CREATE TABLE IF NOT EXISTS spec_submissions (
    repo TEXT NOT NULL,
    issue TEXT NOT NULL,
    episode INTEGER NOT NULL,
    commit_sha TEXT NOT NULL,
    submitted_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    PRIMARY KEY (repo, issue, episode)
);

CREATE TABLE IF NOT EXISTS agent_activity (
    terminal TEXT PRIMARY KEY,
    state TEXT NOT NULL,
    status_message TEXT,
    foreground TEXT,
    since INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS fingerprints (
    repo TEXT NOT NULL,
    tracker_kind TEXT NOT NULL,
    issue TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    minted_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    PRIMARY KEY (repo, tracker_kind, issue)
);

CREATE TABLE IF NOT EXISTS resolutions (
    repo TEXT NOT NULL,
    issue TEXT NOT NULL,
    episode INTEGER NOT NULL,
    branch TEXT NOT NULL,
    resolved_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    PRIMARY KEY (repo, issue, episode)
);

CREATE TABLE IF NOT EXISTS mirror_cursors (
    repo TEXT PRIMARY KEY,
    comments_cursor INTEGER,
    closed_prs_cursor INTEGER
);

CREATE TABLE IF NOT EXISTS observed_prs (
    repo TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    head_sha TEXT NOT NULL,
    head_ref TEXT NOT NULL,
    base_ref TEXT NOT NULL,
    ci_key TEXT NOT NULL,
    review_triage_state TEXT,
    review_triage_description TEXT,
    review_triage_creator TEXT,
    PRIMARY KEY (repo, pr_number)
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

CREATE TABLE IF NOT EXISTS observed_watch (
    repo TEXT PRIMARY KEY,
    issue_labels TEXT NOT NULL,
    pr_labels TEXT NOT NULL,
    agent_states TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS stacked_pull_requests (
    repo TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    base_ref TEXT NOT NULL,
    recorded_at INTEGER NOT NULL,
    PRIMARY KEY (repo, pr_number, base_ref)
);

CREATE TABLE IF NOT EXISTS held_messages (
    repo TEXT NOT NULL,
    terminal TEXT NOT NULL,
    about TEXT NOT NULL,
    reason TEXT NOT NULL,
    held_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS decisions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo TEXT NOT NULL,
    tracker_kind TEXT NOT NULL,
    issue TEXT NOT NULL,
    terminal TEXT NOT NULL,
    question TEXT NOT NULL,
    options_json TEXT NOT NULL,
    recommendation TEXT NOT NULL,
    context TEXT NOT NULL,
    asked_at INTEGER NOT NULL,
    answer TEXT,
    answered_at INTEGER,
    delivery TEXT
);

CREATE TABLE IF NOT EXISTS model_cooldowns (
    harness TEXT NOT NULL,
    model TEXT NOT NULL,
    cooldown_until INTEGER NOT NULL,
    last_error TEXT NOT NULL,
    PRIMARY KEY (harness, model)
);

CREATE TABLE IF NOT EXISTS spec_reviews (
    repo TEXT NOT NULL,
    issue TEXT NOT NULL,
    episode INTEGER NOT NULL,
    outcome TEXT NOT NULL,
    reviewed_at INTEGER NOT NULL,
    PRIMARY KEY (repo, issue, episode)
);

CREATE TABLE IF NOT EXISTS decision_notifications (
    decision_id INTEGER NOT NULL,
    channel TEXT NOT NULL,
    external_channel_id TEXT NOT NULL,
    external_message_id TEXT NOT NULL,
    PRIMARY KEY (decision_id, channel)
);

CREATE TABLE IF NOT EXISTS notification_cursors (
    channel TEXT NOT NULL,
    external_channel_id TEXT NOT NULL,
    cursor TEXT NOT NULL,
    PRIMARY KEY (channel, external_channel_id)
);

CREATE TABLE IF NOT EXISTS issue_stages (
    repo TEXT NOT NULL,
    tracker_kind TEXT NOT NULL,
    issue TEXT NOT NULL,
    stage TEXT NOT NULL,
    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%SZ', 'now')),
    PRIMARY KEY (repo, tracker_kind, issue)
);

CREATE TABLE IF NOT EXISTS daemon_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    polling INTEGER NOT NULL DEFAULT 1,
    updated_at INTEGER NOT NULL
);
";

/// Runs the baseline schema and idempotently adds columns introduced in newer releases.
pub(crate) fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA_SQL).map_err(|err| Error::Database(err.to_string()))?;
    ensure_column(conn, "verdict_handovers", "creator", "TEXT")?;
    ensure_column(conn, "observed_prs", "review_triage_creator", "TEXT")?;
    ensure_column(conn, "branch_updates", "was_approved", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column(conn, "decisions", "why", "TEXT NOT NULL DEFAULT ''")?;
    ensure_column(conn, "decisions", "files_json", "TEXT NOT NULL DEFAULT '[]'")?;
    ensure_column(conn, "decisions", "forge", "TEXT")?;
    ensure_column(conn, "decisions", "repo_web_url", "TEXT")?;
    ensure_column(conn, "decisions", "issue_url", "TEXT")?;
    ensure_column(conn, "decisions", "issue_title", "TEXT")?;
    Ok(())
}

fn ensure_column(conn: &Connection, table: &str, column: &str, definition: &str) -> Result<()> {
    let mut stmt =
        conn.prepare(&format!("PRAGMA table_info({table})")).map_err(|err| Error::Database(err.to_string()))?;
    let mut rows = stmt.query([]).map_err(|err| Error::Database(err.to_string()))?;
    while let Some(row) = rows.next().map_err(|err| Error::Database(err.to_string()))? {
        let name: String = row.get(1).map_err(|err| Error::Database(err.to_string()))?;
        if name == column {
            return Ok(());
        }
    }
    conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"), [])
        .map_err(|err| Error::Database(err.to_string()))?;
    Ok(())
}
