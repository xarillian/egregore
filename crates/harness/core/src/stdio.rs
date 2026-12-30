//! Bidirectional line-delimited JSON worker specification, event model, and codec contract for
//! daemon-owned `on_demand` persistent agents.

use std::fmt;
use std::path::PathBuf;

use egregore_contracts::usage::AllowanceLimit;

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
    /// The machine config stopped the turn before the harness received its prompt, so the session is intact.
    Refused,
}

/// Structured event decoded from one stdout NDJSON frame of a stdio worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerEvent {
    /// Harness initialized or resumed a concrete session identifier.
    SessionStarted { session_id: String },
    /// Harness named the model that the session runs.
    ModelStarted { model: String },
    /// Harness reported the context window of `model`, which may also be one that only a subagent runs.
    ContextWindow { model: String, tokens: u64 },
    /// Harness began processing a user turn.
    TurnStarted,
    /// Incremental or full assistant text emitted during the turn.
    TextDelta { text: String },
    /// Assistant invoked a named tool.
    ToolCall { name: String },
    /// Intermediate or final token usage sample.
    Usage { usage: TurnUsage },
    /// Harness reported how much of its allowance is used.
    AllowanceRead { limits: Vec<AllowanceLimit> },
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

#[cfg(test)]
mod tests {
    use super::{StdioCodec, StdioConfinement, TurnUsage, WorkerEvent};
    use crate::HarnessKind;

    #[derive(Debug)]
    struct MinimalCodec;

    impl StdioCodec for MinimalCodec {
        fn harness(&self) -> HarnessKind {
            HarnessKind::Claude
        }
        fn encode_turn(&self, prompt: &str) -> String {
            prompt.to_owned()
        }
        fn decode_line(&self, _line: &str) -> Vec<WorkerEvent> {
            Vec::new()
        }
    }

    #[test]
    fn confinement_helpers_distinguish_read_only_and_offline_modes() {
        // Setup / Execute / Assert
        assert!(!StdioConfinement::Standard.is_read_only());
        assert!(!StdioConfinement::Standard.is_offline());
        assert!(StdioConfinement::ReadOnly.is_read_only());
        assert!(!StdioConfinement::ReadOnly.is_offline());
        assert!(!StdioConfinement::Offline.is_read_only());
        assert!(StdioConfinement::Offline.is_offline());
        assert!(StdioConfinement::ReadOnlyOffline.is_read_only());
        assert!(StdioConfinement::ReadOnlyOffline.is_offline());
    }

    #[test]
    fn turn_usage_computes_context_tokens_and_checks_every_field_for_emptiness() {
        // Setup
        let empty = TurnUsage::default();
        let populated = TurnUsage {
            input_tokens: 100,
            cache_creation_tokens: 20,
            cache_read_tokens: 300,
            output_tokens: 40,
            thinking_tokens: 15,
        };

        // Execute / Assert
        assert!(empty.is_empty());
        assert_eq!(empty.context_tokens(), 0);
        assert_eq!(populated.context_tokens(), 460);
        assert!(!TurnUsage { input_tokens: 1, ..empty }.is_empty());
        assert!(!TurnUsage { cache_creation_tokens: 1, ..empty }.is_empty());
        assert!(!TurnUsage { cache_read_tokens: 1, ..empty }.is_empty());
        assert!(!TurnUsage { output_tokens: 1, ..empty }.is_empty());
        assert!(!TurnUsage { thinking_tokens: 1, ..empty }.is_empty());
    }

    #[test]
    fn default_stdio_codec_methods_return_none_for_handshake_and_abort() {
        // Setup
        let codec = MinimalCodec;

        // Execute / Assert
        assert_eq!(codec.initial_handshake(), None);
        assert_eq!(codec.encode_abort(), None);
    }
}
