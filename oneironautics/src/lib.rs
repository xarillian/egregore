#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! The log of every past agent session, the read-only SQL that agents search it with, and the dreams that write notes.

pub mod cli;
pub mod context;
pub mod dream;
pub mod dreams;
pub mod error;
pub mod ingest;
pub mod log;
pub mod mask;
pub mod project;
pub mod query;
pub mod role;
pub mod salience;
pub mod time;
