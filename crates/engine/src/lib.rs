#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Application orchestration workflows for triage, repository sync, and diagnostics.

pub mod authoring;
pub mod daemon;
pub mod doctor;
pub mod hooks;
pub mod sync;
pub mod triage;
