//! Core domain identifiers and issue lifecycle stages.

use std::fmt;

pub use egregore_contracts::ids::RepoId;

use crate::config::TrackerKind;
use crate::error::{Error, Result};
use crate::labels::EgregoreLabel;

/// Issue identifier across supported trackers.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IssueId {
    GitHub(u64),
    GitLab(u64),
    Linear(String),
    Forgejo(u64),
}

impl IssueId {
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

    /// Returns a lowercase filesystem-safe slug for worktree directory naming.
    #[must_use]
    pub fn worktree_slug(&self) -> String {
        match self {
            Self::GitHub(n) | Self::GitLab(n) | Self::Forgejo(n) => format!("issue-{n}"),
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
}
