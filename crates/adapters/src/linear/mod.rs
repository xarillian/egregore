//! Linear GraphQL adapter implementing [`IssueTracker`] for work and Linear-backed repositories.

use std::fmt;
use std::time::Duration;

use serde::Deserialize;

use egregore_domain::config::LinearStates;
use egregore_domain::daemon::{IssueStage, QueuedIssue};
use egregore_domain::error::{Error, Result};
use egregore_domain::labels::{EgregoreLabel, Priority};
use egregore_domain::ports::{
    ClosedIssue, CommentAuthorKind, IssueComment, IssueDraft, IssueId, IssueReadinessState, IssueTracker,
    IssueTransition, RepoId, SentBackBy, TrackerIssue,
};
use egregore_domain::spec::{Collapsible, with_spec};
use egregore_domain::triage::issue_rules::IssueType;

const DEFAULT_GRAPHQL_URL: &str = "https://api.linear.app/graphql";
const DEFAULT_OAUTH_TOKEN_URL: &str = "https://api.linear.app/oauth/token";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Authentication credentials supported by the Linear API.
#[derive(Clone)]
pub enum LinearAuth {
    ApiKey(String),
    OAuthClientCredentials { client_id: String, client_secret: String, token_url: String },
}

impl LinearAuth {
    /// Constructs OAuth client-credentials authentication using Linear's production token endpoint.
    #[must_use]
    pub fn oauth(client_id: impl Into<String>, client_secret: impl Into<String>) -> Self {
        Self::OAuthClientCredentials {
            client_id: client_id.into(),
            client_secret: client_secret.into(),
            token_url: DEFAULT_OAUTH_TOKEN_URL.to_owned(),
        }
    }
}

impl fmt::Debug for LinearAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ApiKey(_) => f.write_str("ApiKey([REDACTED])"),
            Self::OAuthClientCredentials { client_id, token_url, .. } => f
                .debug_struct("OAuthClientCredentials")
                .field("client_id", client_id)
                .field("token_url", token_url)
                .field("client_secret", &"[REDACTED]")
                .finish(),
        }
    }
}

/// Linear GraphQL client implementing [`IssueTracker`].
pub struct LinearAdapter {
    auth: LinearAuth,
    graphql_url: String,
    team_key: Option<String>,
    project: Option<String>,
    states: LinearStates,
    agent: ureq::Agent,
}

impl fmt::Debug for LinearAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinearAdapter")
            .field("auth", &self.auth)
            .field("graphql_url", &self.graphql_url)
            .field("team_key", &self.team_key)
            .field("project", &self.project)
            .field("states", &self.states)
            .finish()
    }
}

impl LinearAdapter {
    /// Creates a Linear adapter targeting `api.linear.app/graphql`.
    #[must_use]
    pub fn new(auth: LinearAuth, states: LinearStates) -> Self {
        Self::with_graphql_url(auth, DEFAULT_GRAPHQL_URL, states)
    }

    /// Creates a Linear adapter targeting a custom GraphQL endpoint (for integration tests).
    #[must_use]
    pub fn with_graphql_url(auth: LinearAuth, graphql_url: impl Into<String>, states: LinearStates) -> Self {
        let config =
            ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(REQUEST_TIMEOUT)).build();
        Self { auth, graphql_url: graphql_url.into(), team_key: None, project: None, states, agent: config.into() }
    }

    /// Sets the Linear team key used when listing queued issues or creating new issues.
    #[must_use]
    pub fn with_team_key(mut self, team_key: Option<String>) -> Self {
        self.team_key = team_key;
        self
    }

    /// Sets the Linear project, by name, that created issues join.
    #[must_use]
    pub fn with_project(mut self, project: Option<String>) -> Self {
        self.project = project;
        self
    }

    fn project_id(&self, name: &str) -> Result<String> {
        let query = r"
            query($name: String!) {
              projects(filter: {name: {eq: $name}}) { nodes { id } }
            }
        ";
        let data: ProjectLookupData = self.graphql(query, &serde_json::json!({ "name": name }))?;
        let mut ids = data.projects.nodes.into_iter().map(|p| p.id);
        match (ids.next(), ids.next()) {
            (Some(id), None) => Ok(id),
            (None, _) => Err(Error::Tracker(format!("Linear project `{name}` was not found"))),
            (Some(_), Some(_)) => Err(Error::Tracker(format!("Linear has more than one project named `{name}`"))),
        }
    }

    fn require_identifier(id: &IssueId) -> Result<&str> {
        match id {
            IssueId::Linear(ident) => Ok(ident.as_str()),
            IssueId::GitHub(n) | IssueId::GitLab(n) => {
                Err(Error::Tracker(format!("Linear tracker expected `TEAM-123` identifier, got numeric issue `#{n}`")))
            }
        }
    }

    fn authorization_header(&self) -> Result<String> {
        match &self.auth {
            LinearAuth::ApiKey(key) => Ok(key.clone()),
            LinearAuth::OAuthClientCredentials { client_id, client_secret, token_url } => {
                let mut response = self
                    .agent
                    .post(token_url)
                    .send_form([
                        ("grant_type", "client_credentials"),
                        ("scope", "read,write"),
                        ("client_id", client_id.as_str()),
                        ("client_secret", client_secret.as_str()),
                    ])
                    .map_err(|err| Error::Http(err.to_string()))?;

                let status = response.status().as_u16();
                if !(200..300).contains(&status) {
                    let body = response.body_mut().read_to_string().unwrap_or_else(|_| String::new());
                    return Err(Error::Tracker(format!("Linear OAuth failed with HTTP {status}: {body}")));
                }
                let parsed: OAuthTokenResponse = response
                    .body_mut()
                    .read_json()
                    .map_err(|err| Error::Tracker(format!("invalid Linear OAuth JSON: {err}")))?;
                Ok(format!("Bearer {}", parsed.access_token))
            }
        }
    }

    fn fetch_raw_issue(&self, identifier: &str) -> Result<RawLinearIssue> {
        let query = r"
            query($id: String!) {
              issue(id: $id) {
                id
                identifier
                title
                description
                state { name }
                labels { nodes { name } }
                comments { nodes { body createdAt user { name app } } }
                inverseRelations { nodes { type issue { identifier state { type } } } }
                team { states { nodes { id name } } }
              }
            }
        ";
        let data: IssueQueryData = self.graphql(query, &serde_json::json!({ "id": identifier }))?;
        data.issue.ok_or_else(|| Error::Tracker(format!("Linear issue `{identifier}` was not found")))
    }

    fn move_to_state(&self, raw: &RawLinearIssue, target_state: &str) -> Result<()> {
        let state_id =
            raw.team.states.nodes.iter().find(|s| s.name == target_state).map(|s| s.id.as_str()).ok_or_else(|| {
                Error::Tracker(format!("Linear team for {} has no state named `{target_state}`", raw.identifier))
            })?;

        let mutation = r"
            mutation($id: String!, $state: String!) {
              issueUpdate(id: $id, input: {stateId: $state}) { success }
            }
        ";
        let data: IssueUpdateData = self.graphql(mutation, &serde_json::json!({ "id": raw.id, "state": state_id }))?;
        if !data.issue_update.success {
            return Err(Error::Tracker(format!("Linear refused moving {} to `{target_state}`", raw.identifier)));
        }
        Ok(())
    }

    fn graphql<Resp: for<'de> Deserialize<'de>>(&self, query: &str, variables: &serde_json::Value) -> Result<Resp> {
        let auth_header = self.authorization_header()?;
        let payload = serde_json::json!({ "query": query, "variables": variables });
        let mut response = self
            .agent
            .post(&self.graphql_url)
            .header("Authorization", &auth_header)
            .header("Content-Type", "application/json")
            .send_json(&payload)
            .map_err(|err| Error::Http(err.to_string()))?;

        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let body = response.body_mut().read_to_string().unwrap_or_else(|_| String::new());
            return Err(Error::Tracker(format!("Linear GraphQL failed with HTTP {status}: {body}")));
        }

        let envelope: GraphQlEnvelope<Resp> = response
            .body_mut()
            .read_json()
            .map_err(|err| Error::Tracker(format!("invalid Linear GraphQL JSON: {err}")))?;

        if let Some(errors) = envelope.errors
            && !errors.is_empty()
        {
            let joined: Vec<String> = errors.into_iter().map(|e| e.message).collect();
            return Err(Error::Tracker(format!("Linear GraphQL errors: {}", joined.join("; "))));
        }

        envelope.data.ok_or_else(|| Error::Tracker("Linear GraphQL response had no `data` field".to_owned()))
    }
}

impl IssueTracker for LinearAdapter {
    fn get_issue(&self, id: &IssueId) -> Result<TrackerIssue> {
        let identifier = Self::require_identifier(id)?;
        let raw = self.fetch_raw_issue(identifier)?;

        let readiness_state = if raw.state.name == self.states.triage {
            IssueReadinessState::ReadyForTriage
        } else {
            IssueReadinessState::Other(format!("is in {}, not {}", raw.state.name, self.states.triage))
        };

        let labels: Vec<String> = raw.labels.nodes.into_iter().map(|l| l.name).collect();
        let issue_type = if labels.iter().any(|l| l.eq_ignore_ascii_case("Decision")) {
            Some(IssueType::Decision)
        } else if labels.iter().any(|l| l.eq_ignore_ascii_case("Research")) {
            Some(IssueType::Research)
        } else {
            None
        };

        let comments = raw
            .comments
            .nodes
            .into_iter()
            .map(|c| {
                let (author, author_kind) = match c.user {
                    Some(user) => {
                        let kind =
                            if user.app == Some(true) { CommentAuthorKind::Bot } else { CommentAuthorKind::Human };
                        (user.name, kind)
                    }
                    None => ("app".to_owned(), CommentAuthorKind::Bot),
                };
                IssueComment { author, body: c.body, created_at: c.created_at, author_kind }
            })
            .collect();

        let open_blockers = raw
            .inverse_relations
            .nodes
            .into_iter()
            .filter(|rel| rel.kind == "blocks" && rel.issue.state.kind != "completed")
            .map(|rel| rel.issue.identifier)
            .collect();

        Ok(TrackerIssue {
            id: IssueId::Linear(raw.identifier),
            title: raw.title,
            body: raw.description,
            readiness_state,
            labels,
            issue_type,
            comments,
            open_blockers,
        })
    }

    fn mark_ready(&self, id: &IssueId) -> Result<()> {
        let identifier = Self::require_identifier(id)?;
        let raw = self.fetch_raw_issue(identifier)?;
        self.move_to_state(&raw, &self.states.ready)
    }

    fn mark_not_ready(&self, id: &IssueId, by: SentBackBy, reasons: &[String]) -> Result<()> {
        let identifier = Self::require_identifier(id)?;
        let raw = self.fetch_raw_issue(identifier)?;
        self.move_to_state(&raw, &self.states.not_ready)?;

        let mut body = format!(
            "{} moved this issue back to {}. It is not ready for an agent:\n",
            by.name(),
            self.states.not_ready
        );
        for reason in reasons {
            body.push_str("\n- ");
            body.push_str(reason);
        }
        body.push_str(&format!("\n\nFix these and move the issue to {} again.", self.states.triage));

        let mutation = r"
            mutation($id: String!, $body: String!) {
              commentCreate(input: {issueId: $id, body: $body}) { success }
            }
        ";
        let data: CommentCreateData = self.graphql(mutation, &serde_json::json!({ "id": raw.id, "body": body }))?;
        if !data.comment_create.success {
            return Err(Error::Tracker(format!("Linear refused creating comment on {}", raw.identifier)));
        }
        Ok(())
    }

    fn write_spec(&self, id: &IssueId, spec: &str) -> Result<()> {
        let identifier = Self::require_identifier(id)?;
        let raw = self.fetch_raw_issue(identifier)?;
        let description = with_spec(raw.description.as_deref().unwrap_or_default(), spec, Collapsible::Linear);
        let mutation = r"
            mutation($id: String!, $description: String!) {
              issueUpdate(id: $id, input: {description: $description}) { success }
            }
        ";
        let variables = serde_json::json!({ "id": raw.id, "description": description });
        let data: IssueUpdateData = self.graphql(mutation, &variables)?;
        if !data.issue_update.success {
            return Err(Error::Tracker(format!("Linear refused writing the spec into {}", raw.identifier)));
        }
        Ok(())
    }

    fn list_open_issues(&self) -> Result<Vec<QueuedIssue>> {
        let team_key = self
            .team_key
            .as_deref()
            .ok_or_else(|| Error::Tracker("tracker.team_key is required to list open Linear issues".to_owned()))?;
        let query = r"
            query($team: String!, $states: [String!]) {
              issues(first: 100, filter: {team: {key: {eq: $team}}, state: {name: {in: $states}}}) {
                nodes {
                  identifier
                  title
                  priority
                  createdAt
                  branchName
                  state { name }
                  labels { nodes { name } }
                  inverseRelations { nodes { type issue { identifier state { type } } } }
                }
              }
            }
        ";
        let states = [
            self.states.triage.as_str(),
            self.states.not_ready.as_str(),
            self.states.ready.as_str(),
            self.states.claimed.as_str(),
        ];
        let data: OpenLinearIssuesData =
            self.graphql(query, &serde_json::json!({ "team": team_key, "states": states }))?;
        let placeholder_repo = RepoId::parse("linear/workspace")?;
        Ok(data
            .issues
            .nodes
            .into_iter()
            .filter_map(|node| {
                let stage = self.stage_for_state(&node.state.name)?;
                let labels: Vec<String> = node.labels.nodes.into_iter().map(|l| l.name).collect();
                let priority = match node.priority {
                    1 => Priority::P0,
                    2 => Priority::P1,
                    3 => Priority::P2,
                    4 => Priority::P3,
                    _other => Priority::Unset,
                };
                let open_blockers = node
                    .inverse_relations
                    .nodes
                    .into_iter()
                    .filter(|rel| rel.kind == "blocks" && rel.issue.state.kind != "completed")
                    .map(|rel| rel.issue.identifier)
                    .collect();
                Some(QueuedIssue {
                    repo: placeholder_repo.clone(),
                    issue_id: IssueId::Linear(node.identifier),
                    stage,
                    title: node.title,
                    priority,
                    issue_type: None,
                    labels,
                    created_at: node.created_at,
                    branch_hint: Some(node.branch_name),
                    open_blockers,
                    marked_ready_by: None,
                })
            })
            .collect())
    }

    fn claim_issue(&self, id: &IssueId) -> Result<IssueTransition> {
        let identifier = Self::require_identifier(id)?;
        let raw = self.fetch_raw_issue(identifier)?;
        self.move_to_state(&raw, &self.states.claimed)?;
        Ok(IssueTransition::State { to: self.states.claimed.clone() })
    }

    fn skip_triage(&self, _id: &IssueId, _note: &str) -> Result<()> {
        Err(Error::Tracker("skipping issue triage is not supported on Linear yet".to_owned()))
    }

    fn refuse_label(&self, _id: &IssueId, _label: EgregoreLabel, _note: &str) -> Result<()> {
        Err(Error::Tracker("refusing issue labels is not supported on Linear yet".to_owned()))
    }

    fn list_closed_unreleased_issues(&self) -> Result<Vec<ClosedIssue>> {
        // Linear issues track stages via workflow state, which closing the issue replaces.
        Ok(Vec::new())
    }

    fn release_issue(&self, id: &IssueId, _labels: &[String]) -> Result<()> {
        Err(Error::Tracker(format!("Linear issue {id} has no stage labels to release")))
    }

    fn create_issue(&self, draft: &IssueDraft) -> Result<IssueId> {
        let team_key = self
            .team_key
            .as_deref()
            .ok_or_else(|| Error::Tracker("tracker.team_key is required to create Linear issues".to_owned()))?;
        let team_query = r"
            query($key: String!) {
              teams(filter: {key: {eq: $key}}) { nodes { id } }
            }
        ";
        let team_data: TeamLookupData = self.graphql(team_query, &serde_json::json!({ "key": team_key }))?;
        let team_id = team_data
            .teams
            .nodes
            .into_iter()
            .next()
            .map(|t| t.id)
            .ok_or_else(|| Error::Tracker(format!("Linear team `{team_key}` was not found")))?;

        let project_id = self.project.as_deref().map(|name| self.project_id(name)).transpose()?;
        let priority = match draft.priority {
            Priority::P0 => 1,
            Priority::P1 => 2,
            Priority::P2 => 3,
            Priority::P3 => 4,
            Priority::Unset => 0,
        };
        let mutation = r"
            mutation($teamId: String!, $title: String!, $description: String!, $priority: Int!, $projectId: String) {
              issueCreate(input: {teamId: $teamId, title: $title, description: $description, priority: $priority, projectId: $projectId}) {
                success
                issue { identifier }
              }
            }
        ";
        let data: IssueCreateData = self.graphql(
            mutation,
            &serde_json::json!({
                "teamId": team_id,
                "title": draft.title,
                "description": draft.body,
                "priority": priority,
                "projectId": project_id,
            }),
        )?;
        if !data.issue_create.success {
            return Err(Error::Tracker("Linear refused creating issue".to_owned()));
        }
        let ident = data
            .issue_create
            .issue
            .map(|i| i.identifier)
            .ok_or_else(|| Error::Tracker("Linear issueCreate returned no identifier".to_owned()))?;
        Ok(IssueId::Linear(ident))
    }
}

#[derive(Debug, Deserialize)]
struct OAuthTokenResponse {
    access_token: String,
}

#[derive(Debug, Deserialize)]
struct GraphQlEnvelope<T> {
    data: Option<T>,
    errors: Option<Vec<GraphQlError>>,
}

#[derive(Debug, Deserialize)]
struct GraphQlError {
    message: String,
}

#[derive(Debug, Deserialize)]
struct IssueQueryData {
    issue: Option<RawLinearIssue>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawLinearIssue {
    id: String,
    identifier: String,
    title: String,
    description: Option<String>,
    state: NamedNode,
    labels: Nodes<NamedNode>,
    comments: Nodes<RawLinearComment>,
    inverse_relations: Nodes<RawInverseRelation>,
    team: RawTeam,
}

#[derive(Debug, Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

#[derive(Debug, Deserialize)]
struct NamedNode {
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawLinearComment {
    body: String,
    created_at: String,
    user: Option<RawLinearUser>,
}

#[derive(Debug, Deserialize)]
struct RawLinearUser {
    name: String,
    app: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct RawInverseRelation {
    #[serde(rename = "type")]
    kind: String,
    issue: RawRelatedIssue,
}

#[derive(Debug, Deserialize)]
struct RawRelatedIssue {
    identifier: String,
    state: RawStateType,
}

#[derive(Debug, Deserialize)]
struct RawStateType {
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Debug, Deserialize)]
struct RawTeam {
    states: Nodes<RawWorkflowState>,
}

#[derive(Debug, Deserialize)]
struct RawWorkflowState {
    id: String,
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IssueUpdateData {
    issue_update: SuccessFlag,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommentCreateData {
    comment_create: SuccessFlag,
}

#[derive(Debug, Deserialize)]
struct SuccessFlag {
    success: bool,
}

impl LinearAdapter {
    fn stage_for_state(&self, name: &str) -> Option<IssueStage> {
        if name == self.states.triage {
            Some(IssueStage::Triage)
        } else if name == self.states.not_ready {
            Some(IssueStage::UnderSpecified)
        } else if name == self.states.ready {
            Some(IssueStage::Ready)
        } else if name == self.states.claimed {
            Some(IssueStage::InProgress)
        } else {
            None
        }
    }
}

#[derive(Debug, Deserialize)]
struct OpenLinearIssuesData {
    issues: Nodes<OpenLinearIssueNode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenLinearIssueNode {
    identifier: String,
    title: String,
    priority: u8,
    created_at: String,
    branch_name: String,
    state: NamedNode,
    labels: Nodes<NamedNode>,
    inverse_relations: Nodes<RawInverseRelation>,
}

#[derive(Debug, Deserialize)]
struct TeamLookupData {
    teams: Nodes<IdNode>,
}

#[derive(Debug, Deserialize)]
struct ProjectLookupData {
    projects: Nodes<IdNode>,
}

#[derive(Debug, Deserialize)]
struct IdNode {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IssueCreateData {
    issue_create: IssueCreatePayload,
}

#[derive(Debug, Deserialize)]
struct IssueCreatePayload {
    success: bool,
    issue: Option<IdentifierNode>,
}

#[derive(Debug, Deserialize)]
struct IdentifierNode {
    identifier: String,
}
