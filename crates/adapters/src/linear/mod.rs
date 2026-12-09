//! Linear GraphQL adapter implementing [`IssueTracker`] for work and Linear-backed repositories.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use egregore_domain::config::{AssigneeFilter, LinearStates, TrackerConfig};
use egregore_domain::daemon::{QueuedIssue, Stage};
use egregore_domain::error::{Error, Result};
use egregore_domain::labels::{EgregoreLabel, LabelSpec, Priority};
use egregore_domain::ports::{
    ClosedIssue, CommentAuthorKind, IssueComment, IssueDraft, IssueId, IssueReadinessState, IssueStageState,
    IssueTracker, IssueTransition, RepoId, SentBackBy, TrackerIssue,
};
use egregore_domain::spec::{Collapsible, with_spec};
use egregore_domain::triage::issue_rules::IssueType;

const DEFAULT_GRAPHQL_URL: &str = "https://api.linear.app/graphql";
const DEFAULT_OAUTH_TOKEN_URL: &str = "https://api.linear.app/oauth/token";
const OAUTH_CACHE_FILENAME: &str = "linear-app-token.json";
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
    assignee: AssigneeFilter,
    maintainer: Option<String>,
    states: LinearStates,
    oauth_cache_path: Option<PathBuf>,
    cached_oauth_token: Mutex<Option<String>>,
    agent: ureq::Agent,
}

impl fmt::Debug for LinearAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinearAdapter")
            .field("auth", &self.auth)
            .field("graphql_url", &self.graphql_url)
            .field("team_key", &self.team_key)
            .field("project", &self.project)
            .field("assignee", &self.assignee)
            .field("maintainer", &self.maintainer)
            .field("states", &self.states)
            .field("oauth_cache_path", &self.oauth_cache_path)
            .finish_non_exhaustive()
    }
}

#[derive(Serialize, Deserialize)]
struct CachedLinearToken {
    client_id: String,
    access_token: String,
}

impl LinearAdapter {
    /// Creates a Linear adapter targeting `api.linear.app/graphql`.
    #[must_use]
    pub fn new(auth: LinearAuth, states: LinearStates) -> Self {
        let mut adapter = Self::with_graphql_url(auth, DEFAULT_GRAPHQL_URL, states);
        adapter.oauth_cache_path =
            crate::xdg_path("XDG_CACHE_HOME", &[".cache"], OAUTH_CACHE_FILENAME, "the Linear app token cache").ok();
        adapter
    }

    /// Creates a Linear adapter targeting a custom GraphQL endpoint (for integration tests).
    #[must_use]
    pub fn with_graphql_url(auth: LinearAuth, graphql_url: impl Into<String>, states: LinearStates) -> Self {
        let config =
            ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(REQUEST_TIMEOUT)).build();
        Self {
            auth,
            graphql_url: graphql_url.into(),
            team_key: None,
            project: None,
            assignee: AssigneeFilter::Any,
            maintainer: None,
            states,
            oauth_cache_path: None,
            cached_oauth_token: Mutex::new(None),
            agent: config.into(),
        }
    }

    /// Scopes the adapter to the team, project, assignee filter, and maintainer that `[tracker]` names.
    #[must_use]
    pub fn with_tracker(mut self, tracker: &TrackerConfig) -> Self {
        self.team_key.clone_from(&tracker.team_key);
        self.project.clone_from(&tracker.project);
        self.assignee = tracker.assignee;
        self.maintainer.clone_from(&tracker.maintainer);
        self
    }

    /// Sets the maintainer identifier (email, display name, or full name) matched against Linear history actors.
    #[must_use]
    pub fn with_maintainer(mut self, maintainer: Option<String>) -> Self {
        self.maintainer = maintainer;
        self
    }

    /// Sets an explicit on-disk cache path for Linear client-credentials OAuth tokens.
    #[must_use]
    pub fn with_oauth_cache_path(mut self, path: PathBuf) -> Self {
        self.oauth_cache_path = Some(path);
        self
    }

    /// Sets the Linear team key used when listing queued issues or creating new issues.
    #[must_use]
    pub fn with_team_key(mut self, team_key: Option<String>) -> Self {
        self.team_key = team_key;
        self
    }

    /// Sets the Linear project, by name, that listed issues come from and created issues join.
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
                let mut guard = self
                    .cached_oauth_token
                    .lock()
                    .map_err(|err| Error::Tracker(format!("Linear OAuth token lock poisoned: {err}")))?;
                if let Some(token) = guard.as_ref() {
                    return Ok(format!("Bearer {token}"));
                }
                if let Some(path) = &self.oauth_cache_path
                    && let Some(entry) = read_cached_linear_token(path)
                    && entry.client_id == *client_id
                {
                    let header = format!("Bearer {}", entry.access_token);
                    *guard = Some(entry.access_token);
                    return Ok(header);
                }

                let access_token = self.fetch_oauth_token(token_url, client_id, client_secret)?;
                if let Some(path) = &self.oauth_cache_path {
                    let cached = CachedLinearToken { client_id: client_id.clone(), access_token: access_token.clone() };
                    crate::write_private_json(path, &cached, "Linear OAuth token cache")?;
                }
                let header = format!("Bearer {access_token}");
                *guard = Some(access_token);
                Ok(header)
            }
        }
    }

    fn fetch_oauth_token(&self, token_url: &str, client_id: &str, client_secret: &str) -> Result<String> {
        let mut response = self
            .agent
            .post(token_url)
            .send_form([
                ("grant_type", "client_credentials"),
                ("scope", "read,write"),
                ("client_id", client_id),
                ("client_secret", client_secret),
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
        Ok(parsed.access_token)
    }

    fn invalidate_oauth_token(&self) {
        if let Ok(mut guard) = self.cached_oauth_token.lock() {
            *guard = None;
        }
        if let Some(path) = &self.oauth_cache_path {
            let _removed = fs::remove_file(path);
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
                assignee { id }
                labels { nodes { name } }
                comments { nodes { body createdAt user { name app } } }
                inverseRelations { nodes { type issue { identifier state { type } } } }
                history(last: 25) {
                  nodes {
                    createdAt
                    fromState { name }
                    toState { name }
                    actor { id name displayName email app }
                    botActor { name type subType }
                  }
                }
                team { id key states { nodes { id name type } } }
              }
            }
        ";
        let data: IssueQueryData = self.graphql(query, &serde_json::json!({ "id": identifier }))?;
        data.issue.ok_or_else(|| Error::Tracker(format!("Linear issue `{identifier}` was not found")))
    }

    fn move_to_state(&self, raw: &RawLinearIssue, target_state: &str) -> Result<()> {
        self.update_issue(raw, target_state, None)
    }

    /// Moves the issue to `target_state` and, when `assignee_id` is set, assigns it in the same update.
    fn update_issue(&self, raw: &RawLinearIssue, target_state: &str, assignee_id: Option<&str>) -> Result<()> {
        let state_id =
            raw.team.states.nodes.iter().find(|s| s.name == target_state).map(|s| s.id.as_str()).ok_or_else(|| {
                Error::Tracker(format!("Linear team for {} has no state named `{target_state}`", raw.identifier))
            })?;

        let mut input = serde_json::Map::new();
        input.insert("stateId".to_owned(), state_id.into());
        if let Some(assignee_id) = assignee_id {
            input.insert("assigneeId".to_owned(), assignee_id.into());
        }
        self.send_issue_update(raw, &input, &format!("moving {} to `{target_state}`", raw.identifier))
    }

    /// Sends one `issueUpdate` with `input`, naming `change` when Linear refuses it.
    fn send_issue_update(
        &self,
        raw: &RawLinearIssue,
        input: &serde_json::Map<String, serde_json::Value>,
        change: &str,
    ) -> Result<()> {
        let mutation = r"
            mutation($id: String!, $input: IssueUpdateInput!) {
              issueUpdate(id: $id, input: $input) { success }
            }
        ";
        let data: IssueUpdateData = self.graphql(mutation, &serde_json::json!({ "id": raw.id, "input": input }))?;
        if !data.issue_update.success {
            return Err(Error::Tracker(format!("Linear refused {change}")));
        }
        Ok(())
    }

    /// Returns the id of the issue team's first workflow state of type `completed`.
    fn completed_state(raw: &RawLinearIssue) -> Result<&str> {
        raw.team.states.nodes.iter().find(|s| s.kind == "completed").map(|s| s.id.as_str()).ok_or_else(|| {
            Error::Tracker(format!(
                "Linear team {} has no completed state to close {} in",
                raw.team.key, raw.identifier
            ))
        })
    }

    /// Returns the id of `name` on the issue's team or the workspace, if one exists.
    fn find_team_label_id(&self, raw: &RawLinearIssue, name: &str) -> Result<Option<String>> {
        let query = r"
            query($name: String!) {
              issueLabels(filter: {name: {eq: $name}}) { nodes { id team { id } } }
            }
        ";
        let data: IssueLabelsData = self.graphql(query, &serde_json::json!({ "name": name }))?;
        Ok(data
            .issue_labels
            .nodes
            .into_iter()
            .find(|label| match &label.team {
                Some(team) => team.id == raw.team.id,
                None => true,
            })
            .map(|label| label.id))
    }

    /// Returns the id of `spec`'s label on the issue's team or the workspace, creating it on the team when neither has it.
    ///
    /// `egregore sync` reaches only the forge, so a Linear workspace gets the label the first time it is needed.
    fn team_label_id(&self, raw: &RawLinearIssue, spec: LabelSpec) -> Result<String> {
        match self.find_team_label_id(raw, spec.name)? {
            Some(id) => Ok(id),
            None => self.create_team_label(raw, spec),
        }
    }

    fn create_team_label(&self, raw: &RawLinearIssue, spec: LabelSpec) -> Result<String> {
        let mutation = r"
            mutation($input: IssueLabelCreateInput!) {
              issueLabelCreate(input: $input) { success issueLabel { id } }
            }
        ";
        let input = serde_json::json!({
            "name": spec.name,
            "color": format!("#{}", spec.color),
            "description": spec.description,
            "teamId": raw.team.id,
        });
        let data: IssueLabelCreateData = self.graphql(mutation, &serde_json::json!({ "input": input }))?;
        match data.issue_label_create {
            LabelCreatePayload { success: true, issue_label: Some(label) } => Ok(label.id),
            LabelCreatePayload { .. } => {
                Err(Error::Tracker(format!("Linear refused creating label `{}` on team {}", spec.name, raw.team.key)))
            }
        }
    }

    fn create_comment(&self, raw: &RawLinearIssue, body: &str) -> Result<()> {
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

    /// Returns the viewer that a passing triage assigns, or none when the filter or an existing assignee says to leave it.
    fn assignee_on_ready(&self, raw: &RawLinearIssue) -> Result<Option<String>> {
        match (self.assignee, &raw.assignee) {
            (AssigneeFilter::ViewerOrNull, None) => self.viewer_id().map(Some),
            (AssigneeFilter::ViewerOrNull, Some(_)) | (AssigneeFilter::Any, _) => Ok(None),
        }
    }

    fn viewer_id(&self) -> Result<String> {
        let data: ViewerData = self.graphql("query { viewer { id } }", &serde_json::json!({}))?;
        Ok(data.viewer.id)
    }

    /// Builds the `IssueFilter` for the team's staged issues, narrowed by the configured project and assignee.
    fn open_issues_filter(&self, team_key: &str) -> Result<serde_json::Value> {
        let states = [
            self.states.triage.as_str(),
            self.states.not_ready.as_str(),
            self.states.ready.as_str(),
            self.states.claimed.as_str(),
        ];
        let mut filter = serde_json::Map::new();
        filter.insert("team".to_owned(), serde_json::json!({ "key": { "eq": team_key } }));
        filter.insert("state".to_owned(), serde_json::json!({ "name": { "in": states } }));
        if let Some(name) = &self.project {
            filter.insert("project".to_owned(), serde_json::json!({ "id": { "eq": self.project_id(name)? } }));
        }
        if self.assignee == AssigneeFilter::ViewerOrNull {
            filter.insert(
                "or".to_owned(),
                serde_json::json!([{ "assignee": { "null": true } }, { "assignee": { "isMe": { "eq": true } } }]),
            );
        }
        Ok(filter.into())
    }

    fn graphql<Resp: for<'de> Deserialize<'de>>(&self, query: &str, variables: &serde_json::Value) -> Result<Resp> {
        let payload = serde_json::json!({ "query": query, "variables": variables });
        for attempt in 0..2_u8 {
            let auth_header = self.authorization_header()?;
            let mut response = self
                .agent
                .post(&self.graphql_url)
                .header("Authorization", &auth_header)
                .header("Content-Type", "application/json")
                .send_json(&payload)
                .map_err(|err| Error::Http(err.to_string()))?;

            let status = response.status().as_u16();
            if status == 401 && attempt == 0 && matches!(self.auth, LinearAuth::OAuthClientCredentials { .. }) {
                self.invalidate_oauth_token();
                continue;
            }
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

            return envelope
                .data
                .ok_or_else(|| Error::Tracker("Linear GraphQL response had no `data` field".to_owned()));
        }
        Err(Error::Tracker("Linear GraphQL request failed after OAuth token refresh".to_owned()))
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

    fn mark_ready(&self, id: &IssueId, note: Option<&str>) -> Result<()> {
        let identifier = Self::require_identifier(id)?;
        let raw = self.fetch_raw_issue(identifier)?;
        let assignee = self.assignee_on_ready(&raw)?;
        self.update_issue(&raw, &self.states.ready, assignee.as_deref())?;
        match note {
            Some(note) => self.create_comment(&raw, note),
            None => Ok(()),
        }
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
        self.create_comment(&raw, &body)
    }

    fn close_as_solved(&self, id: &IssueId, comment: &str) -> Result<()> {
        let identifier = Self::require_identifier(id)?;
        let raw = self.fetch_raw_issue(identifier)?;
        let completed = Self::completed_state(&raw)?;
        let label = self.team_label_id(&raw, EgregoreLabel::Duplicate.spec())?;
        self.create_comment(&raw, comment)?;
        let mut input = serde_json::Map::new();
        input.insert("stateId".to_owned(), completed.into());
        // Send `addedLabelIds`, not `labelIds`, which would drop the issue's other labels.
        input.insert("addedLabelIds".to_owned(), serde_json::json!([label]));
        self.send_issue_update(&raw, &input, &format!("closing {} as already solved", raw.identifier))
    }

    fn write_spec(&self, id: &IssueId, spec: &str) -> Result<()> {
        let identifier = Self::require_identifier(id)?;
        let raw = self.fetch_raw_issue(identifier)?;
        let description = with_spec(raw.description.as_deref().unwrap_or_default(), spec, Collapsible::Linear);
        let mut input = serde_json::Map::new();
        input.insert("description".to_owned(), description.into());
        self.send_issue_update(&raw, &input, &format!("writing the spec into {}", raw.identifier))
    }

    fn list_open_issues(&self) -> Result<Vec<QueuedIssue>> {
        let team_key = self
            .team_key
            .as_deref()
            .ok_or_else(|| Error::Tracker("tracker.team_key is required to list open Linear issues".to_owned()))?;
        let query = r"
            query($filter: IssueFilter!) {
              issues(first: 100, filter: $filter) {
                nodes {
                  identifier
                  title
                  priority
                  createdAt
                  branchName
                  state { name }
                  labels { nodes { name } }
                  inverseRelations { nodes { type issue { identifier state { type } } } }
                  history(last: 25) {
                    nodes {
                      createdAt
                      fromState { name }
                      toState { name }
                      actor { id name displayName email app }
                      botActor { name type subType }
                    }
                  }
                }
              }
            }
        ";
        let filter = self.open_issues_filter(team_key)?;
        let data: OpenLinearIssuesData = self.graphql(query, &serde_json::json!({ "filter": filter }))?;
        let placeholder_repo = RepoId::parse("linear/workspace")?;
        Ok(data
            .issues
            .nodes
            .into_iter()
            .filter_map(|node| {
                let stage = self.stage_for_state(&node.state.name)?;
                let (stage_actor, previous_stage) =
                    self.stage_transition_from_history(&node.state.name, &node.history.nodes);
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
                    stage_actor,
                    previous_stage,
                    label_actors: Vec::new(),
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

    fn drop_claim(&self, id: &IssueId, note: &str) -> Result<()> {
        let identifier = Self::require_identifier(id)?;
        let raw = self.fetch_raw_issue(identifier)?;
        self.move_to_state(&raw, &self.states.not_ready)?;
        self.create_comment(&raw, note)
    }

    fn move_issue_labels(
        &self,
        id: &IssueId,
        _removed: &[EgregoreLabel],
        _added: &[EgregoreLabel],
    ) -> Result<IssueTransition> {
        Err(Error::Tracker(format!("Linear issue {id} moves by workflow state, not by stage labels")))
    }

    fn stage(&self, id: &IssueId) -> Result<IssueStageState> {
        let identifier = Self::require_identifier(id)?;
        let raw = self.fetch_raw_issue(identifier)?;
        let stage = self.stage_for_state(&raw.state.name).ok_or_else(|| {
            Error::Tracker(format!("Linear issue `{identifier}` is in unmapped state `{}`", raw.state.name))
        })?;
        let (actor, previous_stage) = self.stage_transition_from_history(&raw.state.name, &raw.history.nodes);
        Ok(IssueStageState { stage, actor, previous_stage })
    }

    fn set_stage(&self, id: &IssueId, stage: Stage) -> Result<IssueTransition> {
        let identifier = Self::require_identifier(id)?;
        let raw = self.fetch_raw_issue(identifier)?;
        let target_name = self.state_name_for_stage(stage);
        if raw.team.states.nodes.iter().any(|state| state.name == target_name) {
            self.move_to_state(&raw, target_name)?;
            return Ok(IssueTransition::State { to: target_name.to_owned() });
        }
        if stage == Stage::Closed {
            let completed_id = Self::completed_state(&raw)?;
            let completed_name = raw
                .team
                .states
                .nodes
                .iter()
                .find(|s| s.id == completed_id)
                .map_or_else(|| self.states.closed.clone(), |s| s.name.clone());
            let mut input = serde_json::Map::new();
            input.insert("stateId".to_owned(), completed_id.into());
            self.send_issue_update(&raw, &input, &format!("moving {} to `{completed_name}`", raw.identifier))?;
            return Ok(IssueTransition::State { to: completed_name });
        }
        self.move_to_state(&raw, target_name)?;
        Ok(IssueTransition::State { to: target_name.to_owned() })
    }

    fn revert_stage(&self, id: &IssueId, to: Stage, note: &str) -> Result<IssueTransition> {
        let identifier = Self::require_identifier(id)?;
        let raw = self.fetch_raw_issue(identifier)?;
        let target_name = self.state_name_for_stage(to);
        self.move_to_state(&raw, target_name)?;
        self.create_comment(&raw, note)?;
        Ok(IssueTransition::State { to: target_name.to_owned() })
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

    fn mark_awaiting_decision(&self, id: &IssueId) -> Result<()> {
        let identifier = Self::require_identifier(id)?;
        let raw = self.fetch_raw_issue(identifier)?;
        let label = self.team_label_id(&raw, EgregoreLabel::AwaitingDecision.spec())?;
        let mut input = serde_json::Map::new();
        input.insert("addedLabelIds".to_owned(), serde_json::json!([label]));
        self.send_issue_update(
            &raw,
            &input,
            &format!("adding `{}` to {}", EgregoreLabel::AwaitingDecision.name(), raw.identifier),
        )
    }

    fn clear_awaiting_decision(&self, id: &IssueId) -> Result<()> {
        let identifier = Self::require_identifier(id)?;
        let raw = self.fetch_raw_issue(identifier)?;
        let Some(label) = self.find_team_label_id(&raw, EgregoreLabel::AwaitingDecision.name())? else {
            return Ok(());
        };
        let mut input = serde_json::Map::new();
        input.insert("removedLabelIds".to_owned(), serde_json::json!([label]));
        self.send_issue_update(
            &raw,
            &input,
            &format!("removing `{}` from {}", EgregoreLabel::AwaitingDecision.name(), raw.identifier),
        )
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
    assignee: Option<IdNode>,
    labels: Nodes<NamedNode>,
    comments: Nodes<RawLinearComment>,
    inverse_relations: Nodes<RawInverseRelation>,
    #[serde(default)]
    history: Nodes<RawIssueHistory>,
    team: RawTeam,
}

#[derive(Debug, Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

impl<T> Default for Nodes<T> {
    fn default() -> Self {
        Self { nodes: Vec::new() }
    }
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
    id: String,
    key: String,
    states: Nodes<RawWorkflowState>,
}

#[derive(Debug, Deserialize)]
struct RawWorkflowState {
    id: String,
    name: String,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IssueLabelsData {
    issue_labels: Nodes<RawIssueLabel>,
}

#[derive(Debug, Deserialize)]
struct RawIssueLabel {
    id: String,
    team: Option<IdNode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IssueLabelCreateData {
    issue_label_create: LabelCreatePayload,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LabelCreatePayload {
    success: bool,
    issue_label: Option<IdNode>,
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

fn read_cached_linear_token(path: &Path) -> Option<CachedLinearToken> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

impl LinearAdapter {
    fn stage_for_state(&self, name: &str) -> Option<Stage> {
        if name == self.states.triage {
            Some(Stage::Triage)
        } else if name == self.states.not_ready {
            Some(Stage::UnderSpecified)
        } else if name == self.states.ready {
            Some(Stage::Ready)
        } else if name == self.states.claimed {
            Some(Stage::InProgress)
        } else if name == self.states.closed {
            Some(Stage::Closed)
        } else {
            None
        }
    }

    fn state_name_for_stage(&self, stage: Stage) -> &str {
        match stage {
            Stage::Triage => &self.states.triage,
            Stage::UnderSpecified => &self.states.not_ready,
            Stage::Ready => &self.states.ready,
            Stage::InProgress => &self.states.claimed,
            Stage::Closed => &self.states.closed,
        }
    }

    fn stage_transition_from_history(
        &self,
        current_state: &str,
        history: &[RawIssueHistory],
    ) -> (Option<String>, Option<Stage>) {
        // Pick the latest history entry whose target state is `current_state`, breaking timestamp ties by later index.
        let latest = history
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.to_state.as_ref().is_some_and(|s| s.name == current_state))
            .max_by(|(idx_a, a), (idx_b, b)| a.created_at.cmp(&b.created_at).then_with(|| idx_a.cmp(idx_b)))
            .map(|(_, entry)| entry);
        let Some(entry) = latest else {
            return (None, None);
        };
        let actor = self.history_actor(entry);
        let previous = entry.from_state.as_ref().and_then(|s| self.stage_for_state(&s.name));
        (actor, previous)
    }

    fn history_actor(&self, entry: &RawIssueHistory) -> Option<String> {
        if let Some(bot) = &entry.bot_actor {
            return Some(format!("{}[bot]", bot.name));
        }
        let user = entry.actor.as_ref()?;
        if user.app == Some(true) {
            return Some(format!("{}[bot]", user.name));
        }
        if let Some(expected) = self.maintainer.as_deref() {
            for candidate in
                [user.email.as_deref(), user.display_name.as_deref(), Some(user.name.as_str())].into_iter().flatten()
            {
                if candidate.eq_ignore_ascii_case(expected) {
                    return Some(candidate.to_owned());
                }
            }
        }
        user.display_name
            .clone()
            .or_else(|| (!user.name.is_empty()).then(|| user.name.clone()))
            .or_else(|| user.email.clone())
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawIssueHistory {
    #[serde(default)]
    created_at: String,
    from_state: Option<NamedNode>,
    to_state: Option<NamedNode>,
    actor: Option<RawHistoryUser>,
    bot_actor: Option<RawBotActor>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawHistoryUser {
    name: String,
    display_name: Option<String>,
    email: Option<String>,
    app: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct RawBotActor {
    name: String,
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
    #[serde(default)]
    history: Nodes<RawIssueHistory>,
}

#[derive(Debug, Deserialize)]
struct TeamLookupData {
    teams: Nodes<IdNode>,
}

#[derive(Debug, Deserialize)]
struct ViewerData {
    viewer: IdNode,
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
