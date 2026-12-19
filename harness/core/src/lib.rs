#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Core stateless types shared across Egregore harness adapters, environment builders, and
//! transcript readers.

use std::fmt;

pub mod environment;
pub mod launch;
pub mod transcript;

pub use egregore_contracts::HookVerdict;

/// Sets the context token limit at which every launched agent session compacts.
///
/// The maintainer chose 400,000 tokens on 2026-12-17. The pi extension in
/// `harness/env/src/environment/pi_egregore_hooks.ts` defines the same constant.
pub const COMPACT_AT_TOKENS: u32 = 400_000;

/// Quotes `text` as one POSIX shell word, so nothing in it runs as shell code.
#[must_use]
pub fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Coding-agent harness supported by Egregore.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessKind {
    Claude,
    Antigravity,
    Pi,
}

impl HarnessKind {
    /// Every supported harness kind.
    pub const ALL: [Self; 3] = [Self::Claude, Self::Antigravity, Self::Pi];

    /// Returns the harness named `name`, or `None` when unsupported.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|harness| harness.as_str() == name)
    }

    /// Returns the canonical identifier string for this harness.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Antigravity => "antigravity",
            Self::Pi => "pi",
        }
    }

    /// Returns the name of the harness's tool that runs a shell command.
    #[must_use]
    pub const fn shell_tool(self) -> &'static str {
        match self {
            Self::Claude => "Bash",
            Self::Antigravity => "run_command",
            Self::Pi => "bash",
        }
    }
}

impl fmt::Display for HarnessKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Lifecycle hook event triggered by a harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEvent {
    Start,
    Guard,
    Preflight,
    CommitMsg,
    Stop,
    /// Checks a tool call for secrets before it runs.
    Secrets,
    /// Replaces a shell command's output with a filtered copy after it runs.
    Filter,
}

impl HookEvent {
    /// Returns the CLI subcommand name for this hook event.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Guard => "guard",
            Self::Preflight => "preflight",
            Self::CommitMsg => "commit-msg",
            Self::Stop => "stop",
            Self::Secrets => "secrets",
            Self::Filter => "filter",
        }
    }
}

/// Formatted response for a harness lifecycle hook invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookReply {
    pub exit_code: u8,
    pub stdout: Option<String>,
    pub stderr: Option<String>,
}

/// A harness usage-limit notice on a resting agent's screen, and when the harness resumes, if the screen says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageLimit {
    /// The notice line as the screen shows it, trimmed.
    pub notice: String,
    /// When the limit resets (Unix epoch seconds), or `None` when the screen shows no reset time.
    pub resets_at: Option<u64>,
}
