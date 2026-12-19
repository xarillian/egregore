//! Pi coding agent transcript parser and extension formatting adapter.

use std::path::{Path, PathBuf};

use egregore_harness_core::transcript::{HookSession, NormalizedEvent, RequestUsage, TranscriptSource};

use super::{str_at, text_event, text_of_value, tokens_at};

#[must_use]
pub fn from_hook(payload: &serde_json::Value) -> HookSession {
    let session_id = payload.get("session_id").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
    let transcript = payload.get("transcript_path").and_then(serde_json::Value::as_str).unwrap_or("");
    let cwd = payload.get("cwd").and_then(serde_json::Value::as_str).unwrap_or(".");
    HookSession { session_id, transcript: PathBuf::from(transcript), cwd: PathBuf::from(cwd) }
}

#[must_use]
pub fn current_from_env() -> Option<(String, PathBuf)> {
    let id = std::env::var("PI_SESSION_ID").ok().filter(|s| !s.is_empty())?;
    let file = std::env::var("PI_SESSION_FILE").ok().filter(|s| !s.is_empty())?;
    Some((id, PathBuf::from(file)))
}

#[must_use]
pub fn sources(transcript: &Path, session_id: &str) -> Vec<TranscriptSource> {
    vec![TranscriptSource {
        file: transcript.to_path_buf(),
        session_id: session_id.to_owned(),
        parent_session_id: None,
    }]
}

#[must_use]
pub fn events(record: &serde_json::Value) -> Vec<NormalizedEvent> {
    if record.get("type").and_then(serde_json::Value::as_str) != Some("message") {
        return Vec::new();
    }
    let at = record.get("timestamp").and_then(serde_json::Value::as_str).unwrap_or("");
    let Some(msg) = record.get("message") else {
        return Vec::new();
    };
    let role = msg.get("role").and_then(serde_json::Value::as_str).unwrap_or("");
    match role {
        "user" => {
            let content = msg.get("content").map(text_of_value).unwrap_or_default();
            text_event("user", &content, at)
        }
        "assistant" => {
            let Some(blocks) = msg.get("content").and_then(serde_json::Value::as_array) else {
                return Vec::new();
            };
            let mut out = Vec::new();
            for block in blocks {
                let kind = block.get("type").and_then(serde_json::Value::as_str).unwrap_or("");
                match kind {
                    "text" => {
                        let text = block.get("text").and_then(serde_json::Value::as_str).unwrap_or("");
                        out.extend(text_event("assistant", text, at));
                    }
                    "thinking" => {
                        let thinking = block.get("thinking").and_then(serde_json::Value::as_str).unwrap_or("");
                        out.extend(text_event("thinking", thinking, at));
                    }
                    "toolCall" => {
                        let name = block.get("name").and_then(serde_json::Value::as_str).map(str::to_owned);
                        let id = block.get("id").and_then(serde_json::Value::as_str).map(str::to_owned);
                        let args =
                            block.get("arguments").and_then(|v| serde_json::to_string(v).ok()).unwrap_or_default();
                        out.push(NormalizedEvent {
                            kind: "tool_call".to_owned(),
                            tool: name,
                            call_id: id,
                            content: args,
                            at: at.to_owned(),
                        });
                    }
                    _ => {}
                }
            }
            out
        }
        "toolResult" => {
            let tool = msg.get("toolName").and_then(serde_json::Value::as_str).map(str::to_owned);
            let call_id = msg.get("toolCallId").and_then(serde_json::Value::as_str).map(str::to_owned);
            let content = msg.get("content").map(text_of_value).unwrap_or_default();
            vec![NormalizedEvent { kind: "tool_result".to_owned(), tool, call_id, content, at: at.to_owned() }]
        }
        _ => Vec::new(),
    }
}

/// Returns the usage of an assistant message, keyed by the record `id` or else `message.responseId`.
///
/// Pi also records a `cost`, which is not read.
#[must_use]
pub fn usage(record: &serde_json::Value) -> Option<RequestUsage> {
    if str_at(record, "type") != "message" {
        return None;
    }
    let msg = record.get("message")?;
    if str_at(msg, "role") != "assistant" {
        return None;
    }
    let usage = msg.get("usage")?;
    let key = record.get("id").and_then(serde_json::Value::as_str).unwrap_or_else(|| str_at(msg, "responseId"));
    Some(RequestUsage {
        key: key.to_owned(),
        at: str_at(record, "timestamp").to_owned(),
        model: str_at(msg, "model").to_owned(),
        input_tokens: tokens_at(usage, "input"),
        cache_read_tokens: tokens_at(usage, "cacheRead"),
        cache_write_tokens: tokens_at(usage, "cacheWrite"),
        output_tokens: tokens_at(usage, "output"),
    })
}

#[must_use]
pub fn title(records: &[serde_json::Value]) -> Option<String> {
    for record in records.iter().rev() {
        if record.get("type").and_then(serde_json::Value::as_str) == Some("session_info")
            && let Some(raw) = record.get("name").and_then(serde_json::Value::as_str)
        {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

#[must_use]
pub fn session_start_reply(context: &str) -> String {
    context.to_owned()
}

#[must_use]
pub fn quiet_reply(_payload: &serde_json::Value) -> String {
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assistant_message(id: Option<&str>) -> serde_json::Value {
        let mut record = serde_json::json!({
            "type": "message",
            "timestamp": "2026-12-17T10:00:00Z",
            "message": {
                "role": "assistant",
                "model": "gpt-5.6-terra",
                "responseId": "resp_1",
                "usage": {"input": 800, "output": 12, "cacheRead": 4000, "cacheWrite": 64, "cost": {"total": 0.01}}
            }
        });
        if let (Some(id), Some(map)) = (id, record.as_object_mut()) {
            map.insert("id".to_owned(), serde_json::Value::from(id));
        }
        record
    }

    #[test]
    fn usage_maps_pi_cache_fields() {
        // Setup
        let record = assistant_message(Some("c1ace1f6"));

        // Execute
        let usage = usage(&record);

        // Assert
        assert_eq!(
            usage,
            Some(RequestUsage {
                key: "c1ace1f6".to_owned(),
                at: "2026-12-17T10:00:00Z".to_owned(),
                model: "gpt-5.6-terra".to_owned(),
                input_tokens: 800,
                cache_read_tokens: 4000,
                cache_write_tokens: 64,
                output_tokens: 12,
            })
        );
    }

    #[test]
    fn usage_falls_back_to_response_id() {
        // Setup
        let record = assistant_message(None);

        // Execute
        let key = usage(&record).map(|u| u.key);

        // Assert
        assert_eq!(key.as_deref(), Some("resp_1"));
    }

    #[test]
    fn usage_skips_tool_results() {
        // Setup
        let record = serde_json::json!({
            "type": "message",
            "id": "t1",
            "message": {"role": "toolResult", "toolName": "Bash", "usage": {"input": 5}}
        });

        // Execute
        let usage = usage(&record);

        // Assert
        assert_eq!(usage, None);
    }
}
