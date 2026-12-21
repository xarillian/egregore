#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! External bridges syncing `divining` threads with Discord DMs and Herdr focus/peek notifications.

pub mod discord;
pub mod herdr;
pub mod verdict_parser;

pub use discord::{BridgeReceipt, DiscordBridge, InboundBridgeMessage};
pub use herdr::{HerdrBridge, HerdrFocusAction};
pub use verdict_parser::{ParsedBridgeReply, TrackedLink, match_inbound_message, parse_reply_for_attachment};
