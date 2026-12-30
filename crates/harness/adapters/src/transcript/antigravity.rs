//! Antigravity transcript parser, `.pbtxt` annotation title extractor, and hook adapter.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use egregore_harness_core::antigravity;
use egregore_harness_core::transcript::{HookSession, NormalizedEvent, RequestUsage, ToolOutcome, TranscriptSource};

use super::{skill_read, str_at, text_event, tokens_at};

/// Returns the session that a hook's `payload` describes. The transcript is the file itself, since `payload` names it
/// through the agent's environment directory, which changes between launches of one session. A transcript that does
/// not exist yet keeps the path that `payload` gives.
#[must_use]
pub fn from_hook(payload: &serde_json::Value) -> HookSession {
    let session_id = str_at(payload, "conversationId").to_owned();
    let root_session_id = match str_at(payload, "rootConversationId") {
        "" => session_id.clone(),
        root => root.to_owned(),
    };
    let raw_transcript = str_at(payload, "transcriptPath");
    let named = expand_tilde(raw_transcript);
    let transcript = fs::canonicalize(&named).unwrap_or(named);
    let cwd = antigravity::hook_cwd(payload)
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("."));
    HookSession { session_id, root_session_id, transcript, cwd }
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

/// Returns how the tool call of `step` ended, or `None` for a step that has not ended or was cancelled.
fn step_outcome(step: &serde_json::Value) -> Option<ToolOutcome> {
    let status = str_at(step, "status");
    let exit_code = step.get("exit_code").and_then(serde_json::Value::as_i64);
    if matches!(status, "ERROR" | "INVALID") || exit_code.is_some_and(|code| code != 0) {
        Some(ToolOutcome::Failed)
    } else {
        (status == "DONE").then_some(ToolOutcome::Succeeded)
    }
}

/// Returns the file a `read_file` call reads.
fn read_path(call: &serde_json::Value) -> Option<&str> {
    (str_at(call, "name") == "read_file").then(|| call.get("args")?.get("Path")?.as_str())?
}

#[must_use]
pub fn events(record: &serde_json::Value) -> Vec<NormalizedEvent> {
    let source = str_at(record, "source");
    if source != "USER_EXPLICIT" && source != "MODEL" {
        return Vec::new();
    }
    let at = str_at(record, "created_at");
    let rec_type = str_at(record, "type");
    let content = str_at(record, "content");
    let step_index = step_index(record);

    match rec_type {
        "USER_INPUT" => text_event("user", content, at),
        "PLANNER_RESPONSE" => {
            let mut out = text_event("assistant", content, at);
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
                        outcome: None,
                    });
                    out.extend(read_path(call).and_then(|path| skill_read(path, at)));
                }
            }
            out
        }
        _ => {
            let mut out = text_event("tool_result", content, at);
            let call_id = step_index.to_string();
            let outcome = step_outcome(record);
            for ev in &mut out {
                ev.call_id = Some(call_id.clone());
                ev.outcome = outcome;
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

/// Returns whether a tool call failed since the model last spoke, from the transcript a hook's `payload` names. A
/// session whose transcript does not exist yet has had no failure.
///
/// # Errors
///
/// Returns an error when the transcript exists and cannot be read.
pub fn tool_call_failed(payload: &serde_json::Value) -> io::Result<bool> {
    let transcript = match fs::read_to_string(from_hook(payload).transcript) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        read => read?,
    };
    Ok(transcript
        .lines()
        .rev()
        .map_while(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .take_while(|step| str_at(step, "type") != "PLANNER_RESPONSE")
        .any(|step| step_outcome(&step) == Some(ToolOutcome::Failed)))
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
    fn a_reply_and_its_tool_call_are_events_and_the_thinking_is_not() {
        // Setup
        let record = serde_json::json!({
            "step_index": 7,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "created_at": "2026-12-17T10:00:00Z",
            "thinking": "hmm",
            "content": "on it",
            "tool_calls": [{ "name": "Bash", "args": { "command": "ls" } }]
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
    fn reading_a_skills_file_is_a_skill_event_and_editing_it_is_not() {
        // Setup
        let args = serde_json::json!({ "Path": "/home/me/.gemini/config/skills/humanize/SKILL.md" });
        let record = serde_json::json!({
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "tool_calls": [{ "name": "read_file", "args": args }, { "name": "edit_file", "args": args }]
        });

        // Execute
        let events = events(&record);

        // Assert
        let logged: Vec<_> = events.iter().map(|event| (event.kind.as_str(), event.tool.as_deref())).collect();
        assert_eq!(
            logged,
            [("tool_call", Some("read_file")), ("skill", Some("humanize")), ("tool_call", Some("edit_file"))]
        );
    }

    /// Writes `steps` as a transcript and asks whether the hook that agy runs before its next model call sees a failure.
    fn failed_after(name: &str, steps: &[serde_json::Value]) -> bool {
        let transcript = std::env::temp_dir().join(format!("egregore-agy-{}-{name}.jsonl", std::process::id()));
        let lines: Vec<String> = steps.iter().map(ToString::to_string).collect();
        fs::write(&transcript, lines.join("\n")).expect("transcript");
        let failed = tool_call_failed(&serde_json::json!({ "transcriptPath": transcript })).expect("readable");
        drop(fs::remove_file(&transcript));
        failed
    }

    #[test]
    fn a_tool_error_or_a_failed_command_since_the_model_last_spoke_is_a_failed_call() {
        // Setup
        let spoke = serde_json::json!({ "type": "PLANNER_RESPONSE", "status": "DONE" });
        let tool_error = serde_json::json!({ "type": "GENERIC", "status": "ERROR", "error": "file does not exist" });
        let failed_command = serde_json::json!({ "type": "GENERIC", "status": "DONE", "exit_code": 2 });
        let passed_command = serde_json::json!({ "type": "GENERIC", "status": "DONE", "exit_code": 0 });

        // Execute
        let errored = failed_after("errored", &[spoke.clone(), tool_error.clone()]);
        let one_of_two = failed_after("one-of-two", &[spoke.clone(), failed_command.clone(), passed_command.clone()]);
        let recovered = failed_after("recovered", &[tool_error, failed_command, spoke, passed_command]);

        // Assert
        assert_eq!([errored, one_of_two, recovered], [true, true, false]);
    }

    #[test]
    fn a_missing_transcript_is_no_failed_call_and_an_unreadable_one_is_an_error() {
        let [missing, directory] = [Path::new("/nonexistent/transcript.jsonl").to_path_buf(), std::env::temp_dir()]
            .map(|path| tool_call_failed(&serde_json::json!({ "transcriptPath": path })));

        assert!(!missing.expect("no transcript yet"));
        assert!(directory.is_err());
    }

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

    #[test]
    fn a_tool_result_has_an_outcome_only_once_its_step_has_ended() {
        // Setup
        let steps = [("DONE", 0), ("DONE", 1), ("ERROR", 0), ("INVALID", 0), ("CANCELLED", 0)];
        let records = steps.map(|(status, exit_code)| {
            serde_json::json!({
                "step_index": 9,
                "source": "MODEL",
                "type": "RUN_COMMAND",
                "status": status,
                "exit_code": exit_code,
                "content": "ran"
            })
        });

        // Execute
        let outcomes: Vec<Option<ToolOutcome>> = records.iter().flat_map(events).map(|event| event.outcome).collect();

        // Assert
        let (succeeded, failed) = (Some(ToolOutcome::Succeeded), Some(ToolOutcome::Failed));
        assert_eq!(outcomes, [succeeded, failed, failed, failed, None]);
    }
}
