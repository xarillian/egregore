#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Core domain types, triage orchestration, GitHub/Jev clients, and operational ledger for Egregore.

pub mod classifiers;
pub mod cli;
pub mod config;
pub mod error;
pub mod github;
pub mod guardrails;
pub mod issue_rules;
pub mod jev;
pub mod labels;
pub mod ledger;
pub mod review_rules;
pub mod sync;
pub mod triage;
