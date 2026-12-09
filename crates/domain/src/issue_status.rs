//! GitHub's native issue statuses and the stage each one holds.

use crate::ports::Stage;

/// Status GitHub shows on an issue, which holds the issue's stage. GitHub numbers statuses per repository, so egregore
/// matches them by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IssueStatus {
    Backlog,
    Todo,
    InProgress,
    InReview,
    Done,
}

impl IssueStatus {
    /// Every status the workflow uses, in workflow order.
    pub const ALL: [Self; 5] = [Self::Backlog, Self::Todo, Self::InProgress, Self::InReview, Self::Done];

    /// Returns the status name as GitHub shows it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Backlog => "Backlog",
            Self::Todo => "Todo",
            Self::InProgress => "In progress",
            Self::InReview => "In review",
            Self::Done => "Done",
        }
    }

    /// Parses a status name, ignoring case, or returns `None` for a status the workflow does not use.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|status| status.name().eq_ignore_ascii_case(name))
    }

    /// Returns the stage the status holds, or `None` for Backlog, which the daemon does not track.
    #[must_use]
    pub const fn stage(self) -> Option<Stage> {
        match self {
            Self::Backlog => None,
            Self::Todo => Some(Stage::Triage),
            Self::InProgress => Some(Stage::InProgress),
            Self::InReview => Some(Stage::InReview),
            Self::Done => Some(Stage::Closed),
        }
    }

    /// Returns the status that holds `stage`, or `None` for `Ready`, which no status holds. The daemon claims an
    /// issue that passes triage in the same pass, so it never waits as ready.
    #[must_use]
    pub const fn for_stage(stage: Stage) -> Option<Self> {
        match stage {
            Stage::Triage => Some(Self::Todo),
            Stage::UnderSpecified => Some(Self::Backlog),
            Stage::Ready => None,
            Stage::InProgress => Some(Self::InProgress),
            Stage::InReview => Some(Self::InReview),
            Stage::Closed => Some(Self::Done),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::IssueStatus;
    use crate::ports::Stage;

    #[test]
    fn each_status_holds_its_stage_and_backlog_holds_none() {
        assert_eq!(IssueStatus::Backlog.stage(), None);
        assert_eq!(IssueStatus::Todo.stage(), Some(Stage::Triage));
        assert_eq!(IssueStatus::InProgress.stage(), Some(Stage::InProgress));
        assert_eq!(IssueStatus::InReview.stage(), Some(Stage::InReview));
        assert_eq!(IssueStatus::Done.stage(), Some(Stage::Closed));
    }

    #[test]
    fn each_stage_but_ready_has_a_status_and_an_under_specified_issue_goes_to_backlog() {
        assert_eq!(IssueStatus::for_stage(Stage::Triage), Some(IssueStatus::Todo));
        assert_eq!(IssueStatus::for_stage(Stage::UnderSpecified), Some(IssueStatus::Backlog));
        assert_eq!(IssueStatus::for_stage(Stage::Ready), None);
        assert_eq!(IssueStatus::for_stage(Stage::InProgress), Some(IssueStatus::InProgress));
        assert_eq!(IssueStatus::for_stage(Stage::InReview), Some(IssueStatus::InReview));
        assert_eq!(IssueStatus::for_stage(Stage::Closed), Some(IssueStatus::Done));
    }

    #[test]
    fn a_status_name_parses_whatever_its_case_and_an_unused_status_does_not() {
        assert_eq!(IssueStatus::from_name("In progress"), Some(IssueStatus::InProgress));
        assert_eq!(IssueStatus::from_name("IN REVIEW"), Some(IssueStatus::InReview));
        assert_eq!(IssueStatus::from_name("todo"), Some(IssueStatus::Todo));
        assert_eq!(IssueStatus::from_name("Not planned"), None);
    }
}
