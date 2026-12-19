//! Role-agnostic harness launch specification types.

use std::path::PathBuf;

use crate::HarnessKind;
use crate::environment::EnvironmentSpec;

/// How a launch delivers its prompt text to the harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptDelivery {
    /// Sent as the session's opening user message.
    InitialMessage(String),
    /// Supplied as background system context with no opening user message.
    SystemContext(String),
}

/// Which session a launch opens.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Resume {
    /// Starts a new session.
    #[default]
    New,
    /// Continues the latest session the harness kept for the working directory.
    Latest,
    /// Reopens the conversation with this ID.
    Conversation(String),
}

/// Complete, domain-free specification for building a harness launch command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    pub harness: HarnessKind,
    pub model: String,
    pub effort: String,
    pub mode: Option<String>,
    pub heading: String,
    pub cwd: PathBuf,
    pub prompt: PromptDelivery,
    pub environment: EnvironmentSpec,
    pub resume: Resume,
}
