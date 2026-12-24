#![cfg_attr(not(test), deny(unused_crate_dependencies))]

//! Core domain logic for the `swarm` subsystem: servitor naming, generic terminal activity tracking,
//! slot accounting, in-memory held-message mailboxes, pure-RAM runtime state, persistent agent
//! policy evaluation, pairwise pacing, wake envelopes, and harness launch conversion.

pub mod envelope;
pub mod launch;
pub mod mailbox;
pub mod pacing;
pub mod persistent;
pub mod servitor;
pub mod slots;
pub mod stall;
pub mod state;
pub mod wake;

pub use egregore_contracts::PromptSection;
pub use envelope::WakeEnvelope;
pub use mailbox::Mailbox;
pub use pacing::{PacingRecord, PairwisePacer};
pub use persistent::{
    AgentBudget, AgentLifecycle, BudgetUsage, NetworkPolicy, PersistentAgentSpec, PersistentAgentState, SandboxProfile,
    ScheduleSpec, SlotMode, SwarmCapability, SwarmGrants, WakePolicy, compose_standing_prompt,
    validate_persistent_agent_name,
};
pub use servitor::Servitor;
pub use slots::SlotPool;
pub use state::{InMemorySwarmState, PollingMark};
pub use wake::{
    ActionLedgerEntry, ActionStatus, AgentAlarm, AgentBriefing, AgentScheduleState, AgentWakeContext, AlarmStatus,
    BatchOutcome, CooldownState, HoldReason, ItemClosure, LedgerCheckHint, MailboxItem, MailboxPriority, MailboxStatus,
    ManualWakeRequest, PeerRole, PersistentAgentRecord, QuietPeer, SlotAvailability, TriggerKind, WakeBatchRecord,
    WakeDecision, WakeEvaluator, WakePlan,
};
