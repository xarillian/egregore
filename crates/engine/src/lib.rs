#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Application orchestration workflows for triage, repository sync, and diagnostics.

pub mod doctor;
pub mod sync;
pub mod triage;
