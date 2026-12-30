//! Normalized session transcript and hook-locator types shared across harness readers.

use std::path::PathBuf;

use crate::HarnessKind;

/// Session identity and transcript path extracted from hook JSON or environment variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookSession {
    pub session_id: String,
    /// The session that started this one as a subagent, or `session_id` itself when none did.
    pub root_session_id: String,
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
    /// How the call of a `tool_result` ended, or `None` for another kind and when the harness does not say.
    pub outcome: Option<ToolOutcome>,
}

/// How a tool call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolOutcome {
    Succeeded,
    Failed,
}

impl ToolOutcome {
    /// Returns the word the session log stores.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
        }
    }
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

#[cfg(test)]
mod tests {
    use super::ToolOutcome;

    #[test]
    fn the_session_log_stores_each_tool_outcome_as_its_own_word() {
        // Setup
        let outcomes = [ToolOutcome::Succeeded, ToolOutcome::Failed];

        // Execute
        let words = outcomes.map(ToolOutcome::as_str);

        // Assert
        assert_eq!(words, ["succeeded", "failed"]);
    }
}
