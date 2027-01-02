#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Application orchestration workflows for triage, lints, repository sync, and diagnostics.

pub mod aeon;
pub mod authoring;
mod change;
pub mod change_review;
pub mod ci_parity;
mod claim;
pub mod cooldown;
pub mod daemon;
pub mod dependency_graph;
pub mod diagnose;
pub mod hooks;
pub mod lint;
pub mod merge_rule;
pub mod operator_work;
pub(crate) mod prompts;
pub mod resolve;
pub mod servitor;
pub mod snags;
pub mod spec;
pub mod status;
pub mod stop;
pub mod sync;
pub mod time;
pub mod triage;
pub mod work_registry;
