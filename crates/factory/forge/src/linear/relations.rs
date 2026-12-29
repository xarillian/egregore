//! Reads a Linear project's issues and their blockers for the dependency graph.

use serde::Deserialize;

use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{FinishedIssues, Membership, Progress, RelatedIssue};

use super::LinearAdapter;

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

/// Workflow state types Linear gives an issue that is done with, completed or not.
pub(super) const FINISHED_TYPES: [&str; 2] = ["completed", "canceled"];

/// Where the graphed issues live: the pickup filter's project, or else the whole team.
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
    /// Lists the open issues of the pickup filter's project, or of the team when the filter names none, and the finished
    /// ones too when `finished` asks for all, then every issue that blocks one of them.
    pub(super) fn blocking_relations(&self, finished: FinishedIssues) -> Result<Vec<RelatedIssue>> {
        let scope = self.relations_scope()?;
        let mut listed = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let variables = serde_json::json!({ "filter": scope.filter(finished), "after": after });
            let data: RelationsData = self.graphql(QUERY, &variables)?;
            listed.extend(data.issues.nodes);
            if !data.issues.page_info.has_next_page {
                break;
            }
            after = data.issues.page_info.end_cursor;
        }
        let blockers: Vec<RelatedIssue> = listed
            .iter()
            .flat_map(|issue| issue.inverse_relations.nodes.iter().filter(|relation| relation.blocks()))
            .map(|relation| relation.issue.related(&scope))
            .collect();
        let mut related: Vec<RelatedIssue> = listed.iter().map(|issue| issue.related(&scope)).collect();
        related.extend(blockers);
        Ok(related)
    }

    fn relations_scope(&self) -> Result<Scope> {
        if let Some(name) = &self.project {
            return Ok(Scope::Project(self.project_id(name)?));
        }
        let team = self.team_key.clone().ok_or_else(|| {
            Error::Tracker("tracker.team_key or a [pickup] project is required to graph Linear issues".to_owned())
        })?;
        Ok(Scope::Team(team))
    }
}

#[derive(Debug, Deserialize)]
struct RelationsData {
    issues: IssuePage,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IssuePage {
    page_info: PageInfo,
    nodes: Vec<GraphedIssue<Relation<GraphedIssue<Relation<Identified>>>>>,
}

#[derive(Debug, Deserialize)]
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
