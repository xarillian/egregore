#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Shared contract types across Egregore pillars: error definitions, core identifiers, XDG path
//! resolution, and typed wrappers over generated Cap'n Proto schemas.

pub mod error;
pub mod guardrails;
pub mod hooks;
pub mod ids;
pub mod wire;
pub mod xdg;

pub use egregore_contracts_gen::{common_capnp, divining_capnp, ipc_capnp};
pub use error::{Error, Result};
pub use hooks::{BETTERLEAKS_MISSING, HookVerdict, ScanFailure};
pub use ids::{AgentId, BoardId, Cursor, MessageId, RepoId, Seq, ThreadId};
pub use xdg::xdg_path;
