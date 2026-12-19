use std::path::PathBuf;
use std::process::Command;
use std::sync::Barrier;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{env, fs, iter};

use egregore_test_support::write_executable;
use oneironautics::context::session_context;
use oneironautics::error::Result;
use oneironautics::harnesses::HarnessKind;
use oneironautics::ingest::ingest;
use oneironautics::log::{
    WriteNoteInput, forget_note, note_of, open_log, pin_note, pinned_in, prune_expired_pins, write_note,
};
use oneironautics::mask::Masker;
use oneironautics::query::run_query;
use oneironautics::recall::{event_window, hot_uncited_events, list_sessions, record_event_read, supersedes};
use rusqlite::Connection;

/// A memory log from before notes replaced facts, with session columns that later versions add.
const LEGACY_LOG_SQL: &str = "CREATE TABLE sessions (id TEXT PRIMARY KEY, harness TEXT NOT NULL, project TEXT NOT NULL, cwd TEXT NOT NULL);
             CREATE TABLE events (id INTEGER PRIMARY KEY, session_id TEXT NOT NULL, seq INTEGER NOT NULL, at TEXT NOT NULL, kind TEXT NOT NULL, tool TEXT, call_id TEXT, content TEXT NOT NULL);
             CREATE TABLE facts (id INTEGER PRIMARY KEY, project TEXT NOT NULL, fact TEXT NOT NULL, written_at TEXT NOT NULL, superseded_by INTEGER);
             CREATE TABLE fact_sources (fact_id INTEGER NOT NULL, event_id INTEGER NOT NULL, PRIMARY KEY (fact_id, event_id));
             CREATE TABLE pins (fact_id INTEGER PRIMARY KEY, pinned_at TEXT NOT NULL, expires_at TEXT);
             CREATE TABLE accesses (fact_id INTEGER NOT NULL, session_id TEXT NOT NULL, at TEXT NOT NULL, PRIMARY KEY (fact_id, session_id));
             CREATE TABLE fact_changes (fact_id INTEGER NOT NULL, project TEXT NOT NULL);
             CREATE TABLE event_vectors (event_id INTEGER NOT NULL, chunk INTEGER NOT NULL, model TEXT NOT NULL, vector BLOB NOT NULL);
             CREATE TABLE fact_vectors (fact_id INTEGER NOT NULL, model TEXT NOT NULL, vector BLOB NOT NULL);
             INSERT INTO sessions VALUES ('s1', 'claude', 'proj', '/tmp/proj');
             INSERT INTO events VALUES (42, 's1', 0, '2026-12-01T10:00:00Z', 'user', NULL, NULL, 'hello');
             INSERT INTO facts VALUES (7, 'proj', 'legacy entry', '2026-12-02T12:00:00Z', NULL);
             INSERT INTO fact_sources VALUES (7, 42);
             INSERT INTO pins VALUES (7, '2026-12-02T12:00:00Z', NULL);
             INSERT INTO accesses VALUES (7, 's1', '2026-12-02T12:00:00Z');";

static NEXT_DIR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let path = std::env::temp_dir().join(format!(
            "oneironautics-it-{prefix}-{nanos}-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _res = fs::create_dir_all(&path);
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _res = fs::remove_dir_all(&self.path);
    }
}

struct PassThroughMasker;

impl Masker for PassThroughMasker {
    fn mask_secrets(&self, texts: &[String]) -> Result<Vec<String>> {
        Ok(texts.to_vec())
    }
}

#[test]
fn migrates_legacy_facts_schema_to_notes_and_drops_dead_tables() {
    // Setup
    let tmp = TempDir::new("migrate-notes");
    let db_path = tmp.path.join("memory.db");
    {
        let conn = Connection::open(&db_path).expect("open legacy");
        conn.execute_batch(LEGACY_LOG_SQL).expect("seed legacy");
    }

    // Execute
    let conn = open_log(&db_path).expect("migrate");
    let migrated = note_of(&conn, 7).expect("note_of").expect("present");
    let pinned = pinned_in(&conn, "proj", "2026-12-18T00:00:00Z", 5).expect("pinned");
    let dropped_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('facts', 'fact_sources', 'fact_changes', 'event_vectors', 'fact_vectors')",
            [],
            |r| r.get(0),
        )
        .expect("count dropped");
    let fts_hits: i64 = conn
        .query_row("SELECT COUNT(*) FROM notes_fts WHERE notes_fts MATCH 'legacy'", [], |r| r.get(0))
        .expect("fts hit");

    // Assert
    assert_eq!(migrated.note, "legacy entry");
    assert_eq!(migrated.sources, vec![42]);
    assert_eq!(migrated.written_at, "2026-12-02T12:00:00Z");
    assert_eq!(pinned.len(), 1);
    assert_eq!(pinned[0].id, 7);
    assert_eq!(dropped_count, 0);
    assert_eq!(fts_hits, 1);
}

#[test]
fn concurrent_first_opens_of_a_legacy_log_all_succeed() {
    // Setup
    let tmp = TempDir::new("concurrent-open");
    let db_path = tmp.path.join("memory.db");
    let legacy = Connection::open(&db_path).expect("open legacy");
    legacy.execute_batch("PRAGMA journal_mode = WAL;").expect("legacy logs are in WAL mode");
    legacy.execute_batch(LEGACY_LOG_SQL).expect("seed legacy");
    drop(legacy);
    let openers = 8;
    let start = Barrier::new(openers);

    // Execute
    let failures: Vec<String> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..openers)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    open_log(&db_path).map(drop).map_err(|err| err.to_string())
                })
            })
            .collect();
        handles.into_iter().filter_map(|handle| handle.join().expect("opener thread").err()).collect()
    });

    // Assert
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn query_authorizer_allows_notes_and_enriches_missing_column_errors() {
    // Setup
    let tmp = TempDir::new("query");
    let mut conn = open_log(&tmp.path.join("memory.db")).expect("open db");
    let masker = PassThroughMasker;
    conn.execute("INSERT INTO sessions (id, harness, project, cwd) VALUES ('s1', 'claude', 'p', '/p')", [])
        .expect("session");
    conn.execute(
        "INSERT INTO events (id, session_id, seq, at, kind, content) VALUES (1, 's1', 0, '2026-12-10T00:00:00Z', 'user', 'hi')",
        [],
    )
    .expect("event");

    // Execute
    let bad_col = run_query(&mut conn, "SELECT text FROM events", &masker).expect_err("bad col");
    let inserted =
        run_query(&mut conn, "INSERT INTO notes (id, project, note) VALUES (10, 'p', 'saved note')", &masker)
            .expect("insert note");
    let blocked = run_query(&mut conn, "DELETE FROM events", &masker);

    // Assert
    let err_text = bad_col.to_string();
    assert!(err_text.contains("no such column"), "{err_text}");
    assert!(err_text.contains("events("), "{err_text}");
    assert!(err_text.contains("memory describe"), "{err_text}");
    assert!(inserted.wrote);
    assert_eq!(inserted.changes, 1);
    assert!(blocked.is_err());
}

#[test]
fn query_websearch_matches_punctuated_words_that_raw_fts5_rejects() {
    // Setup
    let tmp = TempDir::new("websearch");
    let mut conn = open_log(&tmp.path.join("memory.db")).expect("open db");
    let masker = PassThroughMasker;
    conn.execute_batch(
        "INSERT INTO sessions (id, harness, project, cwd) VALUES ('s1', 'claude', 'p', '/p');
         INSERT INTO events (id, session_id, seq, at, kind, content) VALUES
             (1, 's1', 0, '2026-12-18T00:00:00Z', 'user', 'issue-352 is blocked'),
             (2, 's1', 1, '2026-12-18T00:01:00Z', 'user', 'issue 400 merged');",
    )
    .expect("seed events");
    let search = |matcher: &str| {
        format!(
            "SELECT e.id FROM events_fts JOIN events e ON e.id = events_fts.rowid WHERE events_fts MATCH {matcher} ORDER BY e.id"
        )
    };

    // Execute
    let raw = run_query(&mut conn, &search("'issue-352'"), &masker);
    let translated = run_query(&mut conn, &search("websearch('issue-352')"), &masker).expect("websearch query");

    // Assert
    assert!(raw.is_err());
    let ids: Vec<serde_json::Value> = translated.rows.expect("rows").iter().map(|row| row["id"].clone()).collect();
    assert_eq!(ids, vec![serde_json::json!(1)]);
}

#[test]
fn context_and_prompts_use_dated_non_binding_note_wording() {
    // Setup
    let tmp = TempDir::new("context");
    let mut conn = open_log(&tmp.path.join("memory.db")).expect("open db");
    let masker = PassThroughMasker;
    conn.execute("INSERT INTO sessions (id, harness, project, cwd) VALUES ('s1', 'claude', 'proj', '/tmp/proj')", [])
        .expect("session");
    conn.execute(
        "INSERT INTO events (id, session_id, seq, at, kind, content) VALUES (100, 's1', 0, '2026-12-15T00:00:00Z', 'user', 'check db')",
        [],
    )
    .expect("event");
    let written = write_note(
        &mut conn,
        &masker,
        &WriteNoteInput {
            project: "proj",
            note: "two-db layout chosen",
            sources: &[100],
            supersedes_id: None,
            session_id: Some("s1"),
            at: "2026-12-15T00:00:00Z",
        },
    )
    .expect("write note");
    pin_note(&conn, written.id, "2026-12-15T00:00:00Z", None, "2026-12-15T00:00:00Z").expect("pin");

    // Execute
    let ctx = session_context(&conn, "proj", 1_766_000_000, "2026-12-17T00:00:00Z").expect("context");
    let lower = ctx.to_ascii_lowercase();

    // Assert
    assert!(ctx.contains("query \"<sql>\""), "{ctx}");
    assert!(ctx.contains("[note 1, "), "{ctx}");
    assert!(ctx.contains("two-db layout chosen"), "{ctx}");
    assert!(!lower.contains("fact"), "found forbidden 'fact' in context:\n{ctx}");
    assert!(!lower.contains("decision"), "found forbidden 'decision' in context:\n{ctx}");
    assert!(!lower.contains("decided"), "found forbidden 'decided' in context:\n{ctx}");
}

#[test]
fn cli_rejects_search_and_everywhere_lookups_and_accepts_space_or_comma_from_ids() {
    // Setup
    let tmp = TempDir::new("cli");
    let db = tmp.path.join("memory.db");
    let bin = env!("CARGO_BIN_EXE_oneironautics");
    {
        let conn = open_log(&db).expect("open db");
        conn.execute("INSERT INTO sessions (id, harness, project, cwd) VALUES ('s1', 'claude', 'p', '/p')", [])
            .expect("session");
        conn.execute(
            "INSERT INTO events (id, session_id, seq, at, kind, content) VALUES (1, 's1', 0, '2026-12-15T00:00:00Z', 'user', 'a'), (2, 's1', 1, '2026-12-15T00:00:01Z', 'user', 'b')",
            [],
        )
        .expect("events");
    }
    // Put a scanner that finds nothing first on PATH, since `note` refuses to store text unscanned and CI installs
    // no betterleaks. This test is about argument parsing, not masking.
    let scanner = tmp.path.join("bin");
    write_executable(&scanner.join("betterleaks"), "#!/bin/sh\ncat > /dev/null\necho '[]'\n").expect("stub scanner");
    let path = env::join_paths(iter::once(scanner).chain(env::split_paths(&env::var_os("PATH").expect("PATH"))))
        .expect("PATH with scanner");

    // Execute
    let search = Command::new(bin).args(["--db"]).arg(&db).args(["search", "a"]).output().expect("run search");
    let list_ev = Command::new(bin).args(["--db"]).arg(&db).args(["list", "--everywhere"]).output().expect("run list");
    let cand_ev =
        Command::new(bin).args(["--db"]).arg(&db).args(["candidates", "--everywhere"]).output().expect("run cand");
    let note_space = Command::new(bin)
        .args(["--db"])
        .arg(&db)
        .args(["note", "spaced ids", "--from", "1", "2"])
        .env("PATH", &path)
        .output()
        .expect("run note space");
    let note_comma = Command::new(bin)
        .args(["--db"])
        .arg(&db)
        .args(["note", "comma ids", "--from", "1,2", "--everywhere"])
        .env("PATH", &path)
        .output()
        .expect("run note comma");

    // Assert
    assert!(!search.status.success());
    assert!(!list_ev.status.success());
    assert!(!cand_ev.status.success());
    assert!(note_space.status.success(), "{}", String::from_utf8_lossy(&note_space.stderr));
    assert!(note_comma.status.success(), "{}", String::from_utf8_lossy(&note_comma.stderr));
}

#[test]
fn ingest_supersede_pin_expiry_and_candidates_work_end_to_end() {
    // Setup
    let tmp = TempDir::new("e2e");
    let mut conn = open_log(&tmp.path.join("memory.db")).expect("open db");
    let proj = tmp.path.join("proj");
    fs::create_dir_all(&proj).expect("mkdir");
    let transcript = tmp.path.join("s1.jsonl");
    fs::write(
        &transcript,
        r#"{"type":"user","timestamp":"2026-12-04T10:00:01Z","message":{"role":"user","content":"Check latency"}}"#,
    )
    .expect("write transcript");
    let mut raw = fs::read_to_string(&transcript).expect("read");
    raw.push('\n');
    fs::write(&transcript, raw).expect("rewrite");
    let masker = PassThroughMasker;

    // Execute
    ingest(&mut conn, &masker, HarnessKind::Claude, &transcript, "s1", &proj).expect("ingest");
    let sessions = list_sessions(&conn, None, None, 10).expect("list");
    let win = event_window(&conn, 1, 1).expect("window");
    record_event_read(&conn, 1, "s1", "2026-12-10T00:00:00Z").expect("read1");
    record_event_read(&conn, 1, "s2", "2026-12-10T00:00:00Z").expect("read2");
    let cands = hot_uncited_events(&conn, None, "2026-12-01T00:00:00Z", 2, 10).expect("cands");
    let n1 = write_note(
        &mut conn,
        &masker,
        &WriteNoteInput {
            project: "p",
            note: "old",
            sources: &[1],
            supersedes_id: None,
            session_id: None,
            at: "2026-12-10T00:00:00Z",
        },
    )
    .expect("n1");
    let n2 = write_note(
        &mut conn,
        &masker,
        &WriteNoteInput {
            project: "p",
            note: "new",
            sources: &[1],
            supersedes_id: Some(n1.id),
            session_id: None,
            at: "2026-12-11T00:00:00Z",
        },
    )
    .expect("n2");
    pin_note(&conn, n2.id, "2026-12-11T00:00:00Z", Some("2026-12-12T00:00:00Z"), "2026-12-11T00:00:00Z").expect("pin");
    let pruned = prune_expired_pins(&conn, "2026-12-13T00:00:00Z").expect("prune");
    let forgot_missing = forget_note(&conn, n2.id).expect("forget");

    // Assert
    assert_eq!(sessions.len(), 1);
    assert_eq!(win.len(), 1);
    assert_eq!(cands.len(), 1);
    assert_eq!(supersedes(&conn, n2.id).expect("sup"), vec![n1.id]);
    assert_eq!(pruned, 1);
    assert!(!forgot_missing);
}
