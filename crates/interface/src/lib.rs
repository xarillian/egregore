#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! The daemon's interface: a full-screen terminal view in Herdr, with the aeon beside it. It shows the Stair, columns
//! composition, the startup steps, the running log, a swappable slot widget (defaulting to a clickable board link with
//! the unread thread count), a toggleable `divining` message board panel (`m`), and an interactive ANSI dependency graph
//! panel (`g`).

mod board;
mod composition;
mod draft;
mod geometry;
mod graph;
mod keys;
mod log;
mod model;
mod session;
mod view;

pub use board::{
    BoardAttachment, BoardAttachmentKind, BoardEngagement, BoardFeedItem, BoardLinkWidget, BoardMessage, BoardReaction,
    BoardRemindWhen, BoardRequestedFile, BoardSpeaker, BoardStatus, BoardThreadDetail, BoardUrgency, BoardVerdict,
    EngagementEventKind, Panel, ResolvedVerdict, SlotContext, SlotWidget,
};
pub use egregore_style::ModeChoice;
pub use log::{LogLine, Tone, clock};
pub use model::{Agents, Command, LastPass, Snapshot, Update, UsageLimit, UsageLimits};
pub use session::{Interface, Operator, Settings};
