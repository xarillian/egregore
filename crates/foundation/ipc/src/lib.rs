#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Cap'n Proto RPC transport over Unix domain sockets and in-process duplex streams, bound to a
//! single `tokio::task::LocalSet` with owner-only socket permissions and peer UID checks.

pub mod rpc;
pub mod uds;
