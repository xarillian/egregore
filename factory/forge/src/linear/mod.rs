//! Linear GraphQL adapter implementing [`egregore_factory_rules::ports::IssueTracker`].

mod pickup;
mod relations;
mod tracker;
mod types;

#[cfg(test)]
mod tests;

use types::*;

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use egregore_factory_rules::config::{LinearStates, TrackerConfig};
use egregore_factory_rules::daemon::Stage;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::labels::{LabelNames, LabelSpec};
use egregore_factory_rules::pickup::PickupFilter;
use egregore_factory_rules::ports::IssueId;

use crate::http::TransportResult as _;

const DEFAULT_GRAPHQL_URL: &str = "https://api.linear.app/graphql";
const DEFAULT_OAUTH_TOKEN_URL: &str = "https://api.linear.app/oauth/token";
const OAUTH_CACHE_FILENAME: &str = "linear-app-token.json";

/// Authentication credentials supported by the Linear API.
#[derive(Clone)]

pub enum LinearAuth {
    ApiKey(String),
    /// A ready `Authorization` header value, such as the one the egregore daemon hands agents.
    Header(String),
    OAuthClientCredentials {
        client_id: String,
        client_secret: String,
        token_url: String,
    },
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
            Self::Header(_) => f.write_str("Header([REDACTED])"),
            Self::OAuthClientCredentials { client_id, token_url, .. } => f
                .debug_struct("OAuthClientCredentials")
                .field("client_id", client_id)
                .field("token_url", token_url)
                .field("client_secret", &"[REDACTED]")
                .finish(),
        }
    }
}

/// Linear GraphQL client implementing [`egregore_factory_rules::ports::IssueTracker`].
pub struct LinearAdapter {
    auth: LinearAuth,
    graphql_url: String,
    team_key: Option<String>,
    project: Option<String>,
    pickup: PickupFilter,
    maintainer: Option<String>,
    states: LinearStates,
    labels: LabelNames,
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
            .field("pickup", &self.pickup)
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
            crate::http::xdg_path("XDG_CACHE_HOME", &[".cache"], OAUTH_CACHE_FILENAME, "the Linear app token cache")
                .ok();
        adapter
    }

    /// Creates a Linear adapter targeting a custom GraphQL endpoint (for integration tests).
    #[must_use]
    pub fn with_graphql_url(auth: LinearAuth, graphql_url: impl Into<String>, states: LinearStates) -> Self {
        Self {
            auth,
            graphql_url: graphql_url.into(),
            team_key: None,
            project: None,
            pickup: PickupFilter::default(),
            maintainer: None,
            states,
            labels: LabelNames::default(),
            oauth_cache_path: None,
            cached_oauth_token: Mutex::new(None),
            agent: crate::http::agent(),
        }
    }

    /// Scopes the adapter to the team and maintainer that `[tracker]` names.
    #[must_use]
    pub fn with_tracker(mut self, tracker: &TrackerConfig) -> Self {
        self.team_key.clone_from(&tracker.team_key);
        self.maintainer.clone_from(&tracker.maintainer);
        self
    }

    /// Lists unclaimed issues only when they pass `pickup`, and files new issues into its project, so the daemon picks
    /// up from the project it files into.
    #[must_use]
    pub fn with_pickup(mut self, pickup: PickupFilter) -> Self {
        self.project = pickup.project().map(str::to_owned);
        self.pickup = pickup;
        self
    }

    /// Uses the project's own name for the duplicate label.
    #[must_use]
    pub fn with_labels(mut self, labels: LabelNames) -> Self {
        self.labels = labels;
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

    /// Sets the Linear project, by name, that created issues join. Listing follows the pickup filter's project.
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
            IssueId::GitHub(n) | IssueId::GitLab(n) | IssueId::Forgejo(n) => {
                Err(Error::Tracker(format!("Linear tracker expected `TEAM-123` identifier, got numeric issue `#{n}`")))
            }
        }
    }

    /// Returns the `Authorization` header value this adapter sends, minting an app token first when it authenticates as
    /// an OAuth app and holds none.
    ///
    /// # Errors
    ///
    /// Returns an error when minting the app token fails.
    pub fn authorization_header(&self) -> Result<String> {
        match &self.auth {
            LinearAuth::ApiKey(key) | LinearAuth::Header(key) => Ok(key.clone()),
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
                    crate::http::write_private_json(path, &cached, "Linear OAuth token cache")?;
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
            .transport()?;

        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let body = crate::http::error_body(&mut response);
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
    fn team_label_id(&self, raw: &RawLinearIssue, spec: &LabelSpec) -> Result<String> {
        match self.find_team_label_id(raw, &spec.name)? {
            Some(id) => Ok(id),
            None => self.create_team_label(raw, spec),
        }
    }

    fn create_team_label(&self, raw: &RawLinearIssue, spec: &LabelSpec) -> Result<String> {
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
        if self.pickup.assigns_viewer_on_ready() && raw.assignee.is_none() {
            return self.viewer_id().map(Some);
        }
        Ok(None)
    }

    /// Returns the viewer that a claim assigns, or none when the issue already has an assignee.
    fn assignee_on_claim(&self, raw: &RawLinearIssue) -> Result<Option<String>> {
        match raw.assignee {
            Some(_) => Ok(None),
            None => self.viewer_id().map(Some),
        }
    }

    fn viewer_id(&self) -> Result<String> {
        let data: ViewerData = self.graphql("query { viewer { id } }", &serde_json::json!({}))?;
        Ok(data.viewer.id)
    }

    /// Builds the `IssueFilter` for the team's staged issues: every claimed one, and the unclaimed ones that pass the
    /// pickup filter.
    fn open_issues_filter(&self, team_key: &str) -> Result<serde_json::Value> {
        let states = pickup::ListedStates {
            unclaimed: [self.states.triage.as_str(), self.states.not_ready.as_str(), self.states.ready.as_str()],
            claimed: self.states.claimed.as_str(),
        };
        let project_id = self.pickup.project().map(|name| self.project_id(name)).transpose()?;
        pickup::open_issues_filter(&self.pickup, team_key, &states, self.maintainer.as_deref(), project_id.as_deref())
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
                .transport()?;

            let status = response.status().as_u16();
            if status == 401 && attempt == 0 && matches!(self.auth, LinearAuth::OAuthClientCredentials { .. }) {
                self.invalidate_oauth_token();
                continue;
            }
            if !(200..300).contains(&status) {
                let body = crate::http::error_body(&mut response);
                return Err(Error::Tracker(format!("Linear GraphQL failed with HTTP {status}: {body}")));
            }

            let envelope: crate::http::GraphQlEnvelope<Resp> = response
                .body_mut()
                .read_json()
                .map_err(|err| Error::Tracker(format!("invalid Linear GraphQL JSON: {err}")))?;
            return envelope.into_data("Linear GraphQL", Error::Tracker);
        }
        Err(Error::Tracker("Linear GraphQL request failed after OAuth token refresh".to_owned()))
    }
}

impl LinearAdapter {
    /// Returns the web address of Linear issue `id`, which names the workspace the project config does not hold.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Tracker`] when `id` is not a Linear identifier, the issue is missing, or the request fails.
    pub fn issue_url(&self, id: &IssueId) -> Result<String> {
        let identifier = Self::require_identifier(id)?;
        let query = "query($id: String!) { issue(id: $id) { url } }";
        let data: IssueUrlData = self.graphql(query, &serde_json::json!({ "id": identifier }))?;
        data.issue
            .map(|issue| issue.url)
            .ok_or_else(|| Error::Tracker(format!("Linear issue `{identifier}` was not found")))
    }
}

#[derive(Debug, Deserialize)]
struct IssueUrlData {
    issue: Option<IssueUrl>,
}

#[derive(Debug, Deserialize)]
struct IssueUrl {
    url: String,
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

    fn state_name_for_stage(&self, stage: Stage) -> Result<&str> {
        match stage {
            Stage::Triage => Ok(&self.states.triage),
            Stage::UnderSpecified => Ok(&self.states.not_ready),
            Stage::Ready => Ok(&self.states.ready),
            Stage::InProgress => Ok(&self.states.claimed),
            Stage::InReview => Err(Error::Tracker("Linear holds no review stage".to_owned())),
            Stage::Closed => Ok(&self.states.closed),
        }
    }

    /// Returns the ID of the state where a new issue waits unqueued: `not_ready`, or else a `backlog` state no stage uses.
    fn unqueued_state_id<'a>(&self, team: &'a RawTeam) -> Result<&'a str> {
        let states = &team.states.nodes;
        let not_ready = &self.states.not_ready;
        states
            .iter()
            .find(|state| state.name == *not_ready)
            .or_else(|| {
                states.iter().find(|state| state.kind == "backlog" && self.stage_for_state(&state.name).is_none())
            })
            .map(|state| state.id.as_str())
            .ok_or_else(|| {
                Error::Tracker(format!(
                    "Linear team `{}` has no `{not_ready}` state and no spare backlog state to hold a new issue: set tracker.not_ready_state to a state it has",
                    team.key
                ))
            })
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
