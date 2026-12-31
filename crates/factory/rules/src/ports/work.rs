//! Factory-typed agent work labels and spec review outcomes.

use egregore_config::stage::AgentStage;
use egregore_contracts::STAGE_LABEL;
use egregore_contracts::WorkRef;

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
    /// Reviews the change of an issue before its pull request opens.
    Review(IssueId),
    /// Repairs failed CI on a pull request.
    Repair { pr_number: u64 },
}

impl AgentWork {
    /// Returns the work of an agent at `stage` of `issue`. A repair agent has a pull request instead of an issue, so its
    /// stage counts as implementing.
    #[must_use]
    pub const fn at_stage(stage: AgentStage, issue: IssueId) -> Self {
        match stage {
            AgentStage::Spec => Self::Spec(issue),
            AgentStage::Review => Self::Review(issue),
            AgentStage::Implement | AgentStage::Repair => Self::Implement(issue),
        }
    }

    /// Returns the stage of this work.
    #[must_use]
    pub const fn stage(&self) -> AgentStage {
        match self {
            Self::Spec(_) => AgentStage::Spec,
            Self::Implement(_) => AgentStage::Implement,
            Self::Review(_) => AgentStage::Review,
            Self::Repair { .. } => AgentStage::Repair,
        }
    }

    /// Returns the terminal labels naming the stage and the issue or pull request.
    #[must_use]
    pub fn labels(&self) -> [(&'static str, String); 2] {
        let subject = match self {
            Self::Spec(issue) | Self::Implement(issue) | Self::Review(issue) => (ISSUE_LABEL, issue.to_string()),
            Self::Repair { pr_number } => (PULL_REQUEST_LABEL, pr_number.to_string()),
        };
        [(STAGE_LABEL, self.stage().as_str().to_owned()), subject]
    }

    /// Converts this factory work item into an opaque [`WorkRef`] for `swarm` launches.
    #[must_use]
    pub fn to_work_ref(&self) -> WorkRef {
        let key = match self {
            Self::Spec(issue) | Self::Implement(issue) | Self::Review(issue) => issue.to_string(),
            Self::Repair { pr_number } => format!("pr#{pr_number}"),
        };
        let labels = self.labels().into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
        WorkRef { kind: self.stage().as_str().to_owned(), key, labels }
    }
}

/// What a review did with a submitted spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecReviewOutcome {
    Approved,
    /// The reviewer approved their own edited version.
    Revised,
    Denied,
}

impl SpecReviewOutcome {
    /// Returns the word the daemon log uses for this outcome.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Revised => "revised",
            Self::Denied => "denied",
        }
    }
}
