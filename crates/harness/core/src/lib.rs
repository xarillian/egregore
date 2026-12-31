#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Core stateless types shared across Egregore harness adapters, environment builders, and
//! transcript readers.

use std::fmt;

use egregore_contracts::error::{Error, Result};

pub mod antigravity;
pub mod environment;
pub mod launch;
pub mod transcript;

pub use egregore_contracts::{CiCheck, HookKind, HookVerdict, UsageLimit};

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

    /// Returns the harness named `name`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] when no supported harness has that name.
    pub fn require_named(name: &str) -> Result<Self> {
        Self::named(name).ok_or_else(|| Error::Validation(format!("`{name}` is no harness that Egregore knows")))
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
    /// Tells a session inside Herdr how to start sub-agents.
    Herdr,
    /// Asks a session whether a failed tool call is a snag.
    Mending,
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
            Self::Herdr => "herdr",
            Self::Mending => "mending",
        }
    }
}

/// What `egregore hook list` says about one hook event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookSummary {
    pub kind: HookKind,
    pub when: &'static str,
    pub purpose: &'static str,
}

impl HookEvent {
    #[must_use]
    pub const fn summary(self) -> HookSummary {
        match self {
            Self::Start => HookSummary {
                kind: HookKind::Support,
                when: "A session starts",
                purpose: "Points `core.hooksPath` at `.githooks` when that directory exists, copies shared compiled dependencies into the worktree, and reports the session's transcript to the daemon",
            },
            Self::Guard => HookSummary {
                kind: HookKind::Quality(CiCheck::Guardrails),
                when: "Before a file edit",
                purpose: "Refuses an edit to a path in `.agents/guardrails`, then runs the manifest's `guard_cmd`",
            },
            Self::Preflight => HookSummary {
                kind: HookKind::Authoring,
                when: "`egregore pr open` opens a pull request",
                purpose: "Checks the pull request description and shows the advisory lint results",
            },
            Self::CommitMsg => HookSummary {
                kind: HookKind::Authoring,
                when: "A repository's own `commit-msg` git hook calls it",
                purpose: "Checks the commit message format and refuses model attribution",
            },
            Self::Stop => HookSummary {
                kind: HookKind::Quality(CiCheck::Verify),
                when: "The agent finishes",
                purpose: "Runs the manifest's `verify_cmd` when the worktree changed since the last passing run, and shares newly compiled dependencies",
            },
            Self::Secrets => HookSummary {
                kind: HookKind::Safety,
                when: "Before a tool call",
                purpose: "Refuses a call that would send a secret to a forge or tracker or print a credential, and reports the session's transcript to the daemon",
            },
            Self::Filter => HookSummary {
                kind: HookKind::Support,
                when: "After a shell command",
                purpose: "Removes build progress, passing tests, and repeated diagnostics from the output",
            },
            Self::Herdr => HookSummary {
                kind: HookKind::Support,
                when: "A session starts",
                purpose: "Explains how to start sub-agents with `hc` when the session runs inside Herdr",
            },
            Self::Mending => HookSummary {
                kind: HookKind::Support,
                when: "A tool call fails",
                purpose: "Asks the session to record the failure when it is a snag",
            },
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
