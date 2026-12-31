//! Issue workflow stage, agent stage, and finished-issues filter types shared across config, swarm, and factory.

use crate::labels::EgregoreLabel;

/// Stage of the work an agent does, written to its terminal's `egregore.stage` label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentStage {
    Spec,
    Implement,
    /// Reviews a change of another agent before its pull request opens.
    Review,
    Repair,
}

impl AgentStage {
    /// Returns the `egregore.stage` label value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Spec => "spec",
            Self::Implement => "implement",
            Self::Review => "review",
            Self::Repair => "repair",
        }
    }

    /// Returns the stage an `egregore.stage` label value names.
    #[must_use]
    pub fn from_label(value: &str) -> Option<Self> {
        [Self::Spec, Self::Implement, Self::Review, Self::Repair].into_iter().find(|stage| stage.as_str() == value)
    }
}

/// Lifecycle stage of an issue across every tracker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stage {
    Triage,
    UnderSpecified,
    Ready,
    InProgress,
    /// The issue's pull request waits for review. Only GitHub holds this stage, as its `In review` status.
    InReview,
    Closed,
}

impl Stage {
    /// Open lifecycle stages ordered from earliest to latest.
    pub const OPEN: [Self; 5] = [Self::Triage, Self::UnderSpecified, Self::Ready, Self::InProgress, Self::InReview];

    /// All lifecycle stages ordered from earliest to latest.
    pub const ALL: [Self; 6] =
        [Self::Triage, Self::UnderSpecified, Self::Ready, Self::InProgress, Self::InReview, Self::Closed];

    /// Returns the `egregore:*` label matching this stage on label-backed trackers, or `None` for a stage no label
    /// carries (`InReview` and `Closed`).
    #[must_use]
    pub const fn label(self) -> Option<EgregoreLabel> {
        match self {
            Self::Triage => Some(EgregoreLabel::Triage),
            Self::UnderSpecified => Some(EgregoreLabel::UnderSpecified),
            Self::Ready => Some(EgregoreLabel::Implementation),
            Self::InProgress => Some(EgregoreLabel::InProgress),
            Self::InReview | Self::Closed => None,
        }
    }

    /// Parses a stored stage name.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|stage| stage.as_str() == raw)
    }

    /// Returns the canonical lowercase stage name for logs and comments.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Triage => "triage",
            Self::UnderSpecified => "under-specified",
            Self::Ready => "ready",
            Self::InProgress => "in-progress",
            Self::InReview => "in-review",
            Self::Closed => "closed",
        }
    }

    /// Returns whether an agent holds the issue: it is in progress, or its pull request waits for review.
    #[must_use]
    pub const fn is_claimed(self) -> bool {
        matches!(self, Self::InProgress | Self::InReview)
    }

    /// Returns the latest open stage named in `labels`, or `None` when none carries a stage label.
    pub fn from_labels<'a>(labels: impl IntoIterator<Item = &'a str>) -> Option<Self> {
        labels
            .into_iter()
            .filter_map(|label| {
                Self::OPEN.into_iter().find(|stage| stage.label().map(EgregoreLabel::name) == Some(label))
            })
            .max()
    }
}

/// Which finished issues appear in a project's dependency graph (`[graph] finished`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FinishedIssues {
    /// Only finished issues that block an open one.
    #[default]
    Blocking,
    /// Every finished issue, including those blocking nothing.
    All,
}
