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

    ingest(&mut conn, &masker, HarnessKind::Claude, &claude_main, "c1", &proj).expect("ingest claude");
    ingest(&mut conn, &masker, HarnessKind::Claude, &claude_main, "c1", &proj).expect("idempotent re-ingest");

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
    ingest(&mut conn, &masker, HarnessKind::Pi, &pi_file, "pi1", &proj).expect("ingest pi");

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
    ingest(&mut conn, &masker, HarnessKind::Antigravity, &agy_compact, "ag1", &proj).expect("ingest agy");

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
