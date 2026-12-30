//! Claude Code transcript parser and hook formatting adapter.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use egregore_harness_core::transcript::{HookSession, NormalizedEvent, RequestUsage, ToolOutcome, TranscriptSource};

use super::activity::unless_missing;
use super::{last_title, str_at, text_event, text_of_value, tokens_at};

/// Model name Claude Code gives to messages it writes itself, which are not model requests.
const SYNTHETIC_MODEL: &str = "<synthetic>";

/// Agent name Claude Code records for the aeon, set by `--name` at launch.
const AEON_AGENT_NAME: &str = "aeon";

/// Previous agent names kept for recognizing older aeon and demiurge transcripts.
const LEGACY_AEON_AGENT_NAME: &str = "egregore-aeon";
const LEGACY_DEMIURGE_AGENT_NAME: &str = "egregore-demiurge";

/// Returns the session that a hook's `payload` describes. A subagent's payload names the session that started it.
#[must_use]
pub fn from_hook(payload: &serde_json::Value) -> HookSession {
    let session_id = str_at(payload, "session_id").to_owned();
    let transcript = str_at(payload, "transcript_path");
    let cwd = payload.get("cwd").and_then(serde_json::Value::as_str).unwrap_or(".");
    HookSession {
        root_session_id: session_id.clone(),
        session_id,
        transcript: PathBuf::from(transcript),
        cwd: PathBuf::from(cwd),
    }
}

#[must_use]
pub fn current_from_env() -> Option<(String, PathBuf)> {
    let session_id = std::env::var("CLAUDE_CODE_SESSION_ID").ok().filter(|s| !s.is_empty())?;
    let home = std::env::var_os("HOME")?;
    let projects_dir = PathBuf::from(home).join(".claude").join("projects");
    let entries = fs::read_dir(projects_dir).ok()?;
    let target_name = format!("{session_id}.jsonl");
    for entry in entries.flatten() {
        let candidate = entry.path().join(&target_name);
        if candidate.is_file() {
            return Some((session_id, candidate));
        }
    }
    None
}

#[must_use]
pub fn sources(transcript: &Path, session_id: &str) -> Vec<TranscriptSource> {
    let mut out = vec![TranscriptSource {
        file: transcript.to_path_buf(),
        session_id: session_id.to_owned(),
        parent_session_id: None,
    }];

    if let Some(parent_dir) = transcript.parent() {
        let subagents_dir = parent_dir.join(session_id).join("subagents");
        if let Ok(entries) = fs::read_dir(subagents_dir) {
            let mut sub_files: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jsonl"))
                .collect();
            sub_files.sort();
            for file in sub_files {
                let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("subagent");
                out.push(TranscriptSource {
                    file: file.clone(),
                    session_id: format!("{session_id}/{stem}"),
                    parent_session_id: Some(session_id.to_owned()),
                });
            }
        }
    }
    out
}

/// Adds the transcript of each subagent of the session at `transcript` to `paths`, including the agents of a workflow,
/// which [`sources`] leaves out.
pub(super) fn add_subagent_transcripts(
    transcript: &Path,
    session_id: &str,
    paths: &mut Vec<PathBuf>,
) -> io::Result<()> {
    let Some(project) = transcript.parent() else {
        return Ok(());
    };
    add_jsonl_files(&project.join(session_id).join("subagents"), paths)
}

/// Adds each `.jsonl` file below `dir` to `files`, at any depth, since the agents of a workflow write to
/// `workflows/<id>/`. It follows no symbolic link to a directory, which could lead back to `dir`.
fn add_jsonl_files(dir: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    let Some(entries) = unless_missing(fs::read_dir(dir))? else {
        return Ok(());
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            add_jsonl_files(&path, files)?;
        } else if path.extension().is_some_and(|extension| extension == "jsonl") {
            files.push(path);
        }
    }
    Ok(())
}

#[must_use]
pub fn events(record: &serde_json::Value) -> Vec<NormalizedEvent> {
    let rec_type = str_at(record, "type");
    let at = str_at(record, "timestamp");

    if rec_type == "attachment" {
        return queued_prompt(record, at);
    }
    if rec_type != "user" && rec_type != "assistant" {
        return Vec::new();
    }
    if record.get("isCompactSummary").and_then(serde_json::Value::as_bool) == Some(true)
        || record.get("isVirtual").and_then(serde_json::Value::as_bool) == Some(true)
    {
        return Vec::new();
    }

    let Some(msg) = record.get("message") else {
        return Vec::new();
    };
    let role = str_at(msg, "role");
    let origin = if record.get("isMeta").and_then(serde_json::Value::as_bool) == Some(true) {
        MessageOrigin::Meta
    } else {
        MessageOrigin::Normal
    };

    let Some(content) = msg.get("content") else {
        return Vec::new();
    };
    if let Some(text) = content.as_str() {
        return spoken_text(role, origin, text, at);
    }
    let Some(blocks) = content.as_array() else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for block in blocks {
        let block_type = str_at(block, "type");
        match block_type {
            "text" => {
                let text = str_at(block, "text");
                out.extend(spoken_text(role, origin, text, at));
            }
            "tool_use" => {
                let name = block.get("name").and_then(serde_json::Value::as_str).map(str::to_owned);
                let id = block.get("id").and_then(serde_json::Value::as_str).map(str::to_owned);
                let input = block.get("input").and_then(|v| serde_json::to_string(v).ok()).unwrap_or_default();
                out.push(NormalizedEvent {
                    kind: "tool_call".to_owned(),
                    tool: name,
                    call_id: id,
                    content: input,
                    at: at.to_owned(),
                    outcome: None,
                });
            }
            "tool_result" => {
                let call_id = block.get("tool_use_id").and_then(serde_json::Value::as_str).map(str::to_owned);
                let text = block.get("content").map(text_of_value).unwrap_or_default();
                out.push(NormalizedEvent {
                    kind: "tool_result".to_owned(),
                    tool: None,
                    call_id,
                    content: text,
                    at: at.to_owned(),
                    outcome: Some(outcome(block)),
                });
            }
            _ => {}
        }
    }
    out
}

/// Returns how the call of a `tool_result` block ended. Claude Code leaves `is_error` out of a result that succeeded.
fn outcome(block: &serde_json::Value) -> ToolOutcome {
    let failed = block.get("is_error").and_then(serde_json::Value::as_bool) == Some(true);
    if failed { ToolOutcome::Failed } else { ToolOutcome::Succeeded }
}

#[derive(Clone, Copy)]
enum MessageOrigin {
    Normal,
    Meta,
}

fn spoken_text(role: &str, origin: MessageOrigin, text: &str, at: &str) -> Vec<NormalizedEvent> {
    if matches!(origin, MessageOrigin::Normal) {
        return text_event(role, text, at);
    }
    if let Some(rest) = text.strip_prefix("Base directory for this skill: ") {
        let first_line = rest.lines().next().unwrap_or(rest).trim();
        let skill_name = Path::new(first_line).file_name().and_then(|s| s.to_str()).unwrap_or(first_line);
        return vec![NormalizedEvent {
            kind: "skill".to_owned(),
            tool: Some(skill_name.to_owned()),
            call_id: None,
            content: text.to_owned(),
            at: at.to_owned(),
            outcome: None,
        }];
    }
    text_event("harness", text, at)
}

fn queued_prompt(record: &serde_json::Value, at: &str) -> Vec<NormalizedEvent> {
    let Some(attachment) = record.get("attachment") else {
        return Vec::new();
    };
    if attachment.get("type").and_then(serde_json::Value::as_str) != Some("queued_command") {
        return Vec::new();
    }
    let is_human =
        attachment.get("origin").and_then(|o| o.get("kind")).and_then(serde_json::Value::as_str) == Some("human");
    if !is_human {
        return Vec::new();
    }
    let prompt_text = attachment.get("prompt").map(text_of_value).unwrap_or_default();
    text_event("user", &prompt_text, at)
}

/// Returns the usage of an `assistant` record, keyed by `message.id`.
///
/// Claude Code writes one response on several lines that share a `message.id` and repeat its usage,
/// so the key lets storage keep one row per response.
#[must_use]
pub fn usage(record: &serde_json::Value) -> Option<RequestUsage> {
    if str_at(record, "type") != "assistant" {
        return None;
    }
    let msg = record.get("message")?;
    let usage = msg.get("usage")?;
    let model = str_at(msg, "model");
    if model == SYNTHETIC_MODEL {
        return None;
    }
    Some(RequestUsage {
        key: str_at(msg, "id").to_owned(),
        at: str_at(record, "timestamp").to_owned(),
        model: model.to_owned(),
        input_tokens: tokens_at(usage, "input_tokens"),
        cache_read_tokens: tokens_at(usage, "cache_read_input_tokens"),
        cache_write_tokens: tokens_at(usage, "cache_creation_input_tokens"),
        output_tokens: tokens_at(usage, "output_tokens"),
    })
}

/// Checks whether `record` is the `agent-name` record Claude Code writes for the aeon or a legacy demiurge.
#[must_use]
pub fn names_aeon(record: &serde_json::Value) -> bool {
    str_at(record, "type") == "agent-name"
        && matches!(str_at(record, "agentName"), AEON_AGENT_NAME | LEGACY_AEON_AGENT_NAME | LEGACY_DEMIURGE_AGENT_NAME)
}

#[must_use]
pub fn title(records: &[serde_json::Value]) -> Option<String> {
    last_title(records, "custom-title", "customTitle")
}

#[must_use]
pub fn session_start_reply(context: &str) -> String {
    serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "SessionStart",
            "additionalContext": context,
        }
    })
    .to_string()
}

#[must_use]
pub fn quiet_reply(_payload: &serde_json::Value) -> String {
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_and_its_tool_call_are_events_and_the_thinking_is_not() {
        // Setup
        let record = serde_json::json!({
            "type": "assistant",
            "timestamp": "2026-12-17T10:00:00Z",
            "message": { "role": "assistant", "content": [
                { "type": "thinking", "thinking": "hmm" },
                { "type": "text", "text": "on it" },
                { "type": "tool_use", "id": "8", "name": "Bash", "input": { "command": "ls" } }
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
    fn usage_maps_claude_cache_fields() {
        // Setup
        let record = serde_json::json!({
            "type": "assistant",
            "timestamp": "2026-12-17T10:00:00Z",
            "message": {
                "id": "msg_1",
                "model": "claude-opus-5-5",
                "usage": {
                    "input_tokens": 3,
                    "cache_creation_input_tokens": 200,
                    "cache_read_input_tokens": 30000,
                    "output_tokens": 45
                }
            }
        });

        // Execute
        let usage = usage(&record);

        // Assert
        assert_eq!(
            usage,
            Some(RequestUsage {
                key: "msg_1".to_owned(),
                at: "2026-12-17T10:00:00Z".to_owned(),
                model: "claude-opus-5-5".to_owned(),
                input_tokens: 3,
                cache_read_tokens: 30000,
                cache_write_tokens: 200,
                output_tokens: 45,
            })
        );
    }

    #[test]
    fn usage_skips_synthetic_and_user_records() {
        // Setup
        let synthetic = serde_json::json!({
            "type": "assistant",
            "message": {"id": "msg_2", "model": "<synthetic>", "usage": {"input_tokens": 0, "output_tokens": 0}}
        });
        let user = serde_json::json!({
            "type": "user",
            "message": {"id": "msg_3", "model": "claude-opus-5-5", "usage": {"input_tokens": 9}}
        });

        // Execute
        let found = (usage(&synthetic), usage(&user));

        // Assert
        assert_eq!(found, (None, None));
    }

    #[test]
    fn names_aeon_matches_aeon_and_legacy_demiurge_agent_names() {
        // Setup
        let aeon = serde_json::json!({"type": "agent-name", "agentName": "aeon"});
        let legacy_aeon = serde_json::json!({"type": "agent-name", "agentName": "egregore-aeon"});
        let legacy = serde_json::json!({"type": "agent-name", "agentName": "egregore-demiurge"});
        let other = serde_json::json!({"type": "agent-name", "agentName": "(#415) Record token usage"});

        // Execute
        let found = (names_aeon(&aeon), names_aeon(&legacy_aeon), names_aeon(&legacy), names_aeon(&other));

        // Assert
        assert_eq!(found, (true, true, true, false));
    }

    #[test]
    fn a_tool_result_failed_only_when_claude_code_marks_it_as_an_error() {
        // Setup
        let record = serde_json::json!({
            "type": "user",
            "timestamp": "2026-12-17T10:00:00Z",
            "message": { "role": "user", "content": [
                { "type": "tool_result", "tool_use_id": "8", "content": "ran" },
                { "type": "tool_result", "tool_use_id": "9", "content": "ran", "is_error": false },
                { "type": "tool_result", "tool_use_id": "10", "content": "exit 1", "is_error": true }
            ] }
        });

        // Execute
        let outcomes: Vec<Option<ToolOutcome>> = events(&record).iter().map(|event| event.outcome).collect();

        // Assert
        let (succeeded, failed) = (Some(ToolOutcome::Succeeded), Some(ToolOutcome::Failed));
        assert_eq!(outcomes, [succeeded, succeeded, failed]);
    }
}
