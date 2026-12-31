#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Factory domain rules, port traits, reconcilers, stall predicates, and structured factory events.

pub mod adversarial_review;
pub mod aeon_mail;
pub mod aeon_pause;
pub mod app_permissions;
pub mod attribution;
pub mod daemon;
pub mod daemon_log;
pub mod hooks;
pub mod issue_control;
pub mod issue_status;
pub mod ports;
pub mod spec;
pub mod text;
pub mod triage;

pub use egregore_config::{
    MachineText, aeon, archon_checks, archon_files, compose, config, decision, environment, labels, migration, notify,
    persistent, pickup, project_archons, prompts, roles, schema, secrets, share, stage, strata, template, templates,
};
pub use egregore_contracts::{BETTERLEAKS_MISSING, error, fingerprint, git as diff, guardrails, model_attribution};
