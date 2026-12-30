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
    /// The ID of the session to continue, or `None` for a new one.
    pub resume_session_id: Option<String>,
    pub environment: EnvironmentSpec,
}
