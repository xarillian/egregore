#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Session transcript log, SQLite FTS5 + semantic recall, and persistent pinned/hot facts.

pub mod cli;
pub mod context;
pub mod embeddings;
pub mod error;
pub mod harnesses;
pub mod ingest;
pub mod log;
pub mod mask;
pub mod project;
pub mod query;
pub mod recall;
pub mod role;
pub mod time;
