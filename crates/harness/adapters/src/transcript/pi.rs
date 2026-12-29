//! Pi coding agent transcript parser and extension formatting adapter.

use std::path::{Path, PathBuf};

use egregore_harness_core::transcript::{NormalizedEvent, RequestUsage, ToolOutcome, TranscriptSource};

use super::{last_title, skill_read, str_at, text_event, text_of_value, tokens_at};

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

/// Returns how the call of a result ended, or `None` when the result has no `isError`.
fn outcome(result: &serde_json::Value) -> Option<ToolOutcome> {
    let is_error = result.get("isError")?.as_bool()?;
    Some(if is_error { ToolOutcome::Failed } else { ToolOutcome::Succeeded })
}

/// Returns the file a `read` call reads.
fn read_path(call: &serde_json::Value) -> Option<&str> {
    (str_at(call, "name") == "read").then(|| call.get("arguments")?.get("path")?.as_str())?
}

#[must_use]
pub fn events(record: &serde_json::Value) -> Vec<NormalizedEvent> {
    if record.get("type").and_then(serde_json::Value::as_str) != Some("message") {
        return Vec::new();
    }
    let at = str_at(record, "timestamp");
    let Some(msg) = record.get("message") else {
        return Vec::new();
    };
    let role = str_at(msg, "role");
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
                let kind = str_at(block, "type");
                match kind {
                    "text" => {
                        let text = str_at(block, "text");
                        out.extend(text_event("assistant", text, at));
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
                            outcome: None,
                        });
                        out.extend(read_path(block).and_then(|path| skill_read(path, at)));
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
            let outcome = outcome(msg);
            vec![NormalizedEvent { kind: "tool_result".to_owned(), tool, call_id, content, at: at.to_owned(), outcome }]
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
    last_title(records, "session_info", "name")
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
    fn a_reply_and_its_tool_call_are_events_and_the_thinking_is_not() {
        // Setup
        let record = serde_json::json!({
            "type": "message",
            "timestamp": "2026-12-17T10:00:00Z",
            "message": { "role": "assistant", "content": [
                { "type": "thinking", "thinking": "hmm" },
                { "type": "text", "text": "on it" },
                { "type": "toolCall", "id": "8", "name": "Bash", "arguments": { "command": "ls" } }
            ] }
        });

        // Execute
        let events = events(&record);

        // Assert
        let logged: Vec<(&str, Option<&str>, Option<&str>, &str)> = events
            .iter()
            .map(|e| (e.kind.as_str(), e.tool.as_deref(), e.call_id.as_deref(), e.content.as_str()))
            .collect();
        assert_eq!(
            logged,
            [("assistant", None, None, "on it"), ("tool_call", Some("Bash"), Some("8"), r#"{"command":"ls"}"#)]
        );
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
    fn reading_a_skills_file_is_a_skill_event_beside_its_tool_call() {
        // Setup
        let read = |path: &str| {
            serde_json::json!({
                "type": "message",
                "message": {
                    "role": "assistant",
                    "content": [{"type": "toolCall", "id": "c1", "name": "read", "arguments": {"path": path}}]
                }
            })
        };
        let records = [read("/home/me/.pi/agent/skills/truesight/SKILL.md"), read("/work/docs/SKILL.md")];

        // Execute
        let [skill, document] = records.each_ref().map(events);

        // Assert
        let logged: Vec<_> = skill.iter().map(|event| (event.kind.as_str(), event.tool.as_deref())).collect();
        assert_eq!(logged, [("tool_call", Some("read")), ("skill", Some("truesight"))]);
        assert_eq!(skill[1].content, "/home/me/.pi/agent/skills/truesight/SKILL.md");
        assert_eq!(document.len(), 1, "a SKILL.md outside a skills directory is an ordinary file");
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

    #[test]
    fn a_tool_result_has_an_outcome_only_when_pi_says_whether_it_was_an_error() {
        // Setup
        let records = [
            serde_json::json!({"type": "message", "message": {"role": "toolResult", "isError": false}}),
            serde_json::json!({"type": "message", "message": {"role": "toolResult", "isError": true}}),
            serde_json::json!({"type": "message", "message": {"role": "toolResult"}}),
        ];

        // Execute
        let outcomes: Vec<Option<ToolOutcome>> = records.iter().flat_map(events).map(|event| event.outcome).collect();

        // Assert
        assert_eq!(outcomes, [Some(ToolOutcome::Succeeded), Some(ToolOutcome::Failed), None]);
    }
}
