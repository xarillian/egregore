//! Durable thread subscription events.

use crate::attachment::AttachmentVerdict;
use crate::ids::{Seq, ThreadId};
use crate::model::{Message, ThreadSummary};

/// Event body delivered over `ThreadSubscription`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadEventBody {
    ThreadPosted(ThreadSummary),
    ReplyPosted(Message),
    AttachmentResolved(AttachmentVerdict),
}

/// Sequenced event recorded whenever a thread is posted, or a reply or verdict lands on one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadEvent {
    pub seq: Seq,
    pub thread_id: ThreadId,
    pub created_at: u64,
    pub body: ThreadEventBody,
}
