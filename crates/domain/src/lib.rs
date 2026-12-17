#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Pure domain types, validation rules, classifier scoring, and port traits for Egregore.

pub mod attribution;
pub mod compose;
pub mod config;
pub mod daemon;
pub mod daemon_log;
pub mod decision;
pub mod decision_panes;
pub mod decision_scheme;
pub mod demiurge;
pub mod dependency_graph;
pub mod diff;
pub mod environment;
pub mod error;
pub mod fingerprint;
pub mod guardrails;
pub mod hooks;
pub mod issue_status;
pub mod labels;
pub mod migration;
pub mod notify;
pub mod pickup;
pub mod ports;
pub mod schema;
pub mod secret_guard;
pub mod secrets;
pub mod servitor;
pub mod spec;
pub mod strata;
pub mod triage;
pub mod web_links;
