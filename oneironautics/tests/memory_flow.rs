//! Drives the memory log the way harness hooks and agents do: through the `oneironautics` binary.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Barrier;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{env, fs, iter};

use egregore_test_support::{checkout_commit, write_executable};
use oneironautics::log::open_log;
use rusqlite::Connection;
use serde_json::{Value, json};

/// A log from before version 4: notes any agent could write, `thinking` events, and session columns still missing.
const OLDER_LOG_SQL: &str = "
    CREATE TABLE sessions (id TEXT PRIMARY KEY, harness TEXT NOT NULL, project TEXT NOT NULL, cwd TEXT NOT NULL);
    CREATE TABLE events (id INTEGER PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id), seq INTEGER NOT NULL, at TEXT NOT NULL, kind TEXT NOT NULL, tool TEXT, call_id TEXT, content TEXT NOT NULL, UNIQUE (session_id, seq));
    CREATE VIRTUAL TABLE events_fts USING fts5(content, content='events', content_rowid='id', tokenize='porter unicode61');
    CREATE TRIGGER events_fts_insert AFTER INSERT ON events BEGIN
      INSERT INTO events_fts (rowid, content) VALUES (new.id, new.content);
    END;
    CREATE TABLE notes (id INTEGER PRIMARY KEY, project TEXT NOT NULL, note TEXT NOT NULL, written_at TEXT NOT NULL, superseded_by INTEGER REFERENCES notes(id));
    CREATE TABLE note_sources (note_id INTEGER NOT NULL REFERENCES notes(id), event_id INTEGER NOT NULL REFERENCES events(id), PRIMARY KEY (note_id, event_id));
    CREATE TABLE pins (note_id INTEGER PRIMARY KEY REFERENCES notes(id), pinned_at TEXT NOT NULL, expires_at TEXT);
    CREATE TABLE schema_migrations (component TEXT NOT NULL, version INTEGER NOT NULL, applied_at TEXT, PRIMARY KEY (component, version));
    INSERT INTO schema_migrations (component, version) VALUES ('oneironautics', 3);
    INSERT INTO sessions VALUES ('s1', 'claude', 'proj', '/tmp/proj');
    INSERT INTO events VALUES (41, 's1', 0, '2026-12-01T10:00:00Z', 'user', NULL, NULL, 'why is latency high');
    INSERT INTO events VALUES (42, 's1', 1, '2026-12-01T10:00:01Z', 'thinking', NULL, NULL, 'pondering latency');
    INSERT INTO events VALUES (43, 's1', 2, '2026-12-01T10:00:02Z', 'tool_result', 'Bash', 'c1', 'p99 latency_ms=900');
    INSERT INTO notes VALUES (7, 'proj', 'an old note', '2026-12-02T12:00:00Z', NULL);
    INSERT INTO note_sources VALUES (7, 42);
    INSERT INTO pins VALUES (7, '2026-12-02T12:00:00Z', NULL);";

/// A home for one test: a database, a transcript directory, and a scanner that finds no secrets.
struct Machine {
    dir: PathBuf,
}

impl Machine {
    fn new(label: &str) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!("oneironautics-{label}-{}-{seq}", std::process::id()));
        fs::create_dir_all(dir.join("insights"))?;
        // CI installs no betterleaks, and nothing is logged unscanned.
        write_executable(&dir.join("bin/betterleaks"), "#!/bin/sh\ncat > /dev/null\necho '[]'\n")?;
        Ok(Self { dir })
    }

    fn db(&self) -> PathBuf {
        self.dir.join("insights/memory.db")
    }

    fn hook_errors(&self) -> String {
        fs::read_to_string(self.dir.join("insights/memory-errors.log")).unwrap_or_else(|_| String::new())
    }

    fn memory(&self, args: &[&str], stdin: &str) -> io::Result<Output> {
        self.run(self.command()?.arg("--db").arg(self.db()).args(args), stdin)
    }

    /// Returns the binary's command, whose default log would sit in this machine's directory.
    fn command(&self) -> io::Result<Command> {
        let search = env::var_os("PATH").ok_or_else(|| io::Error::other("PATH is not set"))?;
        let path = env::join_paths(iter::once(self.dir.join("bin")).chain(env::split_paths(&search)))
            .map_err(io::Error::other)?;
        let mut command = Command::new(env!("CARGO_BIN_EXE_oneironautics"));
        command
            .env("PATH", path)
            .env("HOME", &self.dir)
            .env_remove("XDG_STATE_HOME")
            .env_remove("ONEIRONAUTICS_DB")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("PI_SESSION_ID");
        Ok(command)
    }

    fn run(&self, command: &mut Command, stdin: &str) -> io::Result<Output> {
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        if let Some(mut input) = child.stdin.take() {
            // A command that reads no input may exit first, which closes the pipe.
            drop(input.write_all(stdin.as_bytes()));
        }
        child.wait_with_output()
    }

    fn query(&self, sql: &str) -> io::Result<Vec<Value>> {
        let output = self.memory(&["query", sql], "")?;
        if !output.status.success() {
            return Err(io::Error::other(stderr(&output)));
        }
        stdout(&output)
            .lines()
            .filter(|line| *line != "[no rows]")
            .map(|line| serde_json::from_str(line).map_err(io::Error::other))
            .collect()
    }

    /// Writes `lines` as a Claude Code transcript and returns the payload its hooks would send.
    fn transcript(&self, session: &str, lines: &[Value]) -> io::Result<String> {
        let path = self.dir.join(format!("{session}.jsonl"));
        let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
        fs::write(&path, text)?;
        Ok(json!({ "session_id": session, "transcript_path": path, "cwd": self.dir }).to_string())
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.dir));
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn said(role: &str, content: &Value) -> Value {
    json!({ "type": role, "timestamp": "2026-12-04T10:00:01Z", "message": { "role": role, "content": content } })
}

fn write_older_log(path: &Path) -> rusqlite::Result<()> {
    let older = Connection::open(path)?;
    older.execute_batch("PRAGMA journal_mode = WAL;")?;
    older.execute_batch(OLDER_LOG_SQL)
}

#[test]
fn version_names_the_commit_it_was_built_from() {
    // Setup
    let commit = checkout_commit(Path::new(env!("CARGO_MANIFEST_DIR"))).expect("run git");

    // Execute
    let output = Command::new(env!("CARGO_BIN_EXE_oneironautics")).arg("--version").output().expect("run");

    // Assert
    assert_eq!(String::from_utf8_lossy(&output.stdout), format!("oneironautics 0.1.0 ({commit})\n"));
}

#[test]
fn a_session_that_a_hook_logged_is_found_by_word_and_by_exact_string() {
    // Setup
    let machine = Machine::new("log").expect("machine");
    let payload = machine
        .transcript(
            "s1",
            &[
                said("user", &json!("Check issue-352")),
                said(
                    "assistant",
                    &json!([
                        { "type": "thinking", "thinking": "hidden musing" },
                        { "type": "text", "text": "is_aeon_terminal is wrong" }
                    ]),
                ),
            ],
        )
        .expect("transcript");

    // Execute
    let first = machine.memory(&["ingest", "claude"], &payload).expect("run memory");
    let again = machine.memory(&["ingest", "claude"], &payload).expect("run memory");
    let word = machine
        .query("SELECT rowid AS id FROM events_fts WHERE events_fts MATCH websearch('issue-352')")
        .expect("query");
    let exact = machine.query("SELECT rowid AS id FROM events_exact WHERE content LIKE '%aeon_term%'").expect("query");
    let kinds = machine.query("SELECT kind FROM events ORDER BY seq").expect("query");

    // Assert
    assert!(first.status.success() && again.status.success());
    assert_eq!(word, [json!({ "id": 1 })]);
    assert_eq!(exact, [json!({ "id": 2 })]);
    assert_eq!(kinds, [json!({ "kind": "user" }), json!({ "kind": "assistant" })]);
    assert_eq!(machine.hook_errors(), "");
}

#[test]
fn a_failed_ingest_is_recorded_and_the_agent_goes_on() {
    // Setup
    let machine = Machine::new("failure").expect("machine");
    let payload = machine.transcript("s1", &[said("user", &json!("hello"))]).expect("transcript");
    write_executable(&machine.dir.join("bin/betterleaks"), "#!/bin/sh\nexit 3\n").expect("broken scanner");

    // Execute
    let ingest = machine.memory(&["ingest", "claude"], &payload).expect("run memory");

    // Assert
    assert!(ingest.status.success(), "{}", stderr(&ingest));
    assert_eq!((stdout(&ingest), stderr(&ingest)), (String::new(), String::new()));
    let errors = machine.hook_errors();
    assert!(errors.contains(" ingest claude s1: betterleaks exited with"), "{errors}");
}

#[test]
fn a_starting_session_gets_the_instructions_even_when_the_log_cannot_be_opened() {
    // Setup
    let machine = Machine::new("context").expect("machine");
    let payload = json!({ "session_id": "s1", "cwd": machine.dir }).to_string();
    fs::write(machine.db(), "this is not a database, and it is longer than a SQLite header needs to be")
        .expect("break");

    // Execute
    let context = machine.memory(&["context", "claude"], &payload).expect("run memory");

    // Assert
    let reply: Value = serde_json::from_str(&stdout(&context)).expect("hook reply");
    let text = reply["hookSpecificOutput"]["additionalContext"].as_str().expect("context");
    assert!(text.contains("oneironautics query"), "{text}");
    assert!(text.contains(&format!("The current project is `{}`", machine.dir.display())), "{text}");
    assert!(machine.hook_errors().contains(" context claude s1: "), "{}", machine.hook_errors());
}

#[test]
fn an_unwritable_error_file_does_not_cost_a_session_its_instructions() {
    // Setup
    let machine = Machine::new("unwritable").expect("machine");
    let payload = json!({ "session_id": "s1", "cwd": machine.dir }).to_string();
    fs::create_dir(machine.db()).expect("a directory where the log belongs");
    fs::create_dir(machine.dir.join("insights/memory-errors.log")).expect("a directory where the errors belong");

    // Execute
    let context = machine.memory(&["context", "claude"], &payload).expect("run memory");

    // Assert
    assert!(context.status.success(), "{}", stderr(&context));
    assert!(stdout(&context).contains("oneironautics query"), "{}", stdout(&context));
    assert!(stderr(&context).contains("memory-errors.log"), "{}", stderr(&context));
}

#[test]
fn a_hook_that_names_no_log_writes_to_the_state_directory() {
    // Setup
    let machine = Machine::new("default-log").expect("machine");
    let payload = json!({ "session_id": "s1", "cwd": machine.dir }).to_string();

    // Execute
    let mut hook = machine.command().expect("command");
    let context = machine.run(hook.env("ONEIRONAUTICS_DB", "").args(["context", "claude"]), &payload).expect("run");

    // Assert
    assert!(context.status.success(), "{}", stderr(&context));
    assert!(machine.dir.join(".local/state/oneironautics/memory.db").is_file(), "{}", stderr(&context));
    assert!(!machine.db().exists());
}

#[test]
fn a_query_that_finds_nothing_says_so() {
    // Setup
    let machine = Machine::new("nothing").expect("machine");
    drop(open_log(&machine.db()).expect("empty log"));

    // Execute
    let query = machine.memory(&["query", "SELECT * FROM events"], "").expect("run memory");

    // Assert
    assert_eq!(stdout(&query), "[no rows]\n");
}

#[test]
fn a_starting_session_is_registered_with_its_project() {
    // Setup
    let machine = Machine::new("register").expect("machine");
    let payload = json!({ "session_id": "s1", "cwd": machine.dir }).to_string();

    // Execute
    let context = machine.memory(&["context", "claude"], &payload).expect("run memory");

    // Assert
    assert!(context.status.success());
    let sessions = machine.query("SELECT id, project FROM sessions").expect("query");
    assert_eq!(sessions, [json!({ "id": "s1", "project": machine.dir })]);
}

#[test]
fn a_query_says_when_it_shows_only_part_of_the_answer() {
    // Setup
    let machine = Machine::new("partial").expect("machine");
    let messages: Vec<Value> = (0..11).map(|n| said("user", &json!(format!("message {n}")))).collect();
    machine
        .memory(&["ingest", "claude"], &machine.transcript("s1", &messages).expect("transcript"))
        .expect("run memory");

    // Execute
    let default = stdout(&machine.memory(&["query", "SELECT content FROM events"], "").expect("run memory"));
    let long = stdout(&machine.memory(&["query", "SELECT printf('%.*c', 50000, 'x') AS x"], "").expect("run memory"));

    // Assert
    assert_eq!(default.lines().count(), 11);
    assert!(default.contains("[only the first 10 rows; add a LIMIT to choose how many]"), "{default}");
    assert!(long.contains("[10008 more characters;"), "{}", long.lines().last().unwrap_or(""));
}

#[test]
fn a_query_without_a_log_creates_none() {
    // Setup
    let machine = Machine::new("absent").expect("machine");

    // Execute
    let query = machine.memory(&["query", "SELECT 1"], "").expect("run memory");

    // Assert
    assert!(!query.status.success());
    assert!(stderr(&query).contains("there is no memory log at"), "{}", stderr(&query));
    assert!(!machine.db().exists());
}

#[test]
fn a_dream_writes_a_note_about_the_sessions_it_lists() {
    // Setup
    let machine = Machine::new("dream").expect("machine");
    machine
        .memory(&["ingest", "claude"], &machine.transcript("s1", &[said("user", &json!("hello"))]).expect("transcript"))
        .expect("run memory");

    // Execute
    let early = machine.memory(&["dream", "note", "too early", "--from", "1"], "").expect("run memory");
    let start = machine.memory(&["dream", "start"], "").expect("run memory");
    let note = machine.memory(&["dream", "note", "they said hello", "--from", "1"], "").expect("run memory");
    let end = machine.memory(&["dream", "end"], "").expect("run memory");

    // Assert
    assert!(stderr(&early).contains("no dream is open"), "{}", stderr(&early));
    assert!(stdout(&start).contains("2026-12-04  s1  "), "{}", stdout(&start));
    assert_eq!(stdout(&note), "Saved note 1.\n");
    assert_eq!(stdout(&end), "Dream 1 ended. It covered 1 sessions.\n");
    let cited =
        machine.query("SELECT note, event_id FROM notes JOIN note_sources ON note_id = notes.id").expect("query");
    assert_eq!(cited, [json!({ "note": "they said hello", "event_id": 1 })]);
}

#[test]
fn upgrading_an_older_log_keeps_its_events_drops_thinking_and_notes_and_saves_a_copy() {
    // Setup
    let machine = Machine::new("upgrade").expect("machine");
    write_older_log(&machine.db()).expect("older log");

    // Execute
    drop(open_log(&machine.db()).expect("upgrade"));

    // Assert
    let events = machine.query("SELECT id, seq, content FROM events ORDER BY id").expect("query");
    let kept = [
        json!({ "id": 41, "seq": 0, "content": "why is latency high" }),
        json!({ "id": 43, "seq": 2, "content": "p99 latency_ms=900" }),
    ];
    assert_eq!(events, kept);
    let words =
        machine.query("SELECT rowid FROM events_fts WHERE events_fts MATCH 'pondering OR high'").expect("query");
    assert_eq!(words, [json!({ "rowid": 41 })]);
    let exact = machine.query("SELECT rowid FROM events_exact WHERE content LIKE '%latency_ms=%'").expect("query");
    assert_eq!(exact, [json!({ "rowid": 43 })]);
    assert_eq!(machine.query("SELECT * FROM notes").expect("query"), Vec::<Value>::new());
    assert_eq!(
        machine.query("SELECT name FROM sqlite_master WHERE name = 'pins'").expect("query"),
        Vec::<Value>::new()
    );

    let copy = Connection::open(machine.dir.join("insights/memory.db.before-v4")).expect("open the copy");
    let saved: (i64, i64) = copy
        .query_row("SELECT (SELECT COUNT(*) FROM events), (SELECT COUNT(*) FROM notes)", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .expect("read the copy");
    assert_eq!(saved, (3, 1));
}

#[test]
fn processes_that_open_an_older_log_together_all_succeed_and_leave_one_whole_copy() {
    // Setup
    let machine = Machine::new("together").expect("machine");
    write_older_log(&machine.db()).expect("older log");
    let openers = 8;
    let start = Barrier::new(openers);

    // Execute
    let failures: Vec<String> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..openers)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    open_log(&machine.db()).map(drop).map_err(|err| err.to_string())
                })
            })
            .collect();
        handles.into_iter().filter_map(|handle| handle.join().expect("opener thread").err()).collect()
    });

    // Assert
    assert_eq!(failures, Vec::<String>::new());
    let copies: Vec<String> = fs::read_dir(machine.dir.join("insights"))
        .expect("list")
        .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("before"))
        .collect();
    assert_eq!(copies, ["memory.db.before-v4"]);
    let copy = Connection::open(machine.dir.join("insights/memory.db.before-v4")).expect("open the copy");
    let thinking: i64 = copy
        .query_row("SELECT COUNT(*) FROM events WHERE kind = 'thinking'", [], |r| r.get(0))
        .expect("the copy predates the upgrade");
    assert_eq!(thinking, 1);
}
