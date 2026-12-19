#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! The daemon's interface: a full-screen terminal view in Herdr, with the aeon beside it. It shows the Stair, columns
//! composition, the startup steps, the running log, a swappable slot widget (defaulting to a clickable board link with
//! unread/new counts), and a toggleable `divining` message board panel (`m` board, `l` log).
//!
//! The composition is drawn as a Kitty image behind the text where the terminal shows one, and in cell backgrounds
//! where it does not.

mod board;
mod composition;
mod geometry;
mod keys;
mod log;
mod model;
mod session;
mod view;

pub use board::{
    BoardAttachment, BoardAttachmentKind, BoardEngagement, BoardFeedItem, BoardLinkWidget, BoardMessage, BoardReaction,
    BoardRequestedFile, BoardStatus, BoardThreadDetail, BoardUrgency, BoardVerdict, ENGAGEMENT_FLUSH_INTERVAL,
    ENGAGEMENT_FLUSH_LIMIT, EngagementEventKind, Panel, ResolvedVerdict, SlotContext, SlotWidget,
};
pub use egregore_style::ModeChoice;
pub use log::{LogLine, Tone};
pub use model::{Agents, Command, Snapshot, Update};
pub use session::{Interface, Operator, Settings};
