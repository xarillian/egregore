//! Harness-specific hook payload extraction and response formatting for Claude Code, Antigravity, and Pi.

use std::env;
use std::path::PathBuf;

use egregore_domain::hooks::{HarnessKind, HookEvent, HookVerdict};
use egregore_domain::output_filter::{append_footer, filter_shell_output};
use serde_json::{Value, json};

/// Formatted response for a harness lifecycle hook invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookReply {
    pub exit_code: u8,
    pub stdout: Option<String>,
    pub stderr: Option<String>,
}

/// Extracts the working directory from a harness hook JSON payload.
#[must_use]
pub fn extract_hook_directory(harness: HarnessKind, payload: &serde_json::Value) -> PathBuf {
    let candidate = match harness {
        HarnessKind::Claude => payload
            .get("cwd")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .or_else(|| env::var("CLAUDE_PROJECT_DIR").ok()),
        HarnessKind::Antigravity => {
            payload.get("cwd").and_then(serde_json::Value::as_str).map(str::to_owned).or_else(|| {
                payload
                    .get("workspacePaths")
                    .and_then(|v| v.get(0))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
        }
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

/// Formats `verdict` into the stdout/stderr text and exit code expected by `harness` for `event`. `filter` gives no
/// verdict, so its reply here is empty, which keeps the command's output; [`format_filter_reply`] answers it.
#[must_use]
pub fn format_hook_reply(harness: HarnessKind, event: HookEvent, verdict: &HookVerdict) -> HookReply {
    if event == HookEvent::Filter {
        return HookReply::empty();
    }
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

/// Returns the reply to a `filter` hook that replaces a shell command's output with its filtered copy. The reply is
/// empty, or `{}` on agy, when the payload is not a shell command's result or the filter changes nothing, so the
/// harness keeps the original.
#[must_use]
pub fn format_filter_reply(harness: HarnessKind, payload: &Value) -> HookReply {
    let stdout = match harness {
        HarnessKind::Claude => claude_filtered_response(payload).map(|response| {
            json!({ "hookSpecificOutput": { "hookEventName": "PostToolUse", "updatedToolOutput": response } })
                .to_string()
        }),
        HarnessKind::Antigravity => {
            let filtered =
                shell_text(payload, &["toolCall", "name"], "run_command", "result").and_then(filter_shell_output);
            let reply = filtered.map_or_else(|| json!({}), |output| json!({ "overwriteResult": output.with_footer() }));
            Some(reply.to_string())
        }
        HarnessKind::Pi => shell_text(payload, &["tool_name"], "bash", "output")
            .and_then(filter_shell_output)
            .map(|output| output.with_footer()),
    };
    HookReply { exit_code: 0, stdout, stderr: None }
}

/// Returns the `text` field of `payload` when the tool named at `name_path` is `tool`.
fn shell_text<'a>(payload: &'a Value, name_path: &[&str], tool: &str, text: &str) -> Option<&'a str> {
    let name = name_path.iter().try_fold(payload, |value, key| value.get(key))?;
    if name.as_str() != Some(tool) {
        return None;
    }
    payload.get(text).and_then(Value::as_str)
}

/// Returns Claude Code's `Bash` `tool_response` with `stdout` and `stderr` filtered and every other field kept, so the
/// replacement matches the tool's output shape. The footer goes at the end of `stdout`, or of `stderr` when
/// `stdout` is empty.
fn claude_filtered_response(payload: &Value) -> Option<Value> {
    if payload.get("tool_name").and_then(Value::as_str) != Some("Bash") {
        return None;
    }
    let response = payload.get("tool_response")?;
    if ["interrupted", "isImage"].iter().any(|flag| response.get(flag) == Some(&Value::Bool(true))) {
        return None;
    }
    let stdout = response.get("stdout")?.as_str()?;
    let stderr = response.get("stderr")?.as_str()?;
    let (filtered_stdout, filtered_stderr) = (filter_shell_output(stdout), filter_shell_output(stderr));
    if filtered_stdout.is_none() && filtered_stderr.is_none() {
        return None;
    }
    let removed: usize = [&filtered_stdout, &filtered_stderr].into_iter().flatten().map(|f| f.removed_lines()).sum();
    let mut stdout = filtered_stdout.map_or_else(|| stdout.to_owned(), |f| f.text().to_owned());
    let mut stderr = filtered_stderr.map_or_else(|| stderr.to_owned(), |f| f.text().to_owned());
    if stdout.is_empty() && !stderr.is_empty() {
        stderr = append_footer(&stderr, removed);
    } else {
        stdout = append_footer(&stdout, removed);
    }
    let mut updated = response.clone();
    updated["stdout"] = Value::String(stdout);
    updated["stderr"] = Value::String(stderr);
    Some(updated)
}

impl HookReply {
    /// Returns a reply that exits 0 and prints nothing.
    #[must_use]
    pub const fn empty() -> Self {
        Self { exit_code: 0, stdout: None, stderr: None }
    }
}

#[cfg(test)]
mod tests {
    use egregore_domain::hooks::{HarnessKind, HookEvent, HookVerdict};
    use serde_json::{Value, json};

    use super::{format_filter_reply, format_hook_reply};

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
        let reply = format_filter_reply(HarnessKind::Claude, &claude_payload("Bash", &response));

        // Assert
        let stdout: Value = serde_json::from_str(&reply.stdout.expect("a replacement")).expect("JSON");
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
        assert_eq!(reply.exit_code, 0);
    }

    #[test]
    fn claude_gets_the_footer_on_stderr_when_stdout_is_empty() {
        // Setup
        let response = json!({ "stdout": "", "stderr": PROGRESS, "interrupted": false, "isImage": false });

        // Execute
        let reply = format_filter_reply(HarnessKind::Claude, &claude_payload("Bash", &response));

        // Assert
        let stdout: Value = serde_json::from_str(&reply.stdout.expect("a replacement")).expect("JSON");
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
        let replies = payloads.map(|payload| format_filter_reply(HarnessKind::Claude, &payload).stdout);

        // Assert
        assert_eq!(replies, [None, None, None]);
    }

    #[test]
    fn antigravity_gets_the_filtered_result_as_its_only_key() {
        // Setup
        let payload: Value = serde_json::from_str(AGY_PAYLOAD).expect("fixture");

        // Execute
        let reply = format_filter_reply(HarnessKind::Antigravity, &payload);

        // Assert
        let expected = json!({
            "overwriteResult": "Command exited with code 0.\n\nCommand output:\n    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.31s\r\n[egregore filtered this output: removed 1 line]"
        });
        assert_eq!(reply.stdout, Some(expected.to_string()));
    }

    #[test]
    fn antigravity_gets_an_empty_object_for_another_tool() {
        // Setup
        let mut payload: Value = serde_json::from_str(AGY_PAYLOAD).expect("fixture");
        payload["toolCall"]["name"] = json!("view_file");

        // Execute
        let reply = format_filter_reply(HarnessKind::Antigravity, &payload);

        // Assert
        assert_eq!(reply.stdout.as_deref(), Some("{}"));
    }

    #[test]
    fn pi_gets_the_filtered_text_and_nothing_for_another_tool() {
        // Setup
        let bash = json!({ "tool_name": "bash", "output": PROGRESS, "cwd": "/work" });
        let read = json!({ "tool_name": "read", "output": PROGRESS, "cwd": "/work" });

        // Execute
        let replies = [bash, read].map(|payload| format_filter_reply(HarnessKind::Pi, &payload).stdout);

        // Assert
        assert_eq!(
            replies,
            [Some("    Finished `dev` profile\n[egregore filtered this output: removed 1 line]".to_owned()), None]
        );
    }

    #[test]
    fn a_verdict_for_filter_prints_nothing() {
        // Setup
        let verdict = HookVerdict::Allow;

        // Execute
        let replies = [HarnessKind::Claude, HarnessKind::Antigravity, HarnessKind::Pi]
            .map(|harness| format_hook_reply(harness, HookEvent::Filter, &verdict));

        // Assert
        assert!(replies.iter().all(|reply| *reply == super::HookReply::empty()));
    }
}
