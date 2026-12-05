//! Antigravity transcript parser, `.pbtxt` annotation title extractor, and hook adapter.

use std::fs;
use std::path::{Path, PathBuf};

use super::{HookSession, NormalizedEvent, TranscriptSource, text_event};

#[must_use]
pub fn from_hook(payload: &serde_json::Value) -> HookSession {
    let session_id = payload.get("conversationId").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
    let raw_transcript = payload.get("transcriptPath").and_then(serde_json::Value::as_str).unwrap_or("");
    let transcript = expand_tilde(raw_transcript);
    let cwd = payload
        .get("cwd")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| payload.get("workspacePaths").and_then(|v| v.get(0)).and_then(serde_json::Value::as_str))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    HookSession { session_id, transcript, cwd }
}

fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    if raw == "~"
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home);
    }
    PathBuf::from(raw)
}

#[must_use]
pub fn sources(transcript: &Path, session_id: &str, is_logged: &dyn Fn(&Path) -> bool) -> Vec<TranscriptSource> {
    let selected = transcript
        .parent()
        .map(|dir| dir.join("transcript_full.jsonl"))
        .filter(|full| full.is_file() && !is_logged(transcript))
        .unwrap_or_else(|| transcript.to_path_buf());
    vec![TranscriptSource { file: selected, session_id: session_id.to_owned(), parent_session_id: None }]
}

#[must_use]
pub fn events(record: &serde_json::Value) -> Vec<NormalizedEvent> {
    let source = record.get("source").and_then(serde_json::Value::as_str).unwrap_or("");
    if source != "USER_EXPLICIT" && source != "MODEL" {
        return Vec::new();
    }
    let at = record.get("created_at").and_then(serde_json::Value::as_str).unwrap_or("");
    let rec_type = record.get("type").and_then(serde_json::Value::as_str).unwrap_or("");
    let content = record.get("content").and_then(serde_json::Value::as_str).unwrap_or("");
    let step_index = record.get("step_index").and_then(serde_json::Value::as_i64).unwrap_or(0);

    match rec_type {
        "USER_INPUT" => text_event("user", content, at),
        "PLANNER_RESPONSE" => {
            let mut out = Vec::new();
            let thinking = record.get("thinking").and_then(serde_json::Value::as_str).unwrap_or("");
            out.extend(text_event("thinking", thinking, at));
            out.extend(text_event("assistant", content, at));
            if let Some(calls) = record.get("tool_calls").and_then(serde_json::Value::as_array) {
                for (index, call) in calls.iter().enumerate() {
                    let offset = i64::try_from(index).unwrap_or(0);
                    let call_id = (step_index + 1 + offset).to_string();
                    let name = call.get("name").and_then(serde_json::Value::as_str).map(str::to_owned);
                    let args = call.get("args").and_then(|v| serde_json::to_string(v).ok()).unwrap_or_default();
                    out.push(NormalizedEvent {
                        kind: "tool_call".to_owned(),
                        tool: name,
                        call_id: Some(call_id),
                        content: args,
                        at: at.to_owned(),
                    });
                }
            }
            out
        }
        _ => {
            let mut out = text_event("tool_result", content, at);
            let call_id = step_index.to_string();
            for ev in &mut out {
                ev.call_id = Some(call_id.clone());
            }
            out
        }
    }
}

#[must_use]
pub fn title(source: &TranscriptSource) -> Option<String> {
    let file_str = source.file.to_string_lossy();
    let (app_data_dir, _) = file_str.split_once("/brain/")?;
    let pbtxt = PathBuf::from(app_data_dir).join("annotations").join(format!("{}.pbtxt", source.session_id));
    let raw = fs::read_to_string(pbtxt).ok()?;
    extract_pbtxt_title(&raw)
}

fn extract_pbtxt_title(raw: &str) -> Option<String> {
    for line in raw.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("title") else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(rest) = rest.strip_prefix(':') else {
            continue;
        };
        let rest = rest.trim_start();
        let Some(after_quote) = rest.strip_prefix('"') else {
            continue;
        };
        let mut unescaped = String::new();
        let mut chars = after_quote.chars();
        while let Some(ch) = chars.next() {
            if ch == '"' {
                let normalized = unescaped.split_whitespace().collect::<Vec<_>>().join(" ");
                return if normalized.is_empty() { None } else { Some(normalized) };
            }
            if ch == '\\' {
                match chars.next() {
                    Some('n') => unescaped.push('\n'),
                    Some('r') => unescaped.push('\r'),
                    Some('t') => unescaped.push('\t'),
                    Some(other) => unescaped.push(other),
                    None => break,
                }
            } else {
                unescaped.push(ch);
            }
        }
    }
    None
}

#[must_use]
pub fn session_start_reply(context: &str) -> String {
    serde_json::json!({ "injectSteps": [{ "systemMessage": { "systemMessage": context } }] }).to_string()
}

#[must_use]
pub fn quiet_reply(payload: &serde_json::Value) -> String {
    if payload.get("hookEventName").and_then(serde_json::Value::as_str) == Some("Stop") {
        "{\"decision\":\"allow\"}".to_owned()
    } else {
        "{}".to_owned()
    }
}
