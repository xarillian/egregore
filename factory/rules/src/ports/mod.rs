//! Factory-specific port traits and transfer types, re-exporting shared contracts from `egregore-contracts`.

mod classifier;
mod forge;
mod ids;
mod ledger;
mod spec_store;
mod stage;
mod tracker;
mod work;

pub use classifier::*;
pub use egregore_config::stage::{AgentStage, FinishedIssues, Stage};
pub use egregore_contracts::git::{CommitMessage, GitInspector, RuleRunner};
pub use egregore_contracts::{
    ActivityMark, AeonLaunchSpec, AgentLaunchSpec, Checkout, DaemonPollingState, DigestEmail, EmailSender,
    HarnessCommandBuilder, HarnessLauncher, HeldMessage, LaunchOutcome, ManagedWorktree, NamedTab, PaneManager,
    ScanFailure, SleepInhibitor, SwarmRuntimeState, TabNaming, TerminalActivity, TerminalInfo, UsageLimit, WorkRef,
    WorktreeManager,
};
pub use forge::*;
pub use ids::*;
pub use ledger::*;
pub use spec_store::*;
pub use stage::*;
pub use tracker::*;
pub use work::*;
