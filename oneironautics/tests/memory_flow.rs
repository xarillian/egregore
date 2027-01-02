//! Drives the memory log the way harness hooks and agents do: through the `oneironautics` binary.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Barrier;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{env, fs, iter};

use egregore_test_support::{checkout_commit, write_executable};
use oneironautics::log::open_log;
use oneironautics::usage::{RoleOutput, role_output_since};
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

/// A version 4 log: dream notes, and sessions and events without the columns version 5 adds.
const VERSION_4_LOG_SQL: &str = "
    CREATE TABLE sessions (id TEXT PRIMARY KEY, harness TEXT NOT NULL, project TEXT NOT NULL, cwd TEXT NOT NULL, title TEXT, role TEXT, parent_session_id TEXT, started_at TEXT, ended_at TEXT);
    CREATE TABLE events (id INTEGER PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id), seq INTEGER NOT NULL, at TEXT NOT NULL, kind TEXT NOT NULL, tool TEXT, call_id TEXT, content TEXT NOT NULL, UNIQUE (session_id, seq));
    CREATE TABLE dreams (id INTEGER PRIMARY KEY, session_id TEXT, started_at TEXT NOT NULL, ended_at TEXT);
    CREATE TABLE notes (id INTEGER PRIMARY KEY, dream_id INTEGER NOT NULL REFERENCES dreams(id), note TEXT NOT NULL, written_at TEXT NOT NULL);
    CREATE TABLE note_sources (note_id INTEGER NOT NULL REFERENCES notes(id), event_id INTEGER NOT NULL REFERENCES events(id), PRIMARY KEY (note_id, event_id));
    CREATE TABLE schema_migrations (component TEXT NOT NULL, version INTEGER NOT NULL, applied_at TEXT, PRIMARY KEY (component, version));
    INSERT INTO schema_migrations (component, version) VALUES ('oneironautics', 4);
    INSERT INTO sessions (id, harness, project, cwd) VALUES
      ('s1', 'claude', '/repo', '/repo/.agents/worktrees/issue-607'),
      ('s2', 'claude', '/repo', '/repo/.agents/worktrees/issue-607/crates'),
      ('s3', 'claude', '/repo', '/repo/.agents/worktrees/slop-audit'),
      ('s4', 'claude', '/repo', '/repo');
    INSERT INTO events VALUES (1, 's1', 0, '2026-12-01T10:00:00Z', 'tool_result', 'Bash', 'c1', 'ok');
    INSERT INTO dreams VALUES (1, NULL, '2026-12-02T12:00:00Z', '2026-12-02T12:01:00Z');
    INSERT INTO notes VALUES (7, 1, 'a dream note', '2026-12-02T12:00:00Z');
    INSERT INTO note_sources VALUES (7, 1);";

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
            .env_remove("PI_SESSION_ID")
            // What marks a session's issue and origin, which the terminal running these tests may have set.
            .env_remove("EGREGORE_ISSUE")
            .env_remove("EGREGORE_ARCHON")
            .env_remove("EGREGORE_BOARD_SOCKET")
            .env_remove("EGREGORE_WINDOW")
            .env_remove("TERM_PROGRAM")
            .env_remove("HC_TERMINAL_ID");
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

    let copy = Connection::open(machine.dir.join("insights/memory.db.before-v5")).expect("open the copy");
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
    assert_eq!(copies, ["memory.db.before-v5"]);
    let copy = Connection::open(machine.dir.join("insights/memory.db.before-v5")).expect("open the copy");
    let thinking: i64 = copy
        .query_row("SELECT COUNT(*) FROM events WHERE kind = 'thinking'", [], |r| r.get(0))
        .expect("the copy predates the upgrade");
    assert_eq!(thinking, 1);
}

#[test]
fn a_session_launched_for_an_issue_is_logged_with_its_issue_origin_and_start_time() {
    // Setup
    let machine = Machine::new("launched").expect("machine");
    let payload = machine.transcript("s1", &[said("user", &json!("hello"))]).expect("transcript");
    let mut context = machine.command().expect("command");
    context.arg("--db").arg(machine.db()).args(["context", "claude"]);
    context.env("EGREGORE_ISSUE", "#632").env("EGREGORE_BOARD_SOCKET", "/run/fxbg.sock");

    // Execute
    let started = machine.run(&mut context, &payload).expect("run memory");

    // Assert
    assert!(started.status.success());
    let sessions =
        machine.query("SELECT issue, origin, started_at IS NOT NULL AS stamped FROM sessions").expect("query");
    assert_eq!(sessions, [json!({ "issue": "#632", "origin": "egregore", "stamped": 1 })]);
    assert_eq!(machine.hook_errors(), "");
}

#[test]
fn an_archons_session_gets_its_role_and_the_tokens_of_its_subagent() {
    // Setup
    let machine = Machine::new("archon").expect("machine");
    let wrote = |id: &str, output_tokens: u64| {
        let message = json!({ "id": id, "model": "m", "role": "assistant", "content": "done",
                              "usage": { "input_tokens": 1, "output_tokens": output_tokens } });
        json!({ "type": "assistant", "timestamp": "2026-12-04T10:00:02Z", "message": message })
    };
    let payload =
        machine.transcript("s1", &[said("user", &json!("a mail arrived")), wrote("m1", 40)]).expect("transcript");
    let subagents = machine.dir.join("s1/subagents");
    fs::create_dir_all(&subagents).expect("subagents");
    let lines = [said("user", &json!("look it up")), wrote("m2", 2)].map(|line| format!("{line}\n")).concat();
    fs::write(subagents.join("agent-a1.jsonl"), lines).expect("subagent transcript");
    let mut ingest = machine.command().expect("command");
    ingest.arg("--db").arg(machine.db()).args(["ingest", "claude"]).env("EGREGORE_ARCHON", "herald");

    // Execute
    let ingested = machine.run(&mut ingest, &payload).expect("run memory");
    let since = |at: &str| role_output_since(&open_log(&machine.db()).expect("log"), at).expect("output");

    // Assert
    assert!(ingested.status.success(), "{}", stderr(&ingested));
    let herald = RoleOutput { harness: "claude".to_owned(), role: "archon:herald".to_owned(), output_tokens: 42 };
    assert_eq!(since("2026-12-04T10:00:00Z"), [herald]);
    assert_eq!(since("2026-12-05T10:00:00Z"), []);
    assert_eq!(machine.hook_errors(), "");
}

#[test]
fn the_output_of_sessions_without_a_role_is_bespoke_when_egregore_started_them_and_else_outside() {
    // Setup
    let machine = Machine::new("origins").expect("machine");
    let wrote = |output_tokens: u64| {
        let message = json!({ "id": "m1", "model": "m", "role": "assistant", "content": "done",
                              "usage": { "input_tokens": 1, "output_tokens": output_tokens } });
        json!({ "type": "assistant", "timestamp": "2026-12-04T10:00:02Z", "message": message })
    };
    // Only `HC_TERMINAL_ID` leaves the origin unknown.
    let starts = [("s1", 40, Some("EGREGORE_WINDOW")), ("s2", 7, Some("HC_TERMINAL_ID")), ("s3", 2, None)];

    // Execute
    for (session, tokens, variable) in starts {
        let payload =
            machine.transcript(session, &[said("user", &json!("look around")), wrote(tokens)]).expect("transcript");
        let mut ingest = machine.command().expect("command");
        ingest.arg("--db").arg(machine.db()).args(["ingest", "claude"]).envs(variable.map(|name| (name, "1")));
        let ingested = machine.run(&mut ingest, &payload).expect("run memory");
        assert!(ingested.status.success(), "{}", stderr(&ingested));
    }
    let output = role_output_since(&open_log(&machine.db()).expect("log"), "2026-12-04T10:00:00Z").expect("output");

    // Assert
    let of =
        |role: &str, output_tokens| RoleOutput { harness: "claude".to_owned(), role: role.to_owned(), output_tokens };
    assert_eq!(output, [of("bespoke", 40), of("outside", 9)]);
}

#[test]
fn a_start_hook_that_runs_after_a_sessions_first_events_leaves_the_time_of_the_first() {
    // Setup
    let machine = Machine::new("resumed").expect("machine");
    let payload = machine.transcript("s1", &[said("user", &json!("hello"))]).expect("transcript");
    let started = machine.memory(&["context", "claude"], &payload).expect("run memory");

    // Execute
    let ingested = machine.memory(&["ingest", "claude"], &payload).expect("run memory");

    // Assert
    assert!(started.status.success() && ingested.status.success());
    let sessions = machine.query("SELECT started_at FROM sessions").expect("query");
    assert_eq!(sessions, [json!({ "started_at": "2026-12-04T10:00:01Z" })]);
}

#[test]
fn a_session_in_an_issue_worktree_outside_egregore_gets_the_issue_and_the_outside_origin() {
    // Setup
    let machine = Machine::new("outside").expect("machine");
    let worktree = machine.dir.join("worktrees/issue-607");
    fs::create_dir_all(&worktree).expect("worktree");
    let payload = machine.transcript("s1", &[said("user", &json!("hello"))]).expect("transcript");
    let mut payload: Value = serde_json::from_str(&payload).expect("payload");
    payload["cwd"] = json!(worktree);

    // Execute
    let ingested = machine.memory(&["ingest", "claude"], &payload.to_string()).expect("run memory");

    // Assert
    assert!(ingested.status.success(), "{}", stderr(&ingested));
    let sessions = machine.query("SELECT issue, origin, started_at FROM sessions").expect("query");
    assert_eq!(sessions, [json!({ "issue": "#607", "origin": "outside", "started_at": "2026-12-04T10:00:01Z" })]);
}

#[test]
fn a_tool_result_is_stored_with_the_outcome_its_harness_reported() {
    // Setup
    let machine = Machine::new("outcome").expect("machine");
    let claude_result = |content: &str, is_error: Option<bool>| {
        let mut block = json!({ "type": "tool_result", "tool_use_id": content, "content": content });
        if let Some(is_error) = is_error {
            block["is_error"] = json!(is_error);
        }
        said("user", &json!([block]))
    };
    let claude = [
        claude_result("claude failed", Some(true)),
        claude_result("claude said no error", Some(false)),
        claude_result("claude said nothing", None),
    ];
    let pi_result = |content: &str, is_error: Option<bool>| {
        let mut message = json!({ "role": "toolResult", "content": content });
        if let Some(is_error) = is_error {
            message["isError"] = json!(is_error);
        }
        json!({ "type": "message", "timestamp": "2026-12-04T10:00:01Z", "message": message })
    };
    let pi = [
        pi_result("pi failed", Some(true)),
        pi_result("pi succeeded", Some(false)),
        pi_result("pi said nothing", None),
    ];
    let step = |index: u64, content: &str, status: &str, exit_code: Option<i64>| {
        let mut step = json!({ "step_index": index, "source": "MODEL", "type": "RUN_COMMAND", "status": status,
                               "content": content });
        if let Some(exit_code) = exit_code {
            step["exit_code"] = json!(exit_code);
        }
        step
    };
    let antigravity = [
        step(1, "agy errored", "ERROR", None),
        step(2, "agy was invalid", "INVALID", None),
        step(3, "agy exited with 2", "DONE", Some(2)),
        step(4, "agy finished", "DONE", Some(0)),
        step(5, "agy is running", "RUNNING", None),
        step(6, "agy was cancelled", "CANCELED", None),
    ];
    let antigravity_path = machine.dir.join("agy.jsonl");
    let lines: String = antigravity.iter().map(|line| format!("{line}\n")).collect();
    fs::write(&antigravity_path, lines).expect("transcript");
    let antigravity_hook =
        json!({ "conversationId": "agy", "transcriptPath": antigravity_path, "cwd": machine.dir }).to_string();
    let hooks = [
        ("claude", machine.transcript("claude", &claude).expect("transcript")),
        ("pi", machine.transcript("pi", &pi).expect("transcript")),
        ("antigravity", antigravity_hook),
    ];

    // Execute
    for (harness, payload) in &hooks {
        let ingested = machine.memory(&["ingest", harness], payload).expect("run memory");
        assert!(ingested.status.success(), "{}", stderr(&ingested));
    }

    // Assert
    let outcomes = machine.query("SELECT content, outcome FROM events ORDER BY id LIMIT 20").expect("query");
    let row = |content: &str, outcome: Option<&str>| json!({ "content": content, "outcome": outcome });
    let (ok, failed) = (Some("succeeded"), Some("failed"));
    assert_eq!(
        outcomes,
        [
            row("claude failed", failed),
            row("claude said no error", ok),
            row("claude said nothing", ok),
            row("pi failed", failed),
            row("pi succeeded", ok),
            row("pi said nothing", None),
            row("agy errored", failed),
            row("agy was invalid", failed),
            row("agy exited with 2", failed),
            row("agy finished", ok),
            row("agy is running", None),
            row("agy was cancelled", None),
        ]
    );
}

#[test]
fn an_antigravity_transcript_named_through_two_environments_logs_each_event_once() {
    // Setup
    let machine = Machine::new("agy-environments").expect("machine");
    let history = machine.dir.join("antigravity-cli");
    fs::create_dir_all(&history).expect("history");
    let said = json!({ "step_index": 0, "source": "USER_EXPLICIT", "type": "USER_INPUT", "content": "hello" });
    fs::write(history.join("transcript.jsonl"), format!("{said}\n")).expect("transcript");
    let hooks = ["first", "second"].map(|environment| {
        let dir = machine.dir.join(environment);
        fs::create_dir_all(&dir).expect("environment");
        std::os::unix::fs::symlink(&history, dir.join("antigravity-cli")).expect("link");
        let transcript = dir.join("antigravity-cli/transcript.jsonl");
        json!({ "conversationId": "agy", "transcriptPath": transcript, "cwd": machine.dir }).to_string()
    });

    // Execute
    for payload in &hooks {
        let ingested = machine.memory(&["ingest", "antigravity"], payload).expect("run memory");
        assert!(ingested.status.success(), "{}", stderr(&ingested));
    }

    // Assert
    let events = machine.query("SELECT content FROM events").expect("query");
    assert_eq!(events, [json!({ "content": "hello" })]);
}

#[test]
fn upgrading_a_version_4_log_keeps_its_dream_notes_and_gives_past_sessions_their_issue() {
    // Setup
    let machine = Machine::new("version-4").expect("machine");
    let older = Connection::open(machine.db()).expect("older log");
    older.execute_batch(VERSION_4_LOG_SQL).expect("version 4");
    drop(older);

    // Execute
    drop(open_log(&machine.db()).expect("upgrade"));

    // Assert
    let notes = machine.query("SELECT note, event_id FROM notes JOIN note_sources ON note_id = id").expect("query");
    assert_eq!(notes, [json!({ "note": "a dream note", "event_id": 1 })]);
    let sessions = machine.query("SELECT id, issue, origin, started_at FROM sessions ORDER BY id").expect("query");
    let past = |id: &str, issue: Option<&str>| json!({ "id": id, "issue": issue, "origin": null, "started_at": null });
    assert_eq!(sessions, [past("s1", Some("#607")), past("s2", Some("#607")), past("s3", None), past("s4", None)]);
    let outcomes = machine.query("SELECT outcome FROM events").expect("query");
    assert_eq!(outcomes, [json!({ "outcome": null })]);
    assert!(machine.dir.join("insights/memory.db.before-v5").exists());
}
