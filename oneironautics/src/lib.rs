#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Session transcript log, SQLite FTS5 query recall, and non-binding dated notes.

pub mod cli;
pub mod context;
pub mod dream;
pub mod error;
pub mod ingest;
pub mod log;
pub mod mask;
pub mod project;
pub mod query;
pub mod recall;
pub mod role;
pub mod salience;
pub mod server;
pub mod time;
