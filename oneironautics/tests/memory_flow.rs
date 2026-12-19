use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use oneironautics::context::session_context;
use oneironautics::embeddings::{Embedder, embed_new_text};
use oneironautics::error::{Error, Result};
use oneironautics::harnesses::HarnessKind;
use oneironautics::ingest::ingest;
use oneironautics::log::{
    RecordFactInput, forget_fact, open_log, pin_fact, pinned_in, prune_expired_pins, record_fact,
};
use oneironautics::mask::{BetterleaksMasker, Finding, Masker, apply_findings};
use oneironautics::query::run_query;
use oneironautics::recall::{
    SearchMode, any_word_of, event_window, hot_uncited_events, list_sessions, record_event_read, search_fts,
    search_words, supersedes,
};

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

struct KeywordMockEmbedder;

impl Embedder for KeywordMockEmbedder {
    fn model_name(&self) -> &'static str {
        "mock-embed-v1"
    }

    fn embed_queries(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|t| score_vec(t)).collect())
    }

    fn embed_documents(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|t| score_vec(t)).collect())
    }
}

fn score_vec(text: &str) -> Vec<f32> {
    let lower = text.to_ascii_lowercase();
    let a = if lower.contains("latency") || lower.contains("timeout") { 1.0_f32 } else { 0.0_f32 };
    let b = if lower.contains("guardrail") || lower.contains("policy") { 1.0_f32 } else { 0.0_f32 };
    let c = if a == 0.0 && b == 0.0 { 1.0_f32 } else { 0.0_f32 };
    vec![a, b, c]
}

#[test]
fn ingests_claude_pi_and_antigravity_transcripts_idempotently() {
    // Setup
    let tmp = TempDir::new("ingest");
    let mut conn = open_log(&tmp.path.join("memory.db")).expect("open db");
    let proj = tmp.path.join("proj");
    fs::create_dir_all(&proj).expect("mkdir proj");
    let masker = PassThroughMasker;

    // 1. Claude parent + subagent + skill + custom-title.
    let claude_dir = tmp.path.join("claude");
    let sub_dir = claude_dir.join("c1").join("subagents");
    fs::create_dir_all(&sub_dir).expect("mkdir subagents");
    let claude_main = claude_dir.join("c1.jsonl");
    fs::write(
        &claude_main,
        concat!(
            r#"{"type":"user","timestamp":"2026-12-04T10:00:00Z","isMeta":true,"message":{"role":"user","content":"Base directory for this skill: /repo/skills/truesight\nUse truesight."}}"#,
            "\n",
            r#"{"type":"user","timestamp":"2026-12-04T10:00:01Z","message":{"role":"user","content":"Check latency"}}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-12-04T10:00:02Z","message":{"role":"assistant","content":[{"type":"tool_use","id":"call1","name":"Read","input":{"path":"a.rs"}}]}}"#,
            "\n",
            r#"{"type":"user","timestamp":"2026-12-04T10:00:03Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"call1","content":"ok"}]}}"#,
            "\n",
            r#"{"type":"custom-title","customTitle":"Trace latency spike"}"#,
            "\n"
        ),
    )
    .expect("write claude main");
    fs::write(
        sub_dir.join("agent-1.jsonl"),
        concat!(
            r#"{"type":"user","timestamp":"2026-12-04T10:00:04Z","message":{"role":"user","content":"Subagent step"}}"#,
            "\n"
        ),
    )
    .expect("write claude subagent");

    // 2. Pi transcript with session_info title.
    let pi_file = tmp.path.join("pi.jsonl");
    fs::write(
        &pi_file,
        concat!(
            r#"{"type":"session_info","name":"Refactor pi port"}"#,
            "\n",
            r#"{"type":"message","timestamp":"2026-12-04T10:01:00Z","message":{"role":"user","content":"Hello Pi"}}"#,
            "\n",
            r#"{"type":"message","timestamp":"2026-12-04T10:01:01Z","message":{"role":"assistant","content":[{"type":"toolCall","id":"tc1","name":"Bash","arguments":{"cmd":"ls"}}]}}"#,
            "\n",
            r#"{"type":"message","timestamp":"2026-12-04T10:01:02Z","message":{"role":"toolResult","toolName":"Bash","toolCallId":"tc1","content":"done"}}"#,
            "\n"
        ),
    )
    .expect("write pi");

    // 3. Antigravity with transcript_full.jsonl, annotation title, and partial trailing line.
    let agy_root = tmp.path.join("agy");
    let agy_conv = agy_root.join("brain").join("ag1");
    let agy_ann = agy_root.join("annotations");
    fs::create_dir_all(&agy_conv).expect("mkdir agy conv");
    fs::create_dir_all(&agy_ann).expect("mkdir agy ann");
    fs::write(agy_ann.join("ag1.pbtxt"), "title: \"Antigravity\\nTask\"\n").expect("write pbtxt");

    let agy_compact = agy_conv.join("transcript.jsonl");
    let agy_full = agy_conv.join("transcript_full.jsonl");
    fs::write(&agy_compact, "").expect("touch compact");
    fs::write(
        &agy_full,
        concat!(
            r#"{"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-04T10:02:00Z","step_index":0,"content":"Full payload"}"#,
            "\n",
            r#"{"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-04T10:02:01Z","step_index":1,"thinking":"hmm","content":"Checking","tool_calls":[{"name":"run_command","args":{"cmd":"pwd"}}]}"#,
            "\n",
            r#"{"source":"MODEL","type":"TOOL_RESULT","created_at":"2026-12-04T10:02:02Z","step_index":2,"content":"{\"partial"#
        ),
    )
    .expect("write full");

    // Execute
    ingest(&mut conn, &masker, HarnessKind::Claude, &claude_main, "c1", &proj).expect("ingest claude");
    ingest(&mut conn, &masker, HarnessKind::Claude, &claude_main, "c1", &proj).expect("idempotent re-ingest");
    ingest(&mut conn, &masker, HarnessKind::Pi, &pi_file, "pi1", &proj).expect("ingest pi");
    ingest(&mut conn, &masker, HarnessKind::Antigravity, &agy_compact, "ag1", &proj).expect("ingest agy");

    // Assert
    let sessions = list_sessions(&conn, None, None, 20).expect("list sessions");
    assert_eq!(sessions.len(), 4);
    assert_eq!(sessions.iter().find(|s| s.id == "c1").and_then(|s| s.title.as_deref()), Some("Trace latency spike"));
    assert_eq!(sessions.iter().find(|s| s.id == "c1/agent-1").and_then(|s| s.parent_session_id.as_deref()), Some("c1"));
    assert_eq!(sessions.iter().find(|s| s.id == "pi1").and_then(|s| s.title.as_deref()), Some("Refactor pi port"));
    assert_eq!(sessions.iter().find(|s| s.id == "ag1").and_then(|s| s.title.as_deref()), Some("Antigravity Task"));

    let skill_tool: Option<String> =
        conn.query_row("SELECT tool FROM events WHERE kind = 'skill'", [], |r| r.get(0)).expect("skill row");
    assert_eq!(skill_tool.as_deref(), Some("truesight"));

    // Antigravity tool_result line had no trailing newline, so only the first 2 records were ingested.
    let ag1_events = sessions.iter().find(|s| s.id == "ag1").map(|s| s.events).unwrap_or(0);
    assert_eq!(ag1_events, 4);

    // None of these fixtures carry usage.
    let requests: i64 = conn.query_row("SELECT COUNT(*) FROM requests", [], |r| r.get(0)).expect("count requests");
    assert_eq!(requests, 0);
}

fn lines(records: &[&str]) -> String {
    records.iter().map(|r| format!("{r}\n")).collect()
}

fn claude_assistant(id: &str, model: &str, counts: [u64; 4]) -> String {
    let [input, cache_write, cache_read, output] = counts;
    serde_json::json!({
        "type": "assistant",
        "timestamp": "2026-12-17T10:00:02Z",
        "message": {
            "id": id,
            "role": "assistant",
            "model": model,
            "content": [{"type": "text", "text": "ok"}],
            "usage": {
                "input_tokens": input,
                "cache_creation_input_tokens": cache_write,
                "cache_read_input_tokens": cache_read,
                "output_tokens": output
            }
        }
    })
    .to_string()
}

type Row = serde_json::Map<String, serde_json::Value>;

fn request_counts(conn: &rusqlite::Connection, session_id: &str) -> rusqlite::Result<Vec<(String, String, [i64; 4])>> {
    let mut stmt = conn.prepare(
        "SELECT request_key, model, input_tokens, cache_read_tokens, cache_write_tokens, output_tokens
         FROM requests WHERE session_id = ?1 ORDER BY id",
    )?;
    stmt.query_map([session_id], |r| Ok((r.get(0)?, r.get(1)?, [r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?])))?
        .collect()
}

fn query_rows(conn: &mut rusqlite::Connection, sql: &str) -> Result<Option<Vec<Row>>> {
    run_query(conn, sql, &PassThroughMasker).map(|result| result.rows)
}

fn row_of<'a>(rows: &'a [Row], key: &str, value: &str) -> Option<&'a Row> {
    rows.iter().find(|r| r[key] == serde_json::json!(value))
}

#[test]
fn stores_request_usage_for_each_harness_and_reports_it() {
    // Setup
    let tmp = TempDir::new("usage");
    let mut conn = open_log(&tmp.path.join("memory.db")).expect("open db");
    let proj = tmp.path.join("proj");
    fs::create_dir_all(&proj).expect("mkdir proj");
    let proj_str = proj.to_string_lossy().into_owned();
    let masker = PassThroughMasker;

    let claude_dir = tmp.path.join("claude");
    let sub_dir = claude_dir.join("c1").join("subagents");
    fs::create_dir_all(&sub_dir).expect("mkdir subagents");
    let claude_main = claude_dir.join("c1.jsonl");
    let opus = "claude-opus-5-5";
    let first = claude_assistant("msg_a", opus, [3, 2000, 30000, 40]);
    fs::write(
        &claude_main,
        lines(&[
            r##"{"type":"user","timestamp":"2026-12-17T10:00:00Z","message":{"role":"user","content":"# Implement 415 (x/y)\n\nbody"}}"##,
            &first,
            &first,
            &claude_assistant("msg_b", opus, [5, 100, 32000, 60]),
            &claude_assistant("msg_s", "<synthetic>", [0, 0, 0, 0]),
        ]),
    )
    .expect("write claude main");
    fs::write(
        sub_dir.join("agent-1.jsonl"),
        lines(&[
            r#"{"type":"user","timestamp":"2026-12-17T10:00:03Z","message":{"role":"user","content":"Look around"}}"#,
            &claude_assistant("msg_sub", "claude-haiku-5-5", [10, 500, 0, 7]),
        ]),
    )
    .expect("write claude subagent");

    let agy_conv = tmp.path.join("agy").join("brain").join("ag1");
    fs::create_dir_all(&agy_conv).expect("mkdir agy conv");
    let agy_compact = agy_conv.join("transcript.jsonl");
    fs::write(&agy_compact, "").expect("touch compact");
    fs::write(
        agy_conv.join("transcript_full.jsonl"),
        lines(&[
            r##"{"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-17T11:00:00Z","step_index":0,"content":"<USER_REQUEST>\n# Spec 415 (x/y)\n</USER_REQUEST>"}"##,
            r#"{"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-17T11:00:01Z","step_index":1,"model":"gemini-a","input_tokens":15000,"cache_read_tokens":0,"output_tokens":700,"content":"a"}"#,
            r#"{"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-17T11:00:02Z","step_index":3,"model":"gemini-b","input_tokens":16000,"cache_read_tokens":1000,"output_tokens":20,"content":"b"}"#,
        ]),
    )
    .expect("write agy full");

    let pi_file = tmp.path.join("pi.jsonl");
    fs::write(
        &pi_file,
        lines(&[
            r##"{"type":"message","id":"u1","timestamp":"2026-12-17T12:00:00Z","message":{"role":"user","content":"# Repair Failed CI on PR #1 (x/y)"}}"##,
            r#"{"type":"message","id":"p1","timestamp":"2026-12-17T12:00:01Z","message":{"role":"assistant","model":"gpt-x","content":[],"usage":{"input":8000,"output":5,"cacheRead":0,"cacheWrite":0,"cost":{"total":0.1}}}}"#,
            r#"{"type":"message","id":"p2","timestamp":"2026-12-17T12:00:02Z","message":{"role":"assistant","model":"gpt-x","content":[],"usage":{"input":200,"output":9,"cacheRead":8000,"cacheWrite":50}}}"#,
        ]),
    )
    .expect("write pi");

    // Execute
    ingest(&mut conn, &masker, HarnessKind::Claude, &claude_main, "c1", &proj).expect("ingest claude");
    let mut appended = fs::read_to_string(&claude_main).expect("read claude main");
    appended.push_str(&lines(&[&first]));
    fs::write(&claude_main, appended).expect("append repeated line");
    ingest(&mut conn, &masker, HarnessKind::Claude, &claude_main, "c1", &proj).expect("re-ingest claude");
    ingest(&mut conn, &masker, HarnessKind::Antigravity, &agy_compact, "ag1", &proj).expect("ingest agy");
    ingest(&mut conn, &masker, HarnessKind::Pi, &pi_file, "pi1", &proj).expect("ingest pi");
    let usage = query_rows(&mut conn, &format!("SELECT * FROM usage_by_role WHERE project = '{proj_str}'"))
        .expect("usage query")
        .expect("usage rows");
    let context = query_rows(&mut conn, "SELECT * FROM session_context").expect("context query").expect("context rows");

    // Assert
    assert_eq!(
        request_counts(&conn, "c1").expect("read requests"),
        vec![
            ("msg_a".to_owned(), opus.to_owned(), [3, 30000, 2000, 40]),
            ("msg_b".to_owned(), opus.to_owned(), [5, 32000, 100, 60]),
        ]
    );
    assert_eq!(
        request_counts(&conn, "c1/agent-1").expect("read requests"),
        vec![("msg_sub".to_owned(), "claude-haiku-5-5".to_owned(), [10, 0, 500, 7])]
    );
    assert_eq!(
        request_counts(&conn, "ag1").expect("read requests"),
        vec![
            ("1".to_owned(), "gemini-a".to_owned(), [15000, 0, 0, 700]),
            ("3".to_owned(), "gemini-b".to_owned(), [16000, 1000, 0, 20]),
        ]
    );
    assert_eq!(
        request_counts(&conn, "pi1").expect("read requests"),
        vec![
            ("p1".to_owned(), "gpt-x".to_owned(), [8000, 0, 0, 5]),
            ("p2".to_owned(), "gpt-x".to_owned(), [200, 8000, 50, 9]),
        ]
    );

    assert_eq!(usage.len(), 5);
    let opus_row = row_of(&usage, "model", opus).expect("row present");
    assert_eq!(opus_row["role"], serde_json::json!("implement"));
    assert_eq!(opus_row["requests"], serde_json::json!(2));
    assert_eq!(opus_row["input_tokens"], serde_json::json!(8));
    assert_eq!(opus_row["cache_read_tokens"], serde_json::json!(62000));
    assert_eq!(opus_row["cache_write_tokens"], serde_json::json!(2100));
    assert_eq!(opus_row["output_tokens"], serde_json::json!(100));
    let sub_row = row_of(&usage, "model", "claude-haiku-5-5").expect("row present");
    assert_eq!(sub_row["role"], serde_json::json!("implement"));
    assert_eq!(sub_row["harness"], serde_json::json!("claude"));
    assert_eq!(row_of(&usage, "model", "gemini-b").expect("row present")["role"], serde_json::json!("spec"));
    let pi_row = row_of(&usage, "model", "gpt-x").expect("row present");
    assert_eq!(pi_row["role"], serde_json::json!("ci-repair"));
    assert_eq!(pi_row["requests"], serde_json::json!(2));
    assert_eq!(pi_row["input_tokens"], serde_json::json!(8200));
    assert_eq!(pi_row["cache_read_tokens"], serde_json::json!(8000));
    assert_eq!(pi_row["cache_write_tokens"], serde_json::json!(50));
    assert_eq!(pi_row["output_tokens"], serde_json::json!(14));

    let contexts: Vec<(&str, serde_json::Value, serde_json::Value, serde_json::Value)> =
        ["c1", "c1/agent-1", "ag1", "pi1"]
            .iter()
            .map(|id| {
                let row = row_of(&context, "session_id", id).expect("row present");
                (*id, row["role"].clone(), row["first_context"].clone(), row["max_context"].clone())
            })
            .collect();
    assert_eq!(
        contexts,
        vec![
            ("c1", serde_json::json!("implement"), serde_json::json!(32003), serde_json::json!(32105)),
            ("c1/agent-1", serde_json::json!("implement"), serde_json::json!(510), serde_json::json!(510)),
            ("ag1", serde_json::json!("spec"), serde_json::json!(15000), serde_json::json!(17000)),
            ("pi1", serde_json::json!("ci-repair"), serde_json::json!(8000), serde_json::json!(8250)),
        ]
    );
}

fn session_role(conn: &rusqlite::Connection, session_id: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT role FROM sessions WHERE id = ?1", [session_id], |r| r.get(0))
}

#[test]
fn claude_aeon_and_legacy_demiurge_agent_names_set_role_whichever_comes_first() {
    // Setup
    let tmp = TempDir::new("aeon");
    let mut conn = open_log(&tmp.path.join("memory.db")).expect("open db");
    let proj = tmp.path.join("proj");
    fs::create_dir_all(&proj).expect("mkdir proj");
    let user = r#"{"type":"user","timestamp":"2026-12-17T10:00:00Z","message":{"role":"user","content":"How is the factory doing?"}}"#;
    let agent_name = r#"{"type":"agent-name","agentName":"egregore-aeon","sessionId":"d1"}"#;
    let legacy_name = r#"{"type":"agent-name","agentName":"egregore-demiurge","sessionId":"d3"}"#;
    let name_first = tmp.path.join("d1.jsonl");
    let user_first = tmp.path.join("d2.jsonl");
    let legacy_file = tmp.path.join("d3.jsonl");
    fs::write(&name_first, lines(&[agent_name])).expect("write d1");
    fs::write(&user_first, lines(&[user])).expect("write d2");
    fs::write(&legacy_file, lines(&[user, legacy_name])).expect("write d3");

    // Execute
    ingest(&mut conn, &PassThroughMasker, HarnessKind::Claude, &name_first, "d1", &proj).expect("ingest d1 name");
    fs::write(&name_first, lines(&[agent_name, user])).expect("append d1 user");
    ingest(&mut conn, &PassThroughMasker, HarnessKind::Claude, &name_first, "d1", &proj).expect("ingest d1 user");
    ingest(&mut conn, &PassThroughMasker, HarnessKind::Claude, &user_first, "d2", &proj).expect("ingest d2 user");
    let before_name = session_role(&conn, "d2").expect("session role");
    fs::write(&user_first, lines(&[user, agent_name])).expect("append d2 name");
    ingest(&mut conn, &PassThroughMasker, HarnessKind::Claude, &user_first, "d2", &proj).expect("ingest d2 name");
    ingest(&mut conn, &PassThroughMasker, HarnessKind::Claude, &legacy_file, "d3", &proj).expect("ingest d3 legacy");

    // Assert
    assert_eq!(session_role(&conn, "d1").expect("session role").as_deref(), Some("aeon"));
    assert_eq!(before_name.as_deref(), Some("other"));
    assert_eq!(session_role(&conn, "d2").expect("session role").as_deref(), Some("aeon"));
    assert_eq!(session_role(&conn, "d3").expect("session role").as_deref(), Some("aeon"));
}

#[test]
fn open_log_migrates_sessions_without_role() {
    // Setup
    let tmp = TempDir::new("migrate");
    let db = tmp.path.join("memory.db");
    let old = rusqlite::Connection::open(&db).expect("open old db");
    old.execute_batch(
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, harness TEXT NOT NULL, project TEXT NOT NULL, cwd TEXT NOT NULL,
           parent_session_id TEXT, started_at TEXT, ended_at TEXT);",
    )
    .expect("create old sessions");
    drop(old);

    // Execute
    let conn = open_log(&db).expect("migrate db");

    // Assert
    let has_role: i64 = conn
        .query_row("SELECT COUNT(*) FROM pragma_table_info('sessions') WHERE name = 'role'", [], |r| r.get(0))
        .expect("role column");
    assert_eq!(has_role, 1);
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE name IN ('requests', 'session_roles', 'usage_by_role', 'session_context') ORDER BY name")
        .expect("prepare master");
    let names = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .expect("query master")
        .collect::<rusqlite::Result<Vec<_>>>()
        .expect("read master");
    assert_eq!(names, ["requests", "session_context", "session_roles", "usage_by_role"]);
}

#[test]
fn masks_verbatim_and_decoded_findings_and_fails_closed_when_scanner_missing() {
    let texts = vec![
        "normal text\ntoken = sk-live-secret-123456\nend".to_owned(),
        "encoded_line_payload\nsecond line".to_owned(),
    ];
    let findings = vec![
        Finding {
            start_line: 2,
            end_line: 2,
            match_text: "token = sk-live-secret-123456".to_owned(),
            secret: "sk-live-secret-123456".to_owned(),
            rule_id: "generic-api-key".to_owned(),
        },
        Finding {
            start_line: 4,
            end_line: 4,
            match_text: "decoded-secret".to_owned(),
            secret: "decoded-secret".to_owned(),
            rule_id: "base64-secret".to_owned(),
        },
    ];
    let masked = apply_findings(&texts, &findings);
    assert_eq!(masked[0], "normal text\ntoken = [masked: generic-api-key]\nend");
    assert_eq!(masked[1], "[masked: base64-secret]\nsecond line");

    let missing = BetterleaksMasker::with_binary("definitely-missing-betterleaks-bin-12345");
    let err = missing.mask_secrets(&["hello".to_owned()]).expect_err("must fail closed");
    assert!(matches!(err, Error::Mask(_)));
}

#[test]
fn searches_by_fts_and_embeddings_and_manages_fact_supersession_and_windows() {
    let tmp = TempDir::new("recall");
    let mut conn = open_log(&tmp.path.join("memory.db")).expect("open db");
    let proj = tmp.path.join("app");
    fs::create_dir_all(&proj).expect("mkdir");
    let masker = PassThroughMasker;

    let tr = tmp.path.join("s1.jsonl");
    fs::write(
        &tr,
        concat!(
            r#"{"type":"message","timestamp":"2026-12-04T08:00:00Z","message":{"role":"user","content":"Why did requests drop?"}}"#,
            "\n",
            r#"{"type":"message","timestamp":"2026-12-04T08:00:05Z","message":{"role":"assistant","content":[{"type":"text","text":"P99 latency breached 5s threshold under load"}]}}"#,
            "\n",
            r#"{"type":"message","timestamp":"2026-12-04T08:00:10Z","message":{"role":"user","content":"Also check guardrail checks"}}"#,
            "\n"
        ),
    )
    .expect("write tr");
    ingest(&mut conn, &masker, HarnessKind::Pi, &tr, "s1", &proj).expect("ingest");

    let q = any_word_of("How is latency measured?").expect("stopword filter");
    assert_eq!(q, "\"latency\" OR \"measured\"");

    let fts_hits = search_fts(&conn, "\"latency\"", None, 10).expect("fts search");
    assert_eq!(fts_hits.events.len(), 1);
    let event_id = fts_hits.events[0].id;

    let window = event_window(&conn, event_id, 1).expect("window");
    assert_eq!(window.len(), 3);

    record_event_read(&conn, window[2].id, "s1", "2026-12-04T09:00:00Z").expect("read1");
    record_event_read(&conn, window[2].id, "s2", "2026-12-04T09:05:00Z").expect("read2");
    let candidates = hot_uncited_events(&conn, None, "2026-12-01T00:00:00Z", 2, 10).expect("candidates");
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].id, window[2].id);

    let emb = KeywordMockEmbedder;
    embed_new_text(&mut conn, &emb).expect("embed");
    // Query uses "timeout" (shares no keyword with "latency"), so semantic vector branch rescues it.
    let hybrid = search_words(&conn, "timeout", None, 10, Some(&emb), SearchMode::MeaningOnly).expect("meaning search");
    assert!(hybrid.events.iter().any(|e| e.id == event_id));

    let proj_str = proj.to_string_lossy().into_owned();
    let f1 = record_fact(
        &mut conn,
        &masker,
        &RecordFactInput {
            project: &proj_str,
            fact: "Old latency threshold was 5s",
            sources: &[event_id],
            supersedes_id: None,
            session_id: Some("s1"),
            at: "2026-12-04T10:00:00Z",
        },
    )
    .expect("f1");

    let f2 = record_fact(
        &mut conn,
        &masker,
        &RecordFactInput {
            project: &proj_str,
            fact: "New latency threshold is 2s",
            sources: &[event_id],
            supersedes_id: Some(f1.id),
            session_id: Some("s2"),
            at: "2026-12-04T10:01:00Z",
        },
    )
    .expect("f2");

    assert_eq!(supersedes(&conn, f2.id).expect("supersedes"), vec![f1.id]);
}

#[test]
fn sqlite_pins_handle_expiry_forget_superseded_exclusion_and_session_context() {
    let tmp = TempDir::new("pins");
    let mut conn = open_log(&tmp.path.join("memory.db")).expect("open db");
    let proj = tmp.path.join("app");
    fs::create_dir_all(&proj).expect("mkdir");
    let proj_str = proj.to_string_lossy().into_owned();
    let masker = PassThroughMasker;

    let tr = tmp.path.join("p.jsonl");
    fs::write(
        &tr,
        concat!(
            r#"{"type":"message","timestamp":"2026-12-04T08:00:00Z","message":{"role":"user","content":"Pin test context event"}}"#,
            "\n"
        ),
    )
    .expect("write tr");
    ingest(&mut conn, &masker, HarnessKind::Pi, &tr, "p1", &proj).expect("ingest");
    let ev_id: i64 = conn.query_row("SELECT id FROM events LIMIT 1", [], |r| r.get(0)).expect("ev id");

    let active_fact = record_fact(
        &mut conn,
        &masker,
        &RecordFactInput {
            project: &proj_str,
            fact: "Always verify guardrails",
            sources: &[ev_id],
            supersedes_id: None,
            session_id: Some("p1"),
            at: "2026-12-04T10:00:00Z",
        },
    )
    .expect("active fact");

    let expiring_fact = record_fact(
        &mut conn,
        &masker,
        &RecordFactInput {
            project: &proj_str,
            fact: "Temporary workaround",
            sources: &[ev_id],
            supersedes_id: None,
            session_id: None,
            at: "2026-12-04T10:00:01Z",
        },
    )
    .expect("expiring fact");

    pin_fact(&conn, active_fact.id, "2026-12-04T10:00:00Z", Some("2026-12-10T00:00:00Z"), "2026-12-04T10:00:00Z")
        .expect("pin active");
    pin_fact(&conn, expiring_fact.id, "2026-12-04T10:00:00Z", Some("2026-12-04T09:00:00Z"), "2026-12-04T10:00:00Z")
        .expect("pin already-expired");

    let active_pins = pinned_in(&conn, &proj_str, "2026-12-04T12:00:00Z", 5).expect("pinned in");
    assert_eq!(active_pins.len(), 1);
    assert_eq!(active_pins[0].id, active_fact.id);

    let ctx = session_context(&conn, &proj_str, 1_796_392_800, "2026-12-04T12:00:00Z").expect("context");
    assert!(ctx.contains("## Session Memory"));
    assert!(ctx.contains("Newer entries win when entries contradict each other"));
    assert!(ctx.contains("record --supersedes"));
    assert!(ctx.contains("--limit"));
    assert!(ctx.contains("--since"));
    assert!(ctx.contains("--expires"));
    assert!(ctx.contains("query \"<sql>\""));
    let instructions = include_str!("../src/prompts/MEMORY_INSTRUCTIONS.md");
    assert!(instructions.lines().count() < 40, "MEMORY_INSTRUCTIONS.md must stay under 40 lines");
    assert!(ctx.contains("Always verify guardrails"));
    assert!(!ctx.contains("Temporary workaround"));

    // Superseding an already-pinned fact hides it from active pins cleanly without touching pins manually.
    let replacement = record_fact(
        &mut conn,
        &masker,
        &RecordFactInput {
            project: &proj_str,
            fact: "Always verify guardrails and CI",
            sources: &[ev_id],
            supersedes_id: Some(active_fact.id),
            session_id: Some("p1"),
            at: "2026-12-04T12:30:00Z",
        },
    )
    .expect("replacement");
    assert!(pinned_in(&conn, &proj_str, "2026-12-04T12:31:00Z", 5).expect("after supersede").is_empty());

    pin_fact(&conn, replacement.id, "2026-12-04T12:31:00Z", None, "2026-12-04T12:31:00Z").expect("pin replacement");
    assert!(forget_fact(&conn, replacement.id).expect("forget"));
    assert!(!forget_fact(&conn, replacement.id).expect("second forget returns false"));

    // Calling pin_fact with an already-past expires_at keeps the row until explicit prune or the next pin_fact.
    pin_fact(&conn, replacement.id, "2026-12-04T12:32:00Z", Some("2026-12-04T12:33:00Z"), "2026-12-04T12:32:00Z")
        .expect("pin short ttl");
    assert_eq!(prune_expired_pins(&conn, "2026-12-04T12:34:00Z").expect("prune"), 1);
}

#[test]
fn query_authorizer_allows_reads_and_fact_writes_and_blocks_mutations() {
    let tmp = TempDir::new("query");
    let mut conn = open_log(&tmp.path.join("memory.db")).expect("open db");
    let masker = PassThroughMasker;

    let read = run_query(&mut conn, "SELECT COUNT(*) AS n FROM facts", &masker).expect("select ok");
    assert_eq!(read.rows.expect("rows")[0]["n"], serde_json::json!(0));
    assert!(!read.wrote);

    let insert =
        run_query(&mut conn, "INSERT INTO facts (project, fact) VALUES ('everywhere', 'Guardrail note')", &masker)
            .expect("insert fact ok");
    assert!(insert.wrote);
    assert_eq!(insert.changes, 1);

    assert!(run_query(&mut conn, "DELETE FROM events", &masker).is_err());
    assert!(run_query(&mut conn, "UPDATE events SET content = 'x'", &masker).is_err());
    assert!(run_query(&mut conn, "DROP TABLE events", &masker).is_err());

    // Confirm authorizer hook was cleanly removed after denied attempts so subsequent queries succeed.
    let read_after = run_query(&mut conn, "SELECT fact FROM facts", &masker).expect("select after deny ok");
    assert_eq!(read_after.rows.expect("rows").len(), 1);
}
