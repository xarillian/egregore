//! Factory-typed agent work labels and spec review outcomes.

use egregore_config::stage::AgentStage;
use egregore_contracts::STAGE_LABEL;
use egregore_contracts::WorkRef;
use egregore_contracts::error::{Error, Result};

use super::IssueId;

/// Terminal label naming the issue an agent works on.
pub const ISSUE_LABEL: &str = "egregore.issue";
/// Terminal label naming the pull request a CI repair agent works on, by number.
pub const PULL_REQUEST_LABEL: &str = "egregore.pull_request";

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

    /// Converts this factory work item into an opaque [`WorkRef`] for `swarm` launches.
    #[must_use]
    pub fn to_work_ref(&self) -> WorkRef {
        let (kind, key) = match self {
            Self::Spec(issue) => ("spec", issue.to_string()),
            Self::Implement(issue) => ("implement", issue.to_string()),
            Self::Repair { pr_number } => ("repair", format!("pr#{pr_number}")),
        };
        let labels = self.labels().into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
        WorkRef { kind: kind.to_owned(), key, labels }
    }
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
    /// Returns [`Error::Database`] if `raw` is not a known outcome.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "approved" => Ok(Self::Approved),
            "revised" => Ok(Self::Revised),
            other => Err(Error::Database(format!("unknown spec review outcome `{other}`"))),
        }
    }
}
