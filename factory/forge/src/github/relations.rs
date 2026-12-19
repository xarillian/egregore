//! Reads a repository's issues and their blockers for the dependency graph.

use serde::Deserialize;

use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::issue_status::IssueStatus;
use egregore_factory_rules::ports::{FinishedIssues, Membership, Progress, RelatedIssue};

use super::GitHubAdapter;

const QUERY: &str = r"
    query($owner: String!, $name: String!, $states: [IssueState!], $after: String) {
      repository(owner: $owner, name: $name) {
        issues(states: $states, first: 50, after: $after) {
          pageInfo { hasNextPage endCursor }
          nodes {
            number title url state status { name }
            blockedBy(first: 50) {
              nodes {
                number title url state status { name } repository { nameWithOwner }
                blockedBy(first: 50) { nodes { number repository { nameWithOwner } } }
              }
            }
          }
        }
      }
    }
";

impl GitHubAdapter {
    /// Lists the repository's open issues, and its closed ones when `finished` asks for all, then every issue that
    /// blocks one of them.
    pub(super) fn blocking_relations(&self, finished: FinishedIssues) -> Result<Vec<RelatedIssue>> {
        let states = match finished {
            FinishedIssues::Blocking => serde_json::json!(["OPEN"]),
            FinishedIssues::All => serde_json::json!(["OPEN", "CLOSED"]),
        };
        let mut listed = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let variables = serde_json::json!({ "owner": self.repo.owner, "name": self.repo.name, "states": states, "after": after });
            let data: RelationsData = self.graphql(QUERY, &variables)?;
            let Some(repository) = data.repository else {
                return Err(Error::Forge(format!("GitHub has no repository {}", self.repo)));
            };
            listed.extend(repository.issues.nodes);
            if !repository.issues.page_info.has_next_page {
                break;
            }
            after = repository.issues.page_info.end_cursor;
        }
        let own = self.repo.to_string();
        let blockers: Vec<RelatedIssue> =
            listed.iter().flat_map(|issue| &issue.blocked_by.nodes).map(|blocker| blocker.related(&own)).collect();
        let mut related: Vec<RelatedIssue> = listed.into_iter().map(|issue| issue.related(&own)).collect();
        related.extend(blockers);
        Ok(related)
    }
}

/// Returns `#12` for an issue in `own` repository, else `owner/repo#12`.
fn key(own: &str, repository: Option<&Repository>, number: u64) -> String {
    match repository {
        Some(repository) if repository.name_with_owner != own => format!("{}#{number}", repository.name_with_owner),
        _ => format!("#{number}"),
    }
}

/// Returns the issue's status name, or `Open` or `Closed` when it has none.
fn status_name(state: &str, status: Option<&Named>) -> String {
    match status {
        Some(status) => status.name.clone(),
        None if is_closed(state) => "Closed".to_owned(),
        None => "Open".to_owned(),
    }
}

fn progress(state: &str, status: Option<&Named>) -> Progress {
    if is_closed(state) {
        return Progress::Finished;
    }
    match status.and_then(|status| IssueStatus::from_name(&status.name)) {
        Some(IssueStatus::InProgress | IssueStatus::InReview) => Progress::Started,
        Some(IssueStatus::Done) => Progress::Finished,
        Some(IssueStatus::Backlog | IssueStatus::Todo) | None => Progress::NotStarted,
    }
}

fn is_closed(state: &str) -> bool {
    state.eq_ignore_ascii_case("CLOSED")
}

#[derive(Debug, Deserialize)]
struct RelationsData {
    repository: Option<RelationsRepository>,
}

#[derive(Debug, Deserialize)]
struct RelationsRepository {
    issues: IssuePage,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IssuePage {
    page_info: PageInfo,
    nodes: Vec<OpenIssue>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenIssue {
    number: u64,
    title: String,
    url: String,
    state: String,
    status: Option<Named>,
    blocked_by: Nodes<Blocker>,
}

impl OpenIssue {
    fn related(self, own: &str) -> RelatedIssue {
        RelatedIssue {
            key: format!("#{}", self.number),
            status: status_name(&self.state, self.status.as_ref()),
            progress: progress(&self.state, self.status.as_ref()),
            membership: Membership::Inside,
            blocked_by: self.blocked_by.nodes.iter().map(|b| key(own, b.repository.as_ref(), b.number)).collect(),
            title: self.title,
            url: Some(self.url),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Blocker {
    number: u64,
    title: String,
    url: String,
    state: String,
    status: Option<Named>,
    repository: Option<Repository>,
    blocked_by: Nodes<BlockerOfBlocker>,
}

impl Blocker {
    fn related(&self, own: &str) -> RelatedIssue {
        let inside = self.repository.as_ref().is_none_or(|repository| repository.name_with_owner == own);
        RelatedIssue {
            key: key(own, self.repository.as_ref(), self.number),
            title: self.title.clone(),
            status: status_name(&self.state, self.status.as_ref()),
            progress: progress(&self.state, self.status.as_ref()),
            membership: if inside { Membership::Inside } else { Membership::Outside },
            url: Some(self.url.clone()),
            blocked_by: self.blocked_by.nodes.iter().map(|b| key(own, b.repository.as_ref(), b.number)).collect(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct BlockerOfBlocker {
    number: u64,
    repository: Option<Repository>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    name_with_owner: String,
}

#[derive(Debug, Deserialize)]
struct Named {
    name: String,
}

#[derive(Debug, Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}
