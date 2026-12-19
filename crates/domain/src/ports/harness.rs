//! Agent terminal launcher, Herdr pane manager, and launch specification types.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use egregore_harness_core::HarnessKind;
use egregore_harness_core::launch::{LaunchSpec, PromptDelivery};

pub use egregore_harness_core::UsageLimit;

use crate::daemon::world::{FINGERPRINT_LABEL, ISSUE_LABEL, PULL_REQUEST_LABEL, STAGE_LABEL};
use crate::environment::AgentEnvironment;
use crate::error::{Error, Result};
use crate::fingerprint::Fingerprint;

use super::{IssueId, RepoId};

/// Message for an idle agent that waits because its harness has no slot to give.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldMessage {
    pub terminal: String,
    /// What the message is about, such as `CI repair for pull request #145`.
    pub about: String,
    pub reason: String,
}

/// Activity timing and status message reported for a live terminal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalActivity {
    pub started_at_epoch_secs: Option<u64>,
    pub status_since_epoch_secs: Option<u64>,
    pub status_message: Option<String>,
    /// Command line of the process in the terminal's foreground, in full.
    pub foreground: Option<String>,
    /// The usage-limit notice on the screen. Only resting agent terminals carry one.
    pub usage_limit: Option<UsageLimit>,
}

/// What an agent terminal showed when the daemon last saw it change, and since when (Unix epoch seconds).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityMark {
    pub terminal: String,
    pub state: String,
    pub status_message: Option<String>,
    pub foreground: Option<String>,
    pub since: u64,
}

/// Terminal handle reported by [`HarnessLauncher`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalInfo {
    pub address: String,
    pub name: Option<String>,
    pub cwd: PathBuf,
    pub status_state: String,
    pub labels: BTreeMap<String, String>,
    pub activity: TerminalActivity,
}

/// Stage of the work an agent does, written to its terminal's `egregore.stage` label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentStage {
    Spec,
    Implement,
    Repair,
}

impl AgentStage {
    /// Returns the `egregore.stage` label value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Spec => "spec",
            Self::Implement => "implement",
            Self::Repair => "repair",
        }
    }

    /// Returns the stage an `egregore.stage` label value names.
    #[must_use]
    pub fn from_label(value: &str) -> Option<Self> {
        [Self::Spec, Self::Implement, Self::Repair].into_iter().find(|stage| stage.as_str() == value)
    }
}

/// The issue or pull request a launched agent works on, and at which stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentWork {
    /// Writes the spec for an issue.
    Spec(IssueId),
    /// Implements an issue.
    Implement(IssueId),
    /// Repairs failed CI on a pull request.
    Repair { pr_number: u64 },
}

impl AgentWork {
    /// Returns the stage of this work.
    #[must_use]
    pub const fn stage(&self) -> AgentStage {
        match self {
            Self::Spec(_) => AgentStage::Spec,
            Self::Implement(_) => AgentStage::Implement,
            Self::Repair { .. } => AgentStage::Repair,
        }
    }

    /// Returns the terminal labels naming the stage and the issue or pull request.
    #[must_use]
    pub fn labels(&self) -> [(&'static str, String); 2] {
        let subject = match self {
            Self::Spec(issue) | Self::Implement(issue) => (ISSUE_LABEL, issue.to_string()),
            Self::Repair { pr_number } => (PULL_REQUEST_LABEL, pr_number.to_string()),
        };
        [(STAGE_LABEL, self.stage().as_str().to_owned()), subject]
    }
}

/// Parameters required to spawn an agent in a worktree.
#[derive(Debug, Clone)]
pub struct AgentLaunchSpec {
    pub name: String,
    pub title: String,
    pub heading: String,
    pub repo: RepoId,
    pub harness: String,
    pub model: String,
    pub effort: String,
    pub work: AgentWork,
    pub worktree: PathBuf,
    pub branch: String,
    pub prompt: String,
    pub cargo_target_dir: Option<PathBuf>,
    /// What the agent receives on top of the baseline.
    pub environment: AgentEnvironment,
    /// The fingerprint of the work, shared with the agent's worktree and pull request.
    pub fingerprint: Fingerprint,
}

impl AgentLaunchSpec {
    /// Returns the terminal labels naming the agent's stage, its issue or pull request, and its fingerprint.
    #[must_use]
    pub fn work_labels(&self) -> [(&'static str, String); 3] {
        let [stage, subject] = self.work.labels();
        [stage, subject, (FINGERPRINT_LABEL, self.fingerprint.to_string())]
    }

    /// Converts this agent launch request into the domain-free harness [`LaunchSpec`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `self.harness` is not a supported harness name.
    pub fn to_launch_spec(&self) -> Result<LaunchSpec> {
        let harness = HarnessKind::named(&self.harness)
            .ok_or_else(|| Error::Validation(format!("unsupported harness `{}`", self.harness)))?;
        Ok(LaunchSpec {
            harness,
            model: self.model.clone(),
            effort: self.effort.clone(),
            mode: None,
            heading: self.heading.clone(),
            cwd: self.worktree.clone(),
            prompt: PromptDelivery::InitialMessage(self.prompt.clone()),
            environment: self.environment.to_environment_spec(),
        })
    }
}

/// Parameters required to spawn the long-lived aeon terminal without a worktree or branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AeonLaunchSpec {
    pub name: String,
    pub heading: String,
    pub harness: String,
    pub model: String,
    pub mode: Option<String>,
    pub effort: String,
    pub cwd: PathBuf,
    pub prompt: String,
    /// What the aeon receives on top of the baseline.
    pub environment: AgentEnvironment,
}

impl AeonLaunchSpec {
    /// Converts this aeon launch request into the domain-free harness [`LaunchSpec`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `self.harness` is not a supported harness name.
    pub fn to_launch_spec(&self) -> Result<LaunchSpec> {
        let harness = HarnessKind::named(&self.harness)
            .ok_or_else(|| Error::Validation(format!("unsupported harness `{}`", self.harness)))?;
        Ok(LaunchSpec {
            harness,
            model: self.model.clone(),
            effort: self.effort.clone(),
            mode: self.mode.clone(),
            heading: self.heading.clone(),
            cwd: self.cwd.clone(),
            prompt: PromptDelivery::SystemContext(self.prompt.clone()),
            environment: self.environment.to_environment_spec(),
        })
    }
}

/// Builds harness command lines and reads harness rate/usage limits without coupling runtime adapters directly to
/// `harness/*` implementation crates.
pub trait HarnessCommandBuilder: fmt::Debug + Send + Sync {
    /// Runs any identity preflight check before launching a terminal.
    ///
    /// # Errors
    ///
    /// Returns an error if the preflight fails.
    fn preflight(&self) -> Result<()>;

    /// Builds the argv that starts an agent terminal for `spec`.
    ///
    /// # Errors
    ///
    /// Returns an error if preparing the environment or wrapping the identity fails.
    fn build_agent_command(&self, spec: &AgentLaunchSpec) -> Result<Vec<String>>;

    /// Builds the argv that starts an aeon terminal for `spec`.
    ///
    /// # Errors
    ///
    /// Returns an error if preparing the environment or wrapping the identity fails.
    fn build_aeon_command(&self, spec: &AeonLaunchSpec) -> Result<Vec<String>>;

    /// Returns whether launch output or a launch error names a rate or usage limit.
    fn looks_rate_limited(&self, text: &str) -> bool;

    /// Returns any usage-limit notice shown at the bottom of a resting agent's `screen`.
    fn usage_limit_on_screen(&self, screen: &str, rested_at: u64) -> Option<UsageLimit>;
}

/// Outcome recorded when the aeon reviews a submitted spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecReviewOutcome {
    Approved,
    Revised,
}

impl SpecReviewOutcome {
    /// Returns the persisted string representation of this review outcome.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Revised => "revised",
        }
    }

    /// Parses a persisted spec review outcome.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Database`] if `raw` is not a known outcome.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "approved" => Ok(Self::Approved),
            "revised" => Ok(Self::Revised),
            other => Err(Error::Database(format!("unknown spec review outcome `{other}`"))),
        }
    }
}

/// Outcome of launching an agent via [`HarnessLauncher`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchOutcome {
    Launched { terminal_address: String, tab: TabNaming },
    RateLimited { reason: String },
}

/// How naming an agent's Herdr tab went at launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabNaming {
    Named,
    Pending { reason: String },
}

/// Herdr tab that [`HarnessLauncher::name_pending_tabs`] named after its agent terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedTab {
    pub address: String,
    pub name: String,
}

/// Terminal launcher and process orchestrator port (implemented via Herdr `hc`).
pub trait HarnessLauncher: Sync {
    /// Lists live terminals currently managed by the factory.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Config`] or [`crate::error::Error::Io`] on query failure.
    fn list_terminals(&self) -> Result<Vec<TerminalInfo>>;

    /// Spawns a coding agent inside `spec.worktree` and waits until it starts working.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Io`] or [`crate::error::Error::Validation`] if launching fails unexpectedly.
    fn launch(&self, spec: &AgentLaunchSpec) -> Result<LaunchOutcome>;

    /// Spawns the long-lived aeon terminal in `spec.cwd` without `egregore.harness`, returning `RateLimited` only
    /// on a real rate-limit or usage-limit refusal.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Io`], [`crate::error::Error::Validation`], or [`crate::error::Error::Config`] if launching fails or times out.
    fn launch_aeon(&self, spec: &AeonLaunchSpec) -> Result<LaunchOutcome>;

    /// Submits `text` to the terminal at `address` as if typed.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Io`] or [`crate::error::Error::Config`] if the terminal does not take the text.
    fn send(&self, address: &str, text: &str) -> Result<()>;

    /// Terminates and removes terminal `address`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Io`] on failure.
    fn kill_and_remove(&self, address: &str) -> Result<()>;

    /// Names the Herdr tab of each agent terminal in `terminals` whose tab still has Herdr's positional name, returning
    /// the tabs it named. Returns none when the Herdr app does not answer.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Io`] or [`crate::error::Error::Config`] when the Herdr app answers with something unreadable.
    fn name_pending_tabs(&self, terminals: &[TerminalInfo]) -> Result<Vec<NamedTab>>;
}

/// Herdr window pane manager.
pub trait PaneManager {
    /// Focuses the pane holding `terminal_address`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Config`] when the window refuses focus.
    fn focus_terminal(&self, terminal_address: &str) -> Result<()>;
}
