//! Issues as the trackers list them by update time, read into what the ledger records.

use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{IssueId, IssueState, TrackedIssue};
use serde::Deserialize;

use crate::http::parse_rfc3339_epoch_secs;

/// A numbered issue as GitHub, GitLab, or Forgejo lists it.
#[derive(Debug, Deserialize)]
pub(crate) struct UpdatedIssue {
    #[serde(alias = "iid")]
    number: u64,
    title: String,
    /// `closed`, or `CLOSED` on GitHub, for a closed issue.
    state: String,
    #[serde(alias = "createdAt")]
    created_at: String,
    #[serde(alias = "closedAt")]
    closed_at: Option<String>,
    #[serde(alias = "updatedAt")]
    updated_at: String,
    /// Set when the issue is a pull request, which Forgejo lists alongside issues.
    #[serde(default)]
    pull_request: Option<serde_json::Value>,
}

impl UpdatedIssue {
    pub(crate) fn is_pull_request(&self) -> bool {
        self.pull_request.is_some()
    }

    /// Returns the issue under the ID that `of_number` makes of its number.
    pub(crate) fn tracked(self, of_number: fn(u64) -> IssueId) -> Result<TrackedIssue> {
        let state = issue_state(&self.state);
        let times =
            IssueTimes { opened: &self.created_at, closed: self.closed_at.as_deref(), updated: &self.updated_at };
        times.tracked(of_number(self.number), self.title, state)
    }
}

/// Returns the state that GitHub, GitLab, or Forgejo spells `state`.
pub(crate) const fn issue_state(state: &str) -> IssueState {
    if state.eq_ignore_ascii_case("closed") { IssueState::Closed } else { IssueState::Open }
}

/// The times of an issue as its tracker wrote them.
pub(crate) struct IssueTimes<'a> {
    pub(crate) opened: &'a str,
    pub(crate) closed: Option<&'a str>,
    pub(crate) updated: &'a str,
}

impl IssueTimes<'_> {
    /// Returns the issue `id` with these times. An open issue has no closing time, whatever its tracker gave.
    pub(crate) fn tracked(&self, id: IssueId, title: String, state: IssueState) -> Result<TrackedIssue> {
        let read = |iso: &str| {
            parse_rfc3339_epoch_secs(iso)
                .ok_or_else(|| Error::Tracker(format!("issue {id} has an unreadable time {iso}")))
        };
        let closed = self.closed.filter(|_| state == IssueState::Closed);
        let (opened_at, closed_at, updated_at) =
            (read(self.opened)?, closed.map(read).transpose()?, read(self.updated)?);
        Ok(TrackedIssue { id, title, state, opened_at, closed_at, updated_at })
    }
}
