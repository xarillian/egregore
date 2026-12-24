//! Bidirectional line-delimited JSON worker specification, event model, and codec contract for
//! daemon-owned `on_demand` persistent agents.

use std::fmt;
use std::path::PathBuf;

use crate::HarnessKind;
use crate::environment::EnvironmentSpec;

/// Native harness tool and network confinement requested for a stdio worker.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StdioConfinement {
    /// Standard tool set and network behavior.
    #[default]
    Standard,
    /// Restricts harness built-in tools to read-only inspection where supported.
    ReadOnly,
    /// Disables startup network operations where supported.
    Offline,
    /// Combines read-only tool restrictions and offline mode where supported.
    ReadOnlyOffline,
}

impl StdioConfinement {
    /// Returns whether read-only tool confinement is active.
    #[must_use]
    pub const fn is_read_only(self) -> bool {
        matches!(self, Self::ReadOnly | Self::ReadOnlyOffline)
    }

    /// Returns whether offline startup confinement is active.
    #[must_use]
    pub const fn is_offline(self) -> bool {
        matches!(self, Self::Offline | Self::ReadOnlyOffline)
    }
}

/// Complete specification for launching a persistent agent harness over stdio NDJSON.
#[derive(Debug, Clone, PartialEq)]
pub struct StdioLaunchSpec {
    pub harness: HarnessKind,
    pub model: String,
    pub effort: String,
    pub mode: Option<String>,
    pub cwd: PathBuf,
    pub system_prompt: Option<String>,
    pub environment: EnvironmentSpec,
    pub resume_session_id: Option<String>,
    pub session_dir: Option<PathBuf>,
    pub max_budget_usd: Option<f64>,
    pub max_turn_secs: Option<u64>,
    pub confinement: StdioConfinement,
}

/// Token consumption reported by a harness turn or intermediate assistant message.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TurnUsage {
    pub input_tokens: u64,
    pub cache_creation_tokens: u64,
    pub cache_read_tokens: u64,
    pub output_tokens: u64,
    pub thinking_tokens: u64,
}

impl TurnUsage {
    /// Returns the estimated context window occupancy for this usage sample.
    #[must_use]
    pub const fn context_tokens(self) -> u64 {
        self.input_tokens
            .saturating_add(self.cache_creation_tokens)
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.output_tokens)
    }

    /// Returns whether all token counters are zero.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.input_tokens == 0
            && self.cache_creation_tokens == 0
            && self.cache_read_tokens == 0
            && self.output_tokens == 0
            && self.thinking_tokens == 0
    }
}

/// Final completion status of one stdio worker turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnOutcome {
    /// Turn completed without error.
    Success,
    /// Turn ended with an operational or harness error.
    Error,
    /// Turn was halted or rejected by a provider usage or rate limit.
    RateLimited,
}

/// Structured event decoded from one stdout NDJSON frame of a stdio worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerEvent {
    /// Harness initialized or resumed a concrete session identifier.
    SessionStarted { session_id: String },
    /// Harness began processing a user turn.
    TurnStarted,
    /// Incremental or full assistant text emitted during the turn.
    TextDelta { text: String },
    /// Assistant invoked a named tool.
    ToolCall { name: String },
    /// Intermediate or final token usage sample.
    Usage { usage: TurnUsage },
    /// Provider rate limit warning or denial observed on the stream.
    RateLimited { resets_at: Option<u64>, detail: String },
    /// Turn finished with final assistant text, usage, cost, and outcome.
    TurnCompleted {
        session_id: Option<String>,
        final_text: String,
        usage: TurnUsage,
        cost_microusd: u64,
        outcome: TurnOutcome,
        error_text: Option<String>,
    },
}

/// Wire-protocol codec translating prompts and stdout NDJSON lines for one harness.
pub trait StdioCodec: fmt::Debug + Send + Sync {
    /// Returns the harness this codec speaks to.
    fn harness(&self) -> HarnessKind;

    /// Returns an optional NDJSON line sent immediately after spawn to discover session state.
    fn initial_handshake(&self) -> Option<String> {
        None
    }

    /// Encodes one user turn prompt as a single NDJSON line without trailing newline.
    fn encode_turn(&self, prompt: &str) -> String;

    /// Returns an optional NDJSON line asking the harness to abort the active turn.
    fn encode_abort(&self) -> Option<String> {
        None
    }

    /// Decodes one stdout line into zero or more structured [`WorkerEvent`] values.
    fn decode_line(&self, line: &str) -> Vec<WorkerEvent>;
}
