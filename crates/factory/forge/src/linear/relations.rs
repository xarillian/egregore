//! Reads a Linear project's issues and their blockers for the dependency graph.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde::de::DeserializeOwned;

use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    FinishedIssues, IssueId, IssueState, Membership, Progress, RelatedIssue, TrackedIssue,
};

use super::LinearAdapter;
use crate::updated_issue::IssueTimes;
use egregore_contracts::time::rfc3339_utc;

const QUERY: &str = r"
    query($filter: IssueFilter!, $after: String) {
      issues(first: 50, after: $after, filter: $filter) {
        pageInfo { hasNextPage endCursor }
        nodes {
          identifier title url state { name type } project { id } team { key }
          inverseRelations(first: 50) {
            nodes {
              type
              issue {
                identifier title url state { name type } project { id } team { key }
                inverseRelations(first: 50) { nodes { type issue { identifier } } }
              }
            }
          }
        }
      }
    }
";

const UPDATED_QUERY: &str = r"
    query($filter: IssueFilter!, $after: String) {
      issues(first: 100, after: $after, filter: $filter, includeArchived: true) {
        pageInfo { hasNextPage endCursor }
        nodes { identifier title state { name type } createdAt completedAt canceledAt updatedAt }
      }
    }
";

/// Includes archived issues, because Linear archives an issue some time after it is finished.
const STATES_QUERY: &str = r"
    query($filter: IssueFilter!, $after: String) {
      issues(first: 100, after: $after, filter: $filter, includeArchived: true) {
        pageInfo { hasNextPage endCursor }
        nodes { identifier state { name type } }
      }
    }
";

/// Workflow state types Linear gives an issue that is done with, completed or not.
pub(super) const FINISHED_TYPES: [&str; 2] = ["completed", "canceled"];

/// Workflow state types that hold no open issue. Linear gives an issue that repeats another one a type of its own.
pub(super) const CLOSED_TYPES: [&str; 3] = ["completed", "canceled", "duplicate"];

/// Where the graphed issues live: the queue filter's project, or else the whole team.
#[derive(Debug)]
enum Scope {
    Project(String),
    Team(String),
}

impl Scope {
    fn filter(&self, finished: FinishedIssues) -> serde_json::Value {
        let mut filter = match self {
            Self::Project(id) => serde_json::json!({ "project": { "id": { "eq": id } } }),
            Self::Team(key) => serde_json::json!({ "team": { "key": { "eq": key } } }),
        };
        if finished == FinishedIssues::Blocking {
            filter["state"] = serde_json::json!({ "type": { "nin": FINISHED_TYPES } });
        }
        filter
    }

    fn membership(&self, issue: &Placement) -> Membership {
        let inside = match self {
            Self::Project(id) => issue.project.as_ref().is_some_and(|project| project.id == *id),
            Self::Team(key) => issue.team.key == *key,
        };
        if inside { Membership::Inside } else { Membership::Outside }
    }
}

impl LinearAdapter {
    /// Lists the open issues of the queue filter's project, or of the team when the filter names none, and the finished
    /// ones too when `finished` asks for all, then every issue that blocks one of them.
    pub(super) fn blocking_relations(&self, finished: FinishedIssues) -> Result<Vec<RelatedIssue>> {
        let scope = self.relations_scope()?;
        let listed: Vec<ListedIssue> = self.issue_pages(QUERY, &scope.filter(finished))?;
        let blockers: Vec<RelatedIssue> = listed
            .iter()
            .flat_map(|issue| issue.inverse_relations.nodes.iter().filter(|relation| relation.blocks()))
            .map(|relation| relation.issue.related(&scope))
            .collect();
        let mut related: Vec<RelatedIssue> = listed.iter().map(|issue| issue.related(&scope)).collect();
        related.extend(blockers);
        Ok(related)
    }

    /// Lists every issue of the queue filter's project, or of the team when the filter names none, that was updated at
    /// or after `since` (Unix epoch seconds).
    pub(super) fn issues_updated_since(&self, since: Option<u64>) -> Result<Vec<TrackedIssue>> {
        let mut filter = self.relations_scope()?.filter(FinishedIssues::All);
        if let Some(since) = since {
            filter["updatedAt"] = serde_json::json!({ "gte": rfc3339_utc(since)? });
        }
        let updated: Vec<UpdatedIssue> = self.issue_pages(UPDATED_QUERY, &filter)?;
        updated.into_iter().map(UpdatedIssue::tracked).collect()
    }

    /// Returns the state of each issue that `filter` matches.
    pub(super) fn issue_states(&self, filter: &serde_json::Value) -> Result<BTreeMap<IssueId, IssueState>> {
        let found: Vec<StatedIssue> = self.issue_pages(STATES_QUERY, filter)?;
        Ok(found.into_iter().map(|issue| (IssueId::Linear(issue.identifier), issue.state.issue_state())).collect())
    }

    /// Reads every page of the issues that `query` lists under `filter`.
    pub(super) fn issue_pages<I: DeserializeOwned>(&self, query: &str, filter: &serde_json::Value) -> Result<Vec<I>> {
        let mut listed = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let variables = serde_json::json!({ "filter": filter, "after": after });
            let data: IssuesData<I> = self.graphql(query, &variables)?;
            listed.extend(data.issues.nodes);
            if !data.issues.page_info.has_next_page {
                return Ok(listed);
            }
            after = data.issues.page_info.end_cursor;
        }
    }

    fn relations_scope(&self) -> Result<Scope> {
        if let Some(name) = &self.project {
            return Ok(Scope::Project(self.project_id(name)?));
        }
        let team = self.team_key.clone().ok_or_else(|| {
            Error::Tracker("tracker.team_key or a [queue] project is required to graph Linear issues".to_owned())
        })?;
        Ok(Scope::Team(team))
    }
}

type ListedIssue = GraphedIssue<Relation<GraphedIssue<Relation<Identified>>>>;

#[derive(Debug, Deserialize)]
struct IssuesData<I> {
    issues: IssuePage<I>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IssuePage<I> {
    #[serde(default)]
    page_info: PageInfo,
    nodes: Vec<I>,
}

#[derive(Debug, Deserialize)]
struct StatedIssue {
    identifier: String,
    state: State,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdatedIssue {
    identifier: String,
    title: String,
    state: State,
    created_at: String,
    completed_at: Option<String>,
    canceled_at: Option<String>,
    updated_at: String,
}

impl UpdatedIssue {
    fn tracked(self) -> Result<TrackedIssue> {
        let times = IssueTimes {
            opened: &self.created_at,
            closed: self.completed_at.as_deref().or(self.canceled_at.as_deref()),
            updated: &self.updated_at,
        };
        times.tracked(IssueId::Linear(self.identifier), self.title, self.state.issue_state())
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

/// Issue with its title, state and place, and its inverse relations, whose `R` says how deep the query reads them.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphedIssue<R> {
    identifier: String,
    title: String,
    url: String,
    state: State,
    #[serde(flatten)]
    placement: Placement,
    inverse_relations: Nodes<R>,
}

impl<I: Keyed> GraphedIssue<Relation<I>> {
    fn related(&self, scope: &Scope) -> RelatedIssue {
        let finished = FINISHED_TYPES.contains(&self.state.kind.as_str());
        RelatedIssue {
            key: self.identifier.clone(),
            title: self.title.clone(),
            status: self.state.name.clone(),
            progress: match self.state.kind.as_str() {
                _ if finished => Progress::Finished,
                "started" => Progress::Started,
                _ => Progress::NotStarted,
            },
            membership: scope.membership(&self.placement),
            url: Some(self.url.clone()),
            blocked_by: self
                .inverse_relations
                .nodes
                .iter()
                .filter(|relation| relation.blocks())
                .map(|relation| relation.issue.key().to_owned())
                .collect(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct Placement {
    project: Option<Id>,
    team: Team,
}

/// An inverse relation: `issue` relates to the issue that holds it, and blocks it when `kind` is `blocks`.
#[derive(Debug, Deserialize)]
struct Relation<I> {
    #[serde(rename = "type")]
    kind: String,
    issue: I,
}

impl<I> Relation<I> {
    fn blocks(&self) -> bool {
        self.kind == "blocks"
    }
}

trait Keyed {
    fn key(&self) -> &str;
}

impl<R> Keyed for GraphedIssue<R> {
    fn key(&self) -> &str {
        &self.identifier
    }
}

#[derive(Debug, Deserialize)]
struct Identified {
    identifier: String,
}

impl Keyed for Identified {
    fn key(&self) -> &str {
        &self.identifier
    }
}

#[derive(Debug, Deserialize)]
struct State {
    name: String,
    #[serde(rename = "type")]
    kind: String,
}

impl State {
    fn issue_state(&self) -> IssueState {
        if CLOSED_TYPES.contains(&self.kind.as_str()) { IssueState::Closed } else { IssueState::Open }
    }
}

#[derive(Debug, Deserialize)]
struct Id {
    id: String,
}

#[derive(Debug, Deserialize)]
struct Team {
    key: String,
}

#[derive(Debug, Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}
