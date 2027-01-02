//! Harness-specific hook payload extraction and response formatting for Claude Code, Antigravity, and Pi.

use std::env;
use std::path::PathBuf;

use egregore_harness_core::{HarnessKind, HookEvent, HookReply, HookVerdict, antigravity};
use egregore_harness_env::output_filter::{FilteredOutput, filter_shell_output, filter_shell_streams, reads_files};
use serde_json::{Value, json};

/// Returns the working directory `payload` names, or `.` without one. Claude Code falls back to `CLAUDE_PROJECT_DIR`
/// first.
#[must_use]
pub fn extract_hook_directory(harness: HarnessKind, payload: &serde_json::Value) -> PathBuf {
    let candidate = match harness {
        HarnessKind::Claude => payload
            .get("cwd")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .or_else(|| env::var("CLAUDE_PROJECT_DIR").ok()),
        HarnessKind::Antigravity => antigravity::hook_cwd(payload).map(str::to_owned),
        HarnessKind::Pi => payload.get("cwd").and_then(serde_json::Value::as_str).map(str::to_owned),
    };
    candidate.filter(|s| !s.is_empty()).map_or_else(|| PathBuf::from("."), PathBuf::from)
}

/// Extracts the target file path from a harness guard hook JSON payload.
#[must_use]
pub fn extract_hook_target(harness: HarnessKind, payload: &serde_json::Value) -> Option<PathBuf> {
    let raw = match harness {
        HarnessKind::Claude => payload
            .get("tool_input")
            .and_then(|ti| ti.get("file_path").or_else(|| ti.get("path")))
            .and_then(serde_json::Value::as_str),
        HarnessKind::Antigravity => payload
            .get("toolCall")
            .and_then(|tc| tc.get("args"))
            .and_then(|args| args.get("Path").or_else(|| args.get("TargetFile")).or_else(|| args.get("path")))
            .and_then(serde_json::Value::as_str),
        HarnessKind::Pi => payload.get("path").and_then(serde_json::Value::as_str),
    };
    raw.filter(|s| !s.is_empty()).map(PathBuf::from)
}

/// Returns whether a stop hook payload indicates the agent was already sent back once.
#[must_use]
pub fn extract_already_sent_back(harness: HarnessKind, payload: &serde_json::Value) -> bool {
    match harness {
        HarnessKind::Claude => payload.get("stop_hook_active") == Some(&serde_json::Value::Bool(true)),
        HarnessKind::Antigravity => {
            let cont = payload.get("continuationActive") == Some(&serde_json::Value::Bool(true));
            let term = payload
                .get("terminationReason")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|r| r != "NO_TOOL_CALL");
            cont || term
        }
        HarnessKind::Pi => false,
    }
}

/// Formats `note` as text Claude Code adds to the session after a tool call fails.
#[must_use]
pub fn format_tool_failure_note(note: &str) -> String {
    json!({
        "hookSpecificOutput": {
            "hookEventName": "PostToolUseFailure",
            "additionalContext": note.trim_end(),
        }
    })
    .to_string()
}

/// Formats `verdict` into the stdout/stderr text and exit code expected by `harness` for `event`.
#[must_use]
pub fn format_hook_reply(harness: HarnessKind, event: HookEvent, verdict: &HookVerdict) -> HookReply {
    match harness {
        HarnessKind::Antigravity => {
            let json = match (verdict, event) {
                // agy reads an explicit allow as permission to skip its own checks, which no egregore hook may grant.
                (HookVerdict::Allow, HookEvent::Start | HookEvent::Guard | HookEvent::Secrets) => serde_json::json!({}),
                (HookVerdict::Refuse(reason), HookEvent::Start) => {
                    serde_json::json!({ "injectSteps": [{ "errorMessage": reason }] })
                }
                (HookVerdict::Allow, _) => serde_json::json!({ "decision": "allow" }),
                (HookVerdict::AllowWithNotice(notice), _) => {
                    serde_json::json!({ "decision": "allow", "reason": notice })
                }
                (HookVerdict::Refuse(reason), HookEvent::Stop) => {
                    serde_json::json!({ "decision": "continue", "reason": reason })
                }
                (HookVerdict::Refuse(reason), _) => {
                    serde_json::json!({ "decision": "deny", "reason": reason })
                }
            };
            HookReply { exit_code: 0, stdout: Some(json.to_string()), stderr: None }
        }
        HarnessKind::Claude | HarnessKind::Pi => match verdict {
            HookVerdict::Allow => HookReply { exit_code: 0, stdout: None, stderr: None },
            HookVerdict::AllowWithNotice(notice) => {
                HookReply { exit_code: 0, stdout: Some(notice.clone()), stderr: None }
            }
            HookVerdict::Refuse(reason) => HookReply { exit_code: 2, stdout: None, stderr: Some(reason.clone()) },
        },
    }
}

/// Returns what a `filter` hook prints to replace a shell command's output with its filtered copy. Returns `None`,
/// or `{}` on agy, when the payload is not a shell command's result, the command prints a file, or the filter
/// changes nothing, so the harness keeps the original.
#[must_use]
pub fn format_filter_reply(harness: HarnessKind, mut payload: Value) -> Option<String> {
    let (name_pointer, command_pointer) = match harness {
        HarnessKind::Claude => ("/tool_name", "/tool_input/command"),
        HarnessKind::Antigravity => ("/toolCall/name", "/toolCall/args/CommandLine"),
        HarnessKind::Pi => ("/tool_name", "/command"),
    };
    let reads_a_file = payload.pointer(command_pointer).and_then(Value::as_str).is_some_and(reads_files);
    if reads_a_file || payload.pointer(name_pointer).and_then(Value::as_str) != Some(harness.shell_tool()) {
        return (harness == HarnessKind::Antigravity).then(|| json!({}).to_string());
    }
    match harness {
        HarnessKind::Claude => {
            let response = claude_filtered_response(payload.get_mut("tool_response")?)?;
            Some(
                json!({ "hookSpecificOutput": { "hookEventName": "PostToolUse", "updatedToolOutput": response } })
                    .to_string(),
            )
        }
        HarnessKind::Antigravity => {
            let filtered = payload.get("result").and_then(Value::as_str).and_then(filter_shell_output);
            let reply = filtered.map_or_else(|| json!({}), |output| json!({ "overwriteResult": output.into_footed() }));
            Some(reply.to_string())
        }
        HarnessKind::Pi => {
            payload.get("output").and_then(Value::as_str).and_then(filter_shell_output).map(FilteredOutput::into_footed)
        }
    }
}

/// Returns Claude Code's `Bash` `response` with `stdout` and `stderr` filtered and every other field kept, so the
/// replacement matches the tool's output shape. Returns `None` for an interrupted command or an image.
fn claude_filtered_response(response: &mut Value) -> Option<Value> {
    if ["interrupted", "isImage"].iter().any(|flag| response.get(flag) == Some(&Value::Bool(true))) {
        return None;
    }
    let stream = |key: &str| response.get(key).and_then(Value::as_str);
    let (stdout, stderr) = filter_shell_streams(stream("stdout")?, stream("stderr")?)?;
    response["stdout"] = Value::String(stdout);
    response["stderr"] = Value::String(stderr);
    Some(response.take())
}

#[cfg(test)]
mod tests {
    use egregore_harness_core::{HarnessKind, HookEvent, HookVerdict};
    use serde_json::{Value, json};

    use super::{format_filter_reply, format_hook_reply, format_tool_failure_note};

    /// agy 1.5.32's `PostToolUse` input for `run_command`, captured from a live run, with paths shortened and the
    /// output changed to cargo's.
    const AGY_PAYLOAD: &str = r#"{"artifactDirectoryPath":"/home/u/.gemini/antigravity-cli/brain/8425f512","conversationId":"8425f512","cwd":"/work","error":"","hookEventName":"PostToolUse","lastUserInput":"Run the build","modelName":"gemini-4-hydrogen-medium","result":"Command exited with code 0.\n\nCommand output:\n   Compiling fx v0.1.0 (/work)\r\n    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.31s\r\n","rootConversationId":"8425f512","stepIdx":7,"toolCall":{"args":{"CommandLine":"cargo build","WaitMsBeforeAsync":5000,"toolSummary":"Build"},"id":"call_5756334249818662278","name":"run_command"},"transcriptPath":"/home/u/.gemini/antigravity-cli/brain/8425f512/.system_generated/logs/transcript_full.jsonl","workspacePaths":["/work"]}"#;

    const PROGRESS: &str = "   Compiling fx v0.1.0 (/work)\n    Finished `dev` profile\n";

    fn claude_payload(tool: &str, response: &Value) -> Value {
        json!({ "tool_name": tool, "tool_input": { "command": "cargo build" }, "tool_response": response })
    }

    fn antigravity_reply(event: HookEvent, verdict: &HookVerdict) -> String {
        format_hook_reply(HarnessKind::Antigravity, event, verdict).stdout.expect("agy always gets a reply")
    }

    #[test]
    fn claude_adds_a_note_to_the_session_after_a_failed_tool_call() {
        // Execute
        let reply: Value = serde_json::from_str(&format_tool_failure_note("Is this a snag?\n")).expect("JSON");

        // Assert
        let expected = json!({ "hookEventName": "PostToolUseFailure", "additionalContext": "Is this a snag?" });
        assert_eq!(reply["hookSpecificOutput"], expected);
    }

    #[test]
    fn antigravity_gets_no_decision_when_start_guard_or_secrets_allow() {
        // Setup
        let events = [HookEvent::Start, HookEvent::Guard, HookEvent::Secrets];

        // Execute
        let replies: Vec<String> =
            events.into_iter().map(|event| antigravity_reply(event, &HookVerdict::Allow)).collect();

        // Assert
        assert_eq!(replies, ["{}", "{}", "{}"]);
    }

    #[test]
    fn antigravity_is_denied_an_edit_the_guard_refuses() {
        // Setup
        let refusal = HookVerdict::Refuse("AGENTS.md is a guardrail file".to_owned());

        // Execute
        let reply = antigravity_reply(HookEvent::Guard, &refusal);

        // Assert
        assert_eq!(reply, r#"{"decision":"deny","reason":"AGENTS.md is a guardrail file"}"#);
    }

    #[test]
    fn antigravity_is_allowed_to_stop_explicitly() {
        // Setup
        let verdict = HookVerdict::Allow;

        // Execute
        let reply = antigravity_reply(HookEvent::Stop, &verdict);

        // Assert
        assert_eq!(reply, r#"{"decision":"allow"}"#);
    }

    #[test]
    fn claude_gets_its_bash_response_back_filtered_with_every_other_field_kept() {
        // Setup
        let response = json!({ "stdout": PROGRESS, "stderr": "", "interrupted": false, "isImage": false, "noOutputExpected": false });

        // Execute
        let reply = format_filter_reply(HarnessKind::Claude, claude_payload("Bash", &response));

        // Assert
        let stdout: Value = serde_json::from_str(&reply.expect("a replacement")).expect("JSON");
        assert_eq!(stdout["hookSpecificOutput"]["hookEventName"], "PostToolUse");
        assert_eq!(
            stdout["hookSpecificOutput"]["updatedToolOutput"],
            json!({
                "stdout": "    Finished `dev` profile\n[egregore filtered this output: removed 1 line]",
                "stderr": "",
                "interrupted": false,
                "isImage": false,
                "noOutputExpected": false,
            })
        );
    }

    #[test]
    fn claude_gets_the_footer_on_stderr_when_stdout_is_empty() {
        // Setup
        let response = json!({ "stdout": "", "stderr": PROGRESS, "interrupted": false, "isImage": false });

        // Execute
        let reply = format_filter_reply(HarnessKind::Claude, claude_payload("Bash", &response));

        // Assert
        let stdout: Value = serde_json::from_str(&reply.expect("a replacement")).expect("JSON");
        let updated = &stdout["hookSpecificOutput"]["updatedToolOutput"];
        assert_eq!(updated["stdout"], "");
        assert_eq!(updated["stderr"], "    Finished `dev` profile\n[egregore filtered this output: removed 1 line]");
    }

    #[test]
    fn claude_keeps_an_interrupted_command_a_non_bash_tool_and_unfilterable_output() {
        // Setup
        let interrupted = json!({ "stdout": PROGRESS, "stderr": "", "interrupted": true, "isImage": false });
        let plain = json!({ "stdout": "ok\n", "stderr": "", "interrupted": false, "isImage": false });
        let payloads = [
            claude_payload("Bash", &interrupted),
            claude_payload("Read", &json!({ "stdout": PROGRESS, "stderr": "" })),
            claude_payload("Bash", &plain),
        ];

        // Execute
        let replies = payloads.map(|payload| format_filter_reply(HarnessKind::Claude, payload));

        // Assert
        assert_eq!(replies, [None, None, None]);
    }

    #[test]
    fn antigravity_gets_the_filtered_result_as_its_only_key() {
        // Setup
        let payload: Value = serde_json::from_str(AGY_PAYLOAD).expect("fixture");

        // Execute
        let reply = format_filter_reply(HarnessKind::Antigravity, payload);

        // Assert
        let expected = json!({
            "overwriteResult": "Command exited with code 0.\n\nCommand output:\n    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.31s\r\n[egregore filtered this output: removed 1 line]"
        });
        assert_eq!(reply, Some(expected.to_string()));
    }

    #[test]
    fn antigravity_gets_an_empty_object_for_another_tool() {
        // Setup
        let mut payload: Value = serde_json::from_str(AGY_PAYLOAD).expect("fixture");
        payload["toolCall"]["name"] = json!("view_file");

        // Execute
        let reply = format_filter_reply(HarnessKind::Antigravity, payload);

        // Assert
        assert_eq!(reply.as_deref(), Some("{}"));
    }

    #[test]
    fn pi_gets_the_filtered_text_and_nothing_for_another_tool() {
        // Setup
        let bash = json!({ "tool_name": "bash", "output": PROGRESS, "cwd": "/work" });
        let read = json!({ "tool_name": "read", "output": PROGRESS, "cwd": "/work" });

        // Execute
        let replies = [bash, read].map(|payload| format_filter_reply(HarnessKind::Pi, payload));

        // Assert
        assert_eq!(
            replies,
            [Some("    Finished `dev` profile\n[egregore filtered this output: removed 1 line]".to_owned()), None]
        );
    }

    #[test]
    fn a_command_that_prints_a_file_keeps_its_output_on_every_harness() {
        // Setup
        let claude = json!({
            "tool_name": "Bash",
            "tool_input": { "command": "cat fixtures.rs" },
            "tool_response": { "stdout": PROGRESS, "stderr": "", "interrupted": false, "isImage": false }
        });
        let mut agy: Value = serde_json::from_str(AGY_PAYLOAD).expect("fixture");
        agy["toolCall"]["args"]["CommandLine"] = json!("cat fixtures.rs");
        let pi = json!({ "tool_name": "bash", "command": "cat fixtures.rs", "output": PROGRESS, "cwd": "/work" });

        // Execute
        let replies = [
            format_filter_reply(HarnessKind::Claude, claude),
            format_filter_reply(HarnessKind::Antigravity, agy),
            format_filter_reply(HarnessKind::Pi, pi),
        ];

        // Assert
        assert_eq!(replies, [None, Some("{}".to_owned()), None]);
    }
}
