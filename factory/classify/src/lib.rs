#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Classifier backends for Jev, local decision models via `chorus-decide`, and CLI harness voting.

pub mod chorus;
pub mod harness_vote;
pub mod jev;

pub(crate) use egregore_contracts::xdg_path;
