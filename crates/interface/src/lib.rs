#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! The daemon's interface: a full-screen terminal view in Herdr, with the demiurge beside it. It shows the Stair, columns
//! composition, the startup steps, the running log, what waits on the maintainer, and counts of the swarm, and lets
//! the maintainer pause and resume polling and answer decisions, approvals, and spec reviews.
//!
//! The composition is drawn as a Kitty image behind the text where the terminal shows one, and in cell backgrounds
//! where it does not.

mod composition;
mod geometry;
mod keys;
mod kitty;
mod log;
mod model;
mod palette;
mod probe;
mod queue;
mod session;
mod view;

pub use keys::PAUSED;
pub use log::{LogLine, Tone};
pub use model::{Agents, Awaiting, Command, QueuedCount, Snapshot, Update, Verdict};
pub use queue::{Kind, Queue};
pub use session::{Interface, ModeChoice, Operator, Settings};
