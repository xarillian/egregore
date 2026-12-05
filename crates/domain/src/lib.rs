#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Pure domain types, validation rules, classifier scoring, and port traits for Egregore.

pub mod config;
pub mod error;
pub mod guardrails;
pub mod labels;
pub mod ports;
pub mod triage;
