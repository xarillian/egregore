//! Durable thread subscription events and external bridge link records.

use crate::attachment::AttachmentVerdict;
use crate::ids::{MessageId, Seq, ThreadId};
use crate::model::Message;

/// Event body delivered over `ThreadSubscription`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadEventBody {
    ReplyPosted(Message),
    AttachmentResolved(AttachmentVerdict),
}

/// Sequenced event recorded whenever a reply or verdict lands on a thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadEvent {
    pub seq: Seq,
    pub thread_id: ThreadId,
    pub created_at: u64,
    pub body: ThreadEventBody,
}

/// Mapping between a `divining` thread/message and an external bridge message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalLink {
    pub thread_id: ThreadId,
    pub message_id: Option<MessageId>,
    pub bridge: String,
    pub external_channel_id: String,
    pub external_message_id: String,
}
