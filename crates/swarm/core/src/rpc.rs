//! Requests and answers of the `swarm` socket, shared by its server and its clients.

use crate::wake::{MailboxPriority, PeerRole};

/// Request payload received by `MailboxIngress::enqueue`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcMailboxItemRequest {
    pub agent_name: String,
    pub source: String,
    pub dedupe_key: String,
    pub priority: MailboxPriority,
    pub peer_id: Option<String>,
    pub peer_role: Option<PeerRole>,
    pub thread_id: Option<String>,
    pub reply_channel: Option<String>,
    pub title: String,
    pub body: String,
    pub payload_json: String,
    pub arrived_at: u64,
}

/// Outcome returned by `MailboxIngress::enqueue`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RpcEnqueueOutcome {
    Queued,
    Deduplicated,
    UnknownAgent,
}

/// Summary row returned by `PersistentAgentControl::listAgents`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchonSummary {
    pub name: String,
    pub lifecycle: String,
    pub state: String,
    pub queued_waking: u32,
    pub queued_passive: u32,
    pub next_wake_at: Option<u64>,
    pub last_context_tokens: u64,
    pub wakes_today: u32,
    pub refused_wakes_today: u32,
    pub last_batch_outcome: String,
}

/// Session coordinates returned by `PersistentAgentControl::prepareAttach`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachPreparation {
    pub session_id: String,
    pub harness: String,
    pub model: String,
}

/// Whether `set_mute` adds or removes a peer from the quiet list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MuteAction {
    Mute,
    Unmute,
}
