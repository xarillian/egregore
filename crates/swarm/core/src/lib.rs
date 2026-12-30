#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Core domain logic for the `swarm` subsystem: in-memory held-message mailboxes, pure-RAM runtime state, persistent
//! agent policy evaluation, pairwise pacing, wake envelopes, and harness launch conversion.

pub mod envelope;
pub mod launch;
pub mod local_day;
pub mod mailbox;
pub mod pacing;
pub mod persistent;
pub mod rpc;
pub mod state;
pub mod wake;
pub mod wire;

pub use egregore_contracts::PromptSection;
pub use envelope::WakeEnvelope;
pub use local_day::LocalDay;
pub use mailbox::Mailbox;
pub use pacing::{PacingRecord, PairwisePacer};
pub use persistent::{
    AgentLifecycle, ArchonSpec, ArchonState, NetworkPolicy, ScheduleSpec, SlotMode, SwarmCapability, SwarmGrants,
    WakePolicy, WakeUsage, compose_standing_prompt, validate_archon_name,
};
pub use rpc::{
    ArchonActivity, ArchonChange, ArchonChangeKind, ArchonMail, ArchonSummary, ArchonWake, MuteAction,
    RpcEnqueueOutcome, RpcMailboxItemRequest,
};
pub use state::{ArchonAct, InMemorySwarmState, PollingMark, ReportedSession, too_late_to_undo};
pub use wake::{
    ActionLedgerEntry, ActionStatus, AgentAlarm, AgentBriefing, AgentScheduleState, AgentWakeContext, AlarmStatus,
    ArchonRecord, BatchOutcome, CooldownState, HoldReason, ItemClosure, LedgerCheckHint, MailboxItem, MailboxPriority,
    MailboxStatus, ManualWakeRequest, MutedPeer, PULL_REQUEST_SOURCE, PeerRole, SlotAvailability, TriggerKind,
    TurnOutcome, TurnUsage, WakeBatchRecord, WakeDecision, WakeEvaluator, WakePlan, WakeSource, WakeStart,
};
