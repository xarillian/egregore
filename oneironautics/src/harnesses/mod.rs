//! Supported coding-agent harnesses and transcript normalization adapters.

pub mod antigravity;
pub mod claude;
pub mod pi;

use std::path::PathBuf;

/// Coding-agent harness supported by `oneironautics`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessKind {
    Claude,
    Pi,
    Antigravity,
}

impl HarnessKind {
    /// Returns the canonical database identifier string for this harness.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Pi => "pi",
            Self::Antigravity => "antigravity",
        }
    }

    /// Formats the harness-specific JSON or text response carrying `SessionStart` context.
    #[must_use]
    pub fn session_start_reply(self, context: &str) -> String {
        match self {
            Self::Claude => claude::session_start_reply(context),
            Self::Pi => pi::session_start_reply(context),
            Self::Antigravity => antigravity::session_start_reply(context),
        }
    }

    /// Formats the harness-specific acknowledgement response for `ingest` hooks.
    #[must_use]
    pub fn quiet_reply(self, payload: &serde_json::Value) -> String {
        match self {
            Self::Claude => claude::quiet_reply(payload),
            Self::Pi => pi::quiet_reply(payload),
            Self::Antigravity => antigravity::quiet_reply(payload),
        }
    }

    /// Parses hook JSON payload fields into normalized session locator inputs.
    #[must_use]
    pub fn from_hook(self, payload: &serde_json::Value) -> HookSession {
        match self {
            Self::Claude => claude::from_hook(payload),
            Self::Pi => pi::from_hook(payload),
            Self::Antigravity => antigravity::from_hook(payload),
        }
    }

    /// Lists all transcript files belonging to `session_id` (including Claude subagent logs).
    #[must_use]
    pub fn sources(
        self,
        transcript: &std::path::Path,
        session_id: &str,
        is_logged: &dyn Fn(&std::path::Path) -> bool,
    ) -> Vec<TranscriptSource> {
        match self {
            Self::Claude => claude::sources(transcript, session_id),
            Self::Pi => pi::sources(transcript, session_id),
            Self::Antigravity => antigravity::sources(transcript, session_id, is_logged),
        }
    }

    /// Extracts normalized events from a single parsed JSONL transcript record.
    #[must_use]
    pub fn events(self, record: &serde_json::Value) -> Vec<NormalizedEvent> {
        match self {
            Self::Claude => claude::events(record),
            Self::Pi => pi::events(record),
            Self::Antigravity => antigravity::events(record),
        }
    }

    /// Extracts the token usage of one model request from a single parsed JSONL transcript record.
    #[must_use]
    pub fn usage(self, record: &serde_json::Value) -> Option<RequestUsage> {
        match self {
            Self::Claude => claude::usage(record),
            Self::Pi => pi::usage(record),
            Self::Antigravity => antigravity::usage(record),
        }
    }

    /// Checks whether `records` hold the harness's own marker of an aeon session.
    ///
    /// Only Claude Code writes one: an `agent-name` record naming `aeon`, legacy `egregore-aeon`, or legacy
    /// `egregore-demiurge`.
    #[must_use]
    pub fn names_aeon(self, records: &[serde_json::Value]) -> bool {
        match self {
            Self::Claude => records.iter().any(claude::names_aeon),
            Self::Pi | Self::Antigravity => false,
        }
    }

    /// Extracts an updated session title from newly read transcript records or sidecar annotations.
    #[must_use]
    pub fn title(self, records: &[serde_json::Value], source: &TranscriptSource) -> Option<String> {
        match self {
            Self::Claude => claude::title(records),
            Self::Pi => pi::title(records),
            Self::Antigravity => antigravity::title(source),
        }
    }
}

/// Session identity and transcript path extracted from hook JSON or environment variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookSession {
    pub session_id: String,
    pub transcript: PathBuf,
    pub cwd: PathBuf,
}

/// Active session discovered from environment variables when running CLI queries inside a harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveEnvSession {
    pub harness: HarnessKind,
    pub session_id: String,
    pub transcript: PathBuf,
}

/// Single JSONL source file feeding events for a parent or subagent session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptSource {
    pub file: PathBuf,
    pub session_id: String,
    pub parent_session_id: Option<String>,
}

/// Harness-independent event persisted into `events`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedEvent {
    pub kind: String,
    pub tool: Option<String>,
    pub call_id: Option<String>,
    pub content: String,
    pub at: String,
}

/// Token counts of one model request, persisted into `requests`.
///
/// `input_tokens` is always the uncached part of the prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestUsage {
    pub key: String,
    pub at: String,
    pub model: String,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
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
    }]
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

/// Returns the token count at `field` of `value`, or 0 when it is missing.
pub(crate) fn tokens_at(value: &serde_json::Value, field: &str) -> u64 {
    value.get(field).and_then(serde_json::Value::as_u64).unwrap_or(0)
}
