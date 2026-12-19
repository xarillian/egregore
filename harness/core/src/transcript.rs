//! Normalized session transcript and hook-locator types shared across harness readers.

use std::path::PathBuf;

use crate::HarnessKind;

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
