#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Shared contract types across Egregore subsystems: error definitions, core identifiers, XDG path
//! resolution, cross-subsystem log/graph/swarm/git contracts, and typed wrappers over generated Cap'n
//! Proto schemas.

pub mod ansi;
mod body_marker;
pub mod context_limit;
pub mod declared_env;
pub mod error;
pub mod files;
pub mod fingerprint;
pub mod git;
pub mod graph;
pub mod guardrails;
pub mod hooks;
pub mod identity;
pub mod ids;
pub mod issue_control;
pub mod keys;
pub mod log;
pub mod metrics;
pub mod model_attribution;
pub mod pull_request_control;
pub mod queue;
pub mod session;
pub mod sigil;
pub mod spec_review;
pub mod swarm;
pub mod time;
pub mod url;
pub mod usage;
pub mod usage_limit;
pub mod window;
pub mod wire;
pub mod work;
pub mod xdg;

pub use context_limit::{ContextLimit, DEFAULT_CONTEXT_LIMIT};
pub use egregore_contracts_gen::{common_capnp, divining_capnp, factory_capnp, ipc_capnp, keys_capnp, swarm_capnp};
pub use error::{Error, Result, too_late_to_undo};
pub use hooks::{BETTERLEAKS_MISSING, CiCheck, HookKind, HookVerdict, ScanFailure};
pub use identity::operator_name;
pub use ids::{BoardId, Cursor, MessageId, RepoId, Seq, ThreadId};
pub use log::{LogBlock, LogRecord, LogTone, StructuredLog};
pub use session::{ARCHON_ENV, ISSUE_ENV, MAX_ARCHON_NAME, SHARED_TARGET_ENV, SessionOrigin};
pub use spec_review::{SpecReview, SpecRuling, SpecVerdict};
pub use swarm::{
    AEON_HARNESS_LABEL, AEON_ROLE_LABEL, AEON_ROLE_VALUE, AEON_TERMINAL_NAME, ARCHON_HARNESS_LABEL, ARCHON_LABEL,
    ARCHON_LAUNCH_LABEL, ActivityMark, AeonLaunchSpec, AgentCounts, AgentLaunchSpec, AgentReadings, AgentSession,
    Checkout, Controller, Cooldown, DAEMON_ROLE_VALUE, DAEMON_TERMINAL_NAME, DaemonPollingState, EnvironmentBundle,
    FINGERPRINT_LABEL, FORGE_REQUEST_TIMEOUT, GuardedFiles, HARNESS_LABEL, HarnessCommandBuilder, HarnessLauncher,
    HeldMessage, HookProfile, KeepAwake, LEGACY_AEON_TERMINAL_NAME, LEGACY_DEMIURGE_ROLE_VALUE,
    LEGACY_DEMIURGE_TERMINAL_NAME, LaunchOutcome, LaunchRoom, MODEL_LABEL, NamedTab, NotResumedCause,
    OPEN_TERMINAL_TIMEOUT, PaneManager, PollingUndo, PressureSpan, PromptSection, REPO_LABEL, Rested, STAGE_LABEL,
    SleepInhibitor, Slept, StopProgress, StopRequest, SubagentAccess, SwarmRuntimeState, TabNaming, TerminalActivity,
    TerminalInfo, WORKTREE_LABEL, WorkRef, WorktreeManager, advance_activity, archon_in, board_name, is_aeon_name,
    is_aeon_terminal, is_blocked_status, is_busy_status, is_daemon_terminal, is_known_status,
};
pub use usage_limit::UsageLimit;
pub use xdg::xdg_path;
