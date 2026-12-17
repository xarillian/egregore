#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Application orchestration workflows for triage, lints, repository sync, and diagnostics.

pub mod authoring;
mod change;
mod claim;
pub mod daemon;
pub mod decision_panes;
pub mod decisions;
pub mod demiurge;
pub mod dependency_graph;
pub mod diagnose;
pub mod digest;
pub mod hooks;
pub mod lint;
pub mod merge_rule;
pub(crate) mod prompts;
pub mod resolve;
pub mod secret_guard;
pub mod snags;
pub mod spec;
pub mod spec_folder;
pub mod status;
pub mod sync;
pub mod time;
pub mod triage;
