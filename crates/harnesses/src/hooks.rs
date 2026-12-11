//! Harness-specific hook payload extraction and response formatting for Claude Code, Antigravity, and Pi.

use std::env;
use std::path::PathBuf;

use egregore_domain::hooks::{HarnessKind, HookEvent, HookVerdict};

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

#[cfg(test)]
mod tests {
    use egregore_domain::hooks::{HarnessKind, HookEvent, HookVerdict};

    use super::format_hook_reply;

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
}
