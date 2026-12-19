//! Antigravity transcript parser, `.pbtxt` annotation title extractor, and hook adapter.

use std::fs;
use std::path::{Path, PathBuf};

use egregore_harness_core::transcript::{HookSession, NormalizedEvent, RequestUsage, TranscriptSource};

use super::{str_at, text_event, tokens_at};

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
    let step_index = step_index(record);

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

/// Returns the usage of a model step, keyed by `step_index`.
///
/// `input_tokens` is the uncached part of the prompt and `cache_read_tokens` the cached part.
/// Antigravity records no cache writes.
#[must_use]
pub fn usage(record: &serde_json::Value) -> Option<RequestUsage> {
    record.get("input_tokens")?;
    Some(RequestUsage {
        key: step_index(record).to_string(),
        at: str_at(record, "created_at").to_owned(),
        model: str_at(record, "model").to_owned(),
        input_tokens: tokens_at(record, "input_tokens"),
        cache_read_tokens: tokens_at(record, "cache_read_tokens"),
        cache_write_tokens: 0,
        output_tokens: tokens_at(record, "output_tokens"),
    })
}

fn step_index(record: &serde_json::Value) -> i64 {
    record.get("step_index").and_then(serde_json::Value::as_i64).unwrap_or(0)
}

/// Returns the text inside the `<USER_REQUEST>` wrapper Antigravity puts around user input.
#[must_use]
pub fn user_request(text: &str) -> Option<&str> {
    let (_, after_open) = text.split_once("<USER_REQUEST>")?;
    let (inner, _) = after_open.split_once("</USER_REQUEST>")?;
    Some(inner)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_reads_planner_step_with_no_cache_write() {
        // Setup
        let record = serde_json::json!({
            "step_index": 7,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-12-17T10:00:00Z",
            "model": "gemini-4-neon-high",
            "input_tokens": 1500,
            "cache_read_tokens": 12000,
            "output_tokens": 90
        });

        // Execute
        let usage = usage(&record);

        // Assert
        assert_eq!(
            usage,
            Some(RequestUsage {
                key: "7".to_owned(),
                at: "2026-12-17T10:00:00Z".to_owned(),
                model: "gemini-4-neon-high".to_owned(),
                input_tokens: 1500,
                cache_read_tokens: 12000,
                cache_write_tokens: 0,
                output_tokens: 90,
            })
        );
    }

    #[test]
    fn usage_skips_user_input() {
        // Setup
        let record = serde_json::json!({
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "content": "hello"
        });

        // Execute
        let usage = usage(&record);

        // Assert
        assert_eq!(usage, None);
    }
}
