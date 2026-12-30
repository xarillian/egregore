//! Supported coding-agent harness transcript normalization adapters and hook reply formatters.

pub mod activity;
pub mod antigravity;
pub mod claude;
pub mod pi;

use std::path::Path;

use egregore_harness_core::HarnessKind;
use egregore_harness_core::transcript::{
    ActiveEnvSession, HookSession, NormalizedEvent, RequestUsage, TranscriptSource,
};

/// Formats the harness-specific JSON or text response carrying `SessionStart` context.
#[must_use]
pub fn session_start_reply(harness: HarnessKind, context: &str) -> String {
    match harness {
        HarnessKind::Claude => claude::session_start_reply(context),
        HarnessKind::Pi => pi::session_start_reply(context),
        HarnessKind::Antigravity => antigravity::session_start_reply(context),
    }
}

/// Formats the harness-specific acknowledgement response for `ingest` hooks.
#[must_use]
pub fn quiet_reply(harness: HarnessKind, payload: &serde_json::Value) -> String {
    match harness {
        HarnessKind::Claude => claude::quiet_reply(payload),
        HarnessKind::Pi => pi::quiet_reply(payload),
        HarnessKind::Antigravity => antigravity::quiet_reply(payload),
    }
}

/// Parses hook JSON payload fields into normalized session locator inputs. Pi's payload comes from Egregore's own
/// extension, which sends Claude Code's shape.
#[must_use]
pub fn from_hook(harness: HarnessKind, payload: &serde_json::Value) -> HookSession {
    match harness {
        HarnessKind::Claude | HarnessKind::Pi => claude::from_hook(payload),
        HarnessKind::Antigravity => antigravity::from_hook(payload),
    }
}

/// Lists all transcript files belonging to `session_id` (including Claude subagent logs).
#[must_use]
pub fn sources(
    harness: HarnessKind,
    transcript: &Path,
    session_id: &str,
    is_logged: &dyn Fn(&Path) -> bool,
) -> Vec<TranscriptSource> {
    match harness {
        HarnessKind::Claude => claude::sources(transcript, session_id),
        HarnessKind::Pi => pi::sources(transcript, session_id),
        HarnessKind::Antigravity => antigravity::sources(transcript, session_id, is_logged),
    }
}

/// Extracts normalized events from a single parsed JSONL transcript record.
#[must_use]
pub fn events(harness: HarnessKind, record: &serde_json::Value) -> Vec<NormalizedEvent> {
    match harness {
        HarnessKind::Claude => claude::events(record),
        HarnessKind::Pi => pi::events(record),
        HarnessKind::Antigravity => antigravity::events(record),
    }
}

/// Extracts the token usage of one model request from a single parsed JSONL transcript record.
#[must_use]
pub fn usage(harness: HarnessKind, record: &serde_json::Value) -> Option<RequestUsage> {
    match harness {
        HarnessKind::Claude => claude::usage(record),
        HarnessKind::Pi => pi::usage(record),
        HarnessKind::Antigravity => antigravity::usage(record),
    }
}

/// Checks whether `records` hold the harness's own marker of an aeon session.
///
/// Only Claude Code writes one: an `agent-name` record naming `aeon`, legacy `egregore-aeon`, or legacy
/// `egregore-demiurge`.
#[must_use]
pub fn names_aeon(harness: HarnessKind, records: &[serde_json::Value]) -> bool {
    match harness {
        HarnessKind::Claude => records.iter().any(claude::names_aeon),
        HarnessKind::Pi | HarnessKind::Antigravity => false,
    }
}

/// Extracts an updated session title from newly read transcript records or sidecar annotations.
#[must_use]
pub fn title(harness: HarnessKind, records: &[serde_json::Value], source: &TranscriptSource) -> Option<String> {
    match harness {
        HarnessKind::Claude => claude::title(records),
        HarnessKind::Pi => pi::title(records),
        HarnessKind::Antigravity => antigravity::title(source),
    }
}

/// Discovers the currently active harness session from environment variables, if any.
#[must_use]
pub fn current_session_from_env() -> Option<ActiveEnvSession> {
    if let Some((session_id, transcript)) = claude::current_from_env() {
        return Some(ActiveEnvSession { harness: HarnessKind::Claude, session_id, transcript });
    }
    if let Some((session_id, transcript)) = pi::current_from_env() {
        return Some(ActiveEnvSession { harness: HarnessKind::Pi, session_id, transcript });
    }
    None
}

pub(crate) fn text_event(kind: &str, content: &str, at: &str) -> Vec<NormalizedEvent> {
    if content.is_empty() {
        return Vec::new();
    }
    vec![NormalizedEvent {
        kind: kind.to_owned(),
        tool: None,
        call_id: None,
        content: content.to_owned(),
        at: at.to_owned(),
        outcome: None,
    }]
}

/// Returns a `skill` event when the file read at `path` is a skill's `SKILL.md`. Pi and Antigravity load a skill by
/// reading its file, while Claude Code injects the text itself.
pub(crate) fn skill_read(path: &str, at: &str) -> Option<NormalizedEvent> {
    let skill = Path::new(path.strip_suffix("/SKILL.md")?);
    if skill.parent()?.file_name()? != "skills" {
        return None;
    }
    Some(NormalizedEvent {
        kind: "skill".to_owned(),
        tool: Some(skill.file_name()?.to_str()?.to_owned()),
        call_id: None,
        content: path.to_owned(),
        at: at.to_owned(),
        outcome: None,
    })
}

pub(crate) fn text_of_value(value: &serde_json::Value) -> String {
    if let Some(s) = value.as_str() {
        return s.to_owned();
    }
    let Some(arr) = value.as_array() else {
        return String::new();
    };
    let mut parts = Vec::new();
    for item in arr {
        if item.get("type").and_then(serde_json::Value::as_str) == Some("text")
            && let Some(text) = item.get("text").and_then(serde_json::Value::as_str)
        {
            parts.push(text.to_owned());
        }
    }
    parts.join("\n")
}

/// Returns the string at `field` of `value`, or an empty string when it is missing.
pub(crate) fn str_at<'a>(value: &'a serde_json::Value, field: &str) -> &'a str {
    value.get(field).and_then(serde_json::Value::as_str).unwrap_or("")
}

/// Returns the trimmed, non-blank `field` of the last record in `records` whose `type` is `record_type`.
pub(crate) fn last_title(records: &[serde_json::Value], record_type: &str, field: &str) -> Option<String> {
    records
        .iter()
        .rev()
        .filter(|record| str_at(record, "type") == record_type)
        .map(|record| str_at(record, field).trim())
        .find(|title| !title.is_empty())
        .map(str::to_owned)
}

/// Returns the token count at `field` of `value`, or 0 when it is missing.
pub(crate) fn tokens_at(value: &serde_json::Value, field: &str) -> u64 {
    value.get(field).and_then(serde_json::Value::as_u64).unwrap_or(0)
}
