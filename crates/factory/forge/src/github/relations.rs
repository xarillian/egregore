//! Reads a repository's issues and their blockers for the dependency graph.

use std::collections::BTreeSet;

use serde::Deserialize;

use egregore_factory_rules::error::Result;
use egregore_factory_rules::issue_status::IssueStatus;
use egregore_factory_rules::ports::{FinishedIssues, Membership, Progress, RelatedIssue};

use super::{BlockerRepository, GitHubAdapter, NamedNode, Nodes, Page};

const LISTED_ISSUES: &str = r"
    query($owner: String!, $name: String!, $states: [IssueState!], $after: String) {
      repository(owner: $owner, name: $name) {
        issues(states: $states, first: 50, after: $after) {
          pageInfo { hasNextPage endCursor }
          nodes { ...WithBlockers }
        }
      }
    }
";

const ISSUES_BY_ID: &str = r"
    query($ids: [ID!]!) {
      nodes(ids: $ids) { ...WithBlockers }
    }
";

/// Holds only the ids of the blockers. GitHub charges for each list inside a list, so the blockers' own blockers would
/// cost 25 times as much here as a second request does.
const WITH_BLOCKERS: &str = r"
    fragment WithBlockers on Issue {
      id number title url state status { name } repository { nameWithOwner }
      blockedBy(first: 50) { nodes { id number repository { nameWithOwner } } }
    }
";

/// Most ids that GitHub takes in one `nodes` query.
const MAX_NODE_IDS: usize = 100;

impl GitHubAdapter {
    /// Lists the repository's open issues, and its closed ones when `finished` asks for all, then every other issue
    /// that blocks one of them.
    pub(super) fn blocking_relations(&self, finished: FinishedIssues) -> Result<Vec<RelatedIssue>> {
        let mut issues = self.listed_issues(finished)?;
        // Take the name from GitHub, since the configured one can differ in case or predate a rename.
        let Some(own) = issues.first().map(|issue| issue.repository.name_with_owner.clone()) else {
            return Ok(Vec::new());
        };
        issues.extend(self.issues_by_id(&unlisted_blockers(&issues))?);
        Ok(issues.into_iter().map(|issue| issue.related(&own)).collect())
    }

    fn listed_issues(&self, finished: FinishedIssues) -> Result<Vec<Issue>> {
        let states = match finished {
            FinishedIssues::Blocking => serde_json::json!(["OPEN"]),
            FinishedIssues::All => serde_json::json!(["OPEN", "CLOSED"]),
        };
        let variables = serde_json::json!({ "owner": self.repo.owner, "name": self.repo.name, "states": states });
        self.graphql_pages(&format!("{LISTED_ISSUES}{WITH_BLOCKERS}"), variables, |data: ListedIssuesData| {
            data.repository.map(|repository| repository.issues).ok_or_else(|| self.repository_not_found())
        })
    }

    fn issues_by_id(&self, ids: &[String]) -> Result<Vec<Issue>> {
        let query = format!("{ISSUES_BY_ID}{WITH_BLOCKERS}");
        let mut issues = Vec::new();
        for ids in ids.chunks(MAX_NODE_IDS) {
            let data: IssuesByIdData = self.graphql(&query, &serde_json::json!({ "ids": ids }))?;
            issues.extend(data.nodes);
        }
        Ok(issues)
    }
}

/// Returns the id of each issue that blocks one of `listed` and is not itself in `listed`, once.
fn unlisted_blockers(listed: &[Issue]) -> Vec<String> {
    let listed_ids: BTreeSet<&String> = listed.iter().map(|issue| &issue.id).collect();
    let blocker_ids: BTreeSet<&String> =
        listed.iter().flat_map(|issue| &issue.blocked_by.nodes).map(|blocker| &blocker.id).collect();
    blocker_ids.difference(&listed_ids).map(|&id| id.clone()).collect()
}

/// Returns `#12` for an issue in `own` repository, else `owner/repo#12`.
fn key(own: &str, repository: &BlockerRepository, number: u64) -> String {
    if repository.name_with_owner == own {
        format!("#{number}")
    } else {
        format!("{}#{number}", repository.name_with_owner)
    }
}

/// Returns the issue's status name, or `Open` or `Closed` when it has none.
fn status_name(state: &str, status: Option<&NamedNode>) -> String {
    match status {
        Some(status) => status.name.clone(),
        None if is_closed(state) => "Closed".to_owned(),
        None => "Open".to_owned(),
    }
}

fn progress(state: &str, status: Option<&NamedNode>) -> Progress {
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
struct ListedIssuesData {
    repository: Option<ListedIssuesRepository>,
}

#[derive(Debug, Deserialize)]
struct ListedIssuesRepository {
    issues: Page<Issue>,
}

#[derive(Debug, Deserialize)]
struct IssuesByIdData {
    nodes: Vec<Issue>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Issue {
    id: String,
    number: u64,
    title: String,
    url: String,
    state: String,
    status: Option<NamedNode>,
    repository: BlockerRepository,
    blocked_by: Nodes<Blocker>,
}

impl Issue {
    fn related(self, own: &str) -> RelatedIssue {
        let inside = self.repository.name_with_owner == own;
        RelatedIssue {
            key: key(own, &self.repository, self.number),
            status: status_name(&self.state, self.status.as_ref()),
            progress: progress(&self.state, self.status.as_ref()),
            membership: if inside { Membership::Inside } else { Membership::Outside },
            blocked_by: self.blocked_by.nodes.iter().map(|b| key(own, &b.repository, b.number)).collect(),
            title: self.title,
            url: Some(self.url),
        }
    }
}

#[derive(Debug, Deserialize)]
struct Blocker {
    id: String,
    number: u64,
    repository: BlockerRepository,
}

#[cfg(test)]
mod tests {
    use egregore_factory_rules::ports::{FinishedIssues, Membership, RepoId};
    use egregore_test_support::http::{MockHttpServer, MockResponse};
    use serde_json::{Value, json};

    use super::GitHubAdapter;

    fn issue(repository: &str, number: u64, blocked_by: &[(&str, u64)]) -> Value {
        let node = |repository: &str, number: u64| {
            json!({
                "id": format!("{repository}#{number}"),
                "number": number,
                "repository": { "nameWithOwner": repository },
            })
        };
        let blockers: Vec<Value> = blocked_by.iter().map(|(repository, number)| node(repository, *number)).collect();
        let mut issue = node(repository, number);
        issue["title"] = json!("Fix it");
        issue["url"] = json!("https://github.example/issue");
        issue["state"] = json!("OPEN");
        issue["blockedBy"] = json!({ "nodes": blockers });
        issue
    }

    #[test]
    fn the_relations_hold_each_listed_issue_and_the_blocker_that_the_listing_leaves_out() {
        // Setup
        let server = MockHttpServer::with_handler(|request| {
            let body: Value = serde_json::from_str(&request.body).expect("a GraphQL request");
            let data = if body["variables"]["ids"] == json!(["acme/lib#4"]) {
                json!({ "nodes": [issue("acme/lib", 4, &[])] })
            } else {
                let listed = [issue("acme/app", 1, &[("acme/app", 2), ("acme/lib", 4)]), issue("acme/app", 2, &[])];
                json!({ "repository": { "issues": { "pageInfo": { "hasNextPage": false }, "nodes": listed } } })
            };
            MockResponse::json(200, json!({ "data": data }).to_string())
        })
        .expect("server");
        let repo = RepoId::parse("acme/app").expect("repo");
        let adapter =
            GitHubAdapter::with_urls(repo, server.base_url(), format!("{}/graphql", server.base_url()), "tok");

        // Execute
        let related = adapter.blocking_relations(FinishedIssues::Blocking).expect("relations");

        // Assert
        let read: Vec<_> =
            related.iter().map(|issue| (issue.key.as_str(), issue.membership, issue.blocked_by.join(" "))).collect();
        assert_eq!(
            read,
            [
                ("#1", Membership::Inside, "#2 acme/lib#4".to_owned()),
                ("#2", Membership::Inside, String::new()),
                ("acme/lib#4", Membership::Outside, String::new()),
            ]
        );
    }
}
