//! Role-agnostic harness launch specification types.

use std::path::PathBuf;

use crate::HarnessKind;
use crate::environment::EnvironmentSpec;

/// The network startup work that a harness may do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StartupNetwork {
    #[default]
    Standard,
    /// None, where the harness has a flag for it.
    Offline,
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
    /// Instructions that the session has beside its messages.
    pub system_context: Option<String>,
    /// The session's opening user message. Without one, the harness starts at rest.
    pub first_message: Option<String>,
    /// The ID of the session to continue, or `None` for a new one.
    pub resume_session_id: Option<String>,
    /// Where the harness keeps its sessions, on a harness that takes a directory for them.
    pub session_dir: Option<PathBuf>,
    pub startup_network: StartupNetwork,
    pub environment: EnvironmentSpec,
}
