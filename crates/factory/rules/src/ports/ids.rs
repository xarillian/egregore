//! Core domain identifiers and issue lifecycle stages.

use std::fmt;

pub use egregore_contracts::ids::{ISSUE_BRANCH_PREFIX, ISSUE_SLUG_PREFIX, RepoId};

use crate::config::TrackerKind;
use crate::error::{Error, Result};

/// Issue identifier across supported trackers.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IssueId {
    GitHub(u64),
    GitLab(u64),
    Linear(String),
    Forgejo(u64),
}

impl IssueId {
    /// Returns the issue numbered `number` on `tracker`, or `None` on Linear, whose issues have no bare number.
    #[must_use]
    pub const fn from_number(tracker: TrackerKind, number: u64) -> Option<Self> {
        match tracker {
            TrackerKind::GitHub => Some(Self::GitHub(number)),
            TrackerKind::GitLab => Some(Self::GitLab(number)),
            TrackerKind::Forgejo => Some(Self::Forgejo(number)),
            TrackerKind::Linear => None,
        }
    }

    /// Returns the numbered issue on `tracker` that a daemon branch such as `egregore/issue-12` names.
    #[must_use]
    pub fn from_issue_branch(branch: &str, tracker: TrackerKind) -> Option<Self> {
        let number = branch.strip_prefix(ISSUE_BRANCH_PREFIX)?.strip_prefix(ISSUE_SLUG_PREFIX)?.parse().ok()?;
        Self::from_number(tracker, number)
    }

    /// Returns the kind of tracker that the issue is on.
    #[must_use]
    pub const fn tracker(&self) -> TrackerKind {
        match self {
            Self::GitHub(_) => TrackerKind::GitHub,
            Self::GitLab(_) => TrackerKind::GitLab,
            Self::Forgejo(_) => TrackerKind::Forgejo,
            Self::Linear(_) => TrackerKind::Linear,
        }
    }

    /// Returns the bare number of a GitHub, GitLab, or Forgejo issue, or `None` for a Linear identifier.
    #[must_use]
    pub const fn number(&self) -> Option<u64> {
        match self {
            Self::GitHub(n) | Self::GitLab(n) | Self::Forgejo(n) => Some(*n),
            Self::Linear(_) => None,
        }
    }

    /// Returns the branch the daemon opens for this issue when the tracker suggests none.
    #[must_use]
    pub fn issue_branch(&self) -> String {
        format!("{ISSUE_BRANCH_PREFIX}{}", self.worktree_slug())
    }

    /// Parses an issue identifier according to `tracker_kind`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Validation`] if `raw` does not match the tracker's format.
    pub fn parse_for_tracker(raw: &str, tracker_kind: TrackerKind) -> Result<Self> {
        let trimmed = raw.trim();
        match tracker_kind {
            TrackerKind::GitHub => parse_numeric_issue(trimmed, raw).map(Self::GitHub),
            TrackerKind::GitLab => parse_numeric_issue(trimmed, raw).map(Self::GitLab),
            TrackerKind::Forgejo => parse_numeric_issue(trimmed, raw).map(Self::Forgejo),
            TrackerKind::Linear => {
                let Some((team, num)) = trimmed.split_once('-') else {
                    return Err(Error::Validation(format!("expected Linear identifier like `ENG-123`, got `{raw}`")));
                };
                if team.is_empty()
                    || !team.bytes().all(|b| b.is_ascii_alphanumeric())
                    || num.is_empty()
                    || !num.bytes().all(|b| b.is_ascii_digit())
                {
                    return Err(Error::Validation(format!("invalid Linear issue identifier `{raw}`")));
                }
                Ok(Self::Linear(format!("{}-{}", team.to_ascii_uppercase(), num)))
            }
        }
    }

    /// Returns a numeric identifier for SQLite telemetry (`0` for non-numeric identifiers).
    #[must_use]
    pub fn telemetry_number(&self) -> u64 {
        match self {
            Self::GitHub(n) | Self::GitLab(n) | Self::Forgejo(n) => *n,
            Self::Linear(ident) => {
                ident.split_once('-').and_then(|(_, digits)| digits.parse::<u64>().ok()).unwrap_or(0)
            }
        }
    }

    /// Returns the issue as the commands of egregore take it, without the `#` that a shell can read as a comment.
    #[must_use]
    pub fn command_arg(&self) -> String {
        match self {
            Self::GitHub(n) | Self::GitLab(n) | Self::Forgejo(n) => n.to_string(),
            Self::Linear(ident) => ident.clone(),
        }
    }

    /// Returns a lowercase filesystem-safe slug for worktree directory naming.
    #[must_use]
    pub fn worktree_slug(&self) -> String {
        match self {
            Self::GitHub(n) | Self::GitLab(n) | Self::Forgejo(n) => format!("{ISSUE_SLUG_PREFIX}{n}"),
            Self::Linear(ident) => ident.to_ascii_lowercase(),
        }
    }
}

fn parse_numeric_issue(trimmed: &str, raw: &str) -> Result<u64> {
    let digits = trimmed.strip_prefix('#').unwrap_or(trimmed);
    digits.parse::<u64>().map_err(|err| Error::Validation(format!("expected numeric issue number, got `{raw}`: {err}")))
}

impl fmt::Display for IssueId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::GitHub(n) | Self::GitLab(n) | Self::Forgejo(n) => write!(f, "#{n}"),
            Self::Linear(ident) => f.write_str(ident),
        }
    }
}

/// Identity of the credentials a [`super::CodeForge`] adapter authenticates with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedActor {
    pub login: String,
    pub is_bot: bool,
}

/// Factory step that sends an issue back to under-specified, named in the comment the tracker leaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SentBackBy {
    IssueTriage,
    SpecAgent,
}

impl SentBackBy {
    /// Returns the step's name as the subject of a sentence.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::IssueTriage => "Issue triage",
            Self::SpecAgent => "The spec agent",
        }
    }
}

/// Change an [`super::IssueTracker`] made to an issue's labels or workflow state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssueTransition {
    Labels { removed: Vec<String>, added: Vec<String> },
    State { to: String },
}

#[cfg(test)]
mod tests {
    use super::IssueId;
    use crate::config::TrackerKind;

    #[test]
    fn issue_id_parses_for_github_gitlab_and_linear() {
        assert_eq!(IssueId::parse_for_tracker("42", TrackerKind::GitHub).expect("gh"), IssueId::GitHub(42));
        assert_eq!(IssueId::parse_for_tracker("#42", TrackerKind::GitHub).expect("gh hash"), IssueId::GitHub(42));
        assert!(IssueId::parse_for_tracker("CHR-42", TrackerKind::GitHub).is_err());

        assert_eq!(IssueId::parse_for_tracker("42", TrackerKind::GitLab).expect("gl"), IssueId::GitLab(42));
        assert_eq!(IssueId::parse_for_tracker("#42", TrackerKind::GitLab).expect("gl hash"), IssueId::GitLab(42));
        assert!(IssueId::parse_for_tracker("CHR-42", TrackerKind::GitLab).is_err());

        assert_eq!(
            IssueId::parse_for_tracker("chr-197", TrackerKind::Linear).expect("linear"),
            IssueId::Linear("CHR-197".to_owned())
        );
        assert!(IssueId::parse_for_tracker("197", TrackerKind::Linear).is_err());
    }

    #[test]
    fn a_numbered_issue_round_trips_through_its_daemon_branch_on_every_numbered_tracker() {
        let trackers = [TrackerKind::GitHub, TrackerKind::GitLab, TrackerKind::Forgejo];

        let round_trips: Vec<Option<IssueId>> = trackers
            .iter()
            .map(|&tracker| {
                let issue = IssueId::from_number(tracker, 12)?;
                IssueId::from_issue_branch(&issue.issue_branch(), tracker)
            })
            .collect();

        assert_eq!(round_trips, [Some(IssueId::GitHub(12)), Some(IssueId::GitLab(12)), Some(IssueId::Forgejo(12))]);
        assert_eq!(IssueId::GitHub(12).issue_branch(), "egregore/issue-12");
        assert_eq!(IssueId::from_number(TrackerKind::Linear, 12), None);
        assert_eq!(IssueId::from_issue_branch("egregore/issue-12", TrackerKind::Linear), None);
        assert_eq!(IssueId::from_issue_branch("egregore/12-flag", TrackerKind::GitHub), None);
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::IssueId;
    use crate::config::TrackerKind;

    fn issue() -> impl Strategy<Value = (TrackerKind, IssueId)> {
        prop_oneof![
            any::<u64>().prop_map(|number| (TrackerKind::GitHub, IssueId::GitHub(number))),
            any::<u64>().prop_map(|number| (TrackerKind::GitLab, IssueId::GitLab(number))),
            any::<u64>().prop_map(|number| (TrackerKind::Forgejo, IssueId::Forgejo(number))),
            "[A-Z][A-Z0-9]{0,5}-[0-9]{1,6}".prop_map(|key| (TrackerKind::Linear, IssueId::Linear(key))),
        ]
    }

    proptest! {
        #[test]
        fn an_issue_reads_back_from_its_display_form_in_any_case((tracker, issue) in issue()) {
            // Setup
            let shown = issue.to_string();

            // Execute
            let parsed = IssueId::parse_for_tracker(&shown, tracker).expect("display form");
            let from_lowercase = IssueId::parse_for_tracker(&shown.to_lowercase(), tracker).expect("lowercase form");

            // Assert
            prop_assert_eq!(&parsed, &issue);
            prop_assert_eq!(from_lowercase, issue);
        }

        #[test]
        fn a_numbered_issue_reads_back_from_its_daemon_branch((tracker, issue) in issue()) {
            // Execute
            let read = IssueId::from_issue_branch(&issue.issue_branch(), tracker);

            // Assert
            let expected = (tracker != TrackerKind::Linear).then_some(issue);
            prop_assert_eq!(read, expected);
        }
    }
}
