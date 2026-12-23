#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Core domain logic for the `swarm` subsystem: servitor naming, generic terminal activity tracking,
//! slot accounting, in-memory held-message mailboxes, pure-RAM runtime state, and harness launch conversion.

pub mod launch;
pub mod mailbox;
pub mod servitor;
pub mod slots;
pub mod stall;
pub mod state;

pub use mailbox::Mailbox;
pub use servitor::Servitor;
pub use slots::SlotPool;
pub use state::{InMemorySwarmState, PollingMark};
