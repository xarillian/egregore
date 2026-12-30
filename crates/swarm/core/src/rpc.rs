//! Requests and answers of the `swarm` socket, shared by its server and its clients.

use crate::persistent::ArchonState;
use crate::wake::{BatchOutcome, MailboxPriority, PeerRole, TriggerKind};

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

/// What the operator sees of one archon, as `ArchonControl::archonActivity` returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchonActivity {
    pub name: String,
    pub state: ArchonState,
    pub session: ArchonSession,
    /// When the archon wakes next, in seconds since the epoch, or `None` when no known time wakes it.
    pub next_wake_at: Option<u64>,
    /// The pending items, newest first.
    pub mail: Vec<ArchonMail>,
    /// The last wakes, newest first.
    pub wakes: Vec<ArchonWake>,
}

/// Whether an archon has a session that the operator can open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchonSession {
    Kept,
    Missing,
}

/// A pending mailbox item of an archon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchonMail {
    pub id: String,
    pub title: String,
    pub body: String,
    pub from_role: Option<PeerRole>,
    pub from_id: Option<String>,
    pub source: String,
    /// Seconds since the epoch.
    pub arrived_at: u64,
}

/// One wake of an archon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchonWake {
    /// Seconds since the epoch.
    pub fired_at: u64,
    pub trigger: TriggerKind,
    pub outcome: BatchOutcome,
    /// Input, cached input, and output.
    pub tokens: u64,
}

/// What the operator did to an archon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchonChangeKind {
    Wake,
    Message,
    Dismiss,
}

/// A change of the operator that can still be undone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchonChange {
    pub id: u64,
    pub kind: ArchonChangeKind,
    pub agent: String,
    /// When the undo time ends, in milliseconds since the epoch.
    pub undo_until_ms: u64,
    /// The full undo time, in milliseconds.
    pub undo_ms: u64,
}
