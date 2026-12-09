//! GitHub REST and GraphQL adapter implementing [`CodeForge`] and [`IssueTracker`].

pub mod app_auth;
mod job_log;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use egregore_domain::config::MergeMethod;
use egregore_domain::daemon::{QueuedIssue, Stage};
use egregore_domain::error::{Error, Result};
use egregore_domain::labels::{EgregoreLabel, LabelSpec, Priority};
use egregore_domain::ports::{
    AuthenticatedActor, BranchPullRequest, BranchPullRequestState, BranchRuleset, Bypasser, CiFailure, CiRun,
    ClosedIssue, ClosedPullRequest, CodeForge, CodeLocation, CommentAuthorKind, CommentKind, CommentTarget,
    CommitStatus, CommitStatusRequest, CreatedPullRequest, FailedTriageRun, ForgeComment, HeadCi, HeadGuarded,
    IssueComment, IssueDraft, IssueEvent, IssueId, IssueReadinessState, IssueStageState, IssueTracker, IssueTransition,
    LabelActor, LabelChangeKind, Mergeability, OpenPullRequest, PrReview, PullRequest, PullRequestBranchState,
    PullRequestDraft, PullRequestOrigin, RemoteLabel, RepoId, RequiredCheck, SentBackBy, StatusVerdict, TrackerIssue,
    WatchedTargets,
};
use egregore_domain::spec::{Collapsible, with_spec};
use egregore_domain::triage::issue_rules::IssueType;
use egregore_domain::triage::review_rules::{CheckConclusion, REVIEW_TRIAGE};

pub use app_auth::GitHubAppTokenProvider;

const DEFAULT_REST_URL: &str = "https://api.github.com";
const DEFAULT_GRAPHQL_URL: &str = "https://api.github.com/graphql";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const FEEDBACK_MARKER: &str = "<!-- egregore:triage-feedback -->";
/// GitHub Actions' app ID. A status posted with a workflow's `GITHUB_TOKEN` comes from this app, so a required check
/// pinned to it ignores a status anyone else posts under the same context.
const GITHUB_ACTIONS_APP_ID: u64 = 15_368;
/// The `RepositoryRole` actor ID GitHub gives the repository admin role in a ruleset's bypass list.
const REPOSITORY_ADMIN_ROLE_ID: u64 = 5;
const REQUIRED_STATUS_CHECKS: &str = "required_status_checks";

/// Authentication mechanism used by [`GitHubAdapter`].
pub enum GitHubAuth {
    /// Static personal, workflow, or fine-grained token.
    Static(String),
    /// GitHub App installation token provider with automatic caching and refresh.
    App(Arc<GitHubAppTokenProvider>),
}

impl Clone for GitHubAuth {
    fn clone(&self) -> Self {
        match self {
            Self::Static(token) => Self::Static(token.clone()),
            Self::App(provider) => Self::App(Arc::clone(provider)),
        }
    }
}

impl fmt::Debug for GitHubAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Static(_) => f.write_str("GitHubAuth::Static([REDACTED])"),
            Self::App(provider) => f.debug_tuple("GitHubAuth::App").field(provider).finish(),
        }
    }
}

/// Blocking GitHub client serving both as a [`CodeForge`] and an [`IssueTracker`].
pub struct GitHubAdapter {
    repo: RepoId,
    rest_base_url: String,
    graphql_url: String,
    auth: GitHubAuth,
    agent: ureq::Agent,
}

impl fmt::Debug for GitHubAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubAdapter")
            .field("repo", &self.repo)
            .field("rest_base_url", &self.rest_base_url)
            .field("graphql_url", &self.graphql_url)
            .field("auth", &self.auth)
            .finish()
    }
}

impl GitHubAdapter {
    /// Creates an adapter targeting `api.github.com` for `repo` using a static token.
    #[must_use]
    pub fn new(repo: RepoId, token: impl Into<String>) -> Self {
        Self::with_auth(repo, GitHubAuth::Static(token.into()))
    }

    /// Creates an adapter targeting `api.github.com` for `repo` using `auth`.
    #[must_use]
    pub fn with_auth(repo: RepoId, auth: GitHubAuth) -> Self {
        Self::with_urls_and_auth(repo, DEFAULT_REST_URL, DEFAULT_GRAPHQL_URL, auth)
    }

    /// Creates an adapter targeting custom REST and GraphQL URLs with a static token (for integration tests).
    #[must_use]
    pub fn with_urls(
        repo: RepoId,
        rest_base_url: impl Into<String>,
        graphql_url: impl Into<String>,
        token: impl Into<String>,
    ) -> Self {
        Self::with_urls_and_auth(repo, rest_base_url, graphql_url, GitHubAuth::Static(token.into()))
    }

    /// Creates an adapter targeting custom REST and GraphQL URLs with `auth`.
    #[must_use]
    pub fn with_urls_and_auth(
        repo: RepoId,
        rest_base_url: impl Into<String>,
        graphql_url: impl Into<String>,
        auth: GitHubAuth,
    ) -> Self {
        let config =
            ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(REQUEST_TIMEOUT)).build();
        Self {
            repo,
            rest_base_url: rest_base_url.into().trim_end_matches('/').to_owned(),
            graphql_url: graphql_url.into(),
            auth,
            agent: config.into(),
        }
    }

    fn bearer_token(&self) -> Result<String> {
        match &self.auth {
            GitHubAuth::Static(token) => Ok(token.clone()),
            GitHubAuth::App(provider) => provider.token(),
        }
    }

    fn invalidate_on_unauthorized(&self, status: u16, attempt: u8) -> bool {
        if attempt == 0
            && status == 401
            && let GitHubAuth::App(provider) = &self.auth
        {
            provider.invalidate();
            return true;
        }
        false
    }

    fn require_github_number(id: &IssueId) -> Result<u64> {
        match id {
            IssueId::GitHub(n) => Ok(*n),
            IssueId::GitLab(n) => {
                Err(Error::Tracker(format!("GitHub tracker expected a GitHub issue ID, got GitLab issue `#{n}`")))
            }
            IssueId::Linear(ident) => Err(Error::Tracker(format!(
                "GitHub tracker expected numeric issue ID, got Linear identifier `{ident}`"
            ))),
        }
    }

    fn add_labels(&self, number: u64, labels: &[&str]) -> Result<()> {
        if labels.is_empty() {
            return Ok(());
        }
        let path = format!("/repos/{}/{}/issues/{number}/labels", self.repo.owner, self.repo.name);
        let payload = serde_json::json!({ "labels": labels });
        let _: serde_json::Value = self.rest_json("POST", &path, Some(&payload))?;
        Ok(())
    }

    fn remove_label(&self, number: u64, label: &str) -> Result<()> {
        let _removed = self.remove_label_if_present(number, label)?;
        Ok(())
    }

    fn remove_label_if_present(&self, number: u64, label: &str) -> Result<bool> {
        let encoded = crate::encode_path_segment(label);
        let path = format!("/repos/{}/{}/issues/{number}/labels/{encoded}", self.repo.owner, self.repo.name);
        let url = format!("{}{path}", self.rest_base_url);
        for attempt in 0..2_u8 {
            let token = self.bearer_token()?;
            let mut response = Self::apply_headers(self.agent.delete(&url), &token)
                .call()
                .map_err(|err| Error::Http(err.to_string()))?;
            let status = response.status().as_u16();
            if self.invalidate_on_unauthorized(status, attempt) {
                continue;
            }
            if status == 404 {
                return Ok(false);
            }
            if (200..300).contains(&status) {
                return Ok(true);
            }
            let body = response.body_mut().read_to_string().unwrap_or_else(|_| String::new());
            return Err(Error::Forge(format!("DELETE {path} failed with HTTP {status}: {body}")));
        }
        Err(Error::Forge(format!("DELETE {path} failed after token refresh")))
    }

    /// Returns the issue `node` describes, or `None` when it carries no open stage label.
    fn queued_issue(&self, node: GraphQlOpenIssue) -> Result<Option<QueuedIssue>> {
        let labels: Vec<String> = node.labels.nodes.into_iter().map(|l| l.name).collect();
        let Some(stage) = Stage::from_labels(labels.iter().map(String::as_str)) else {
            return Ok(None);
        };
        let priority = Priority::from_labels(labels.iter().map(String::as_str));
        let open_blockers = self.open_blocker_names(node.blocked_by);
        let previous_stage = previous_stage_from_graphql(stage, &labels, &node.labeled.nodes, &node.unlabeled.nodes);
        let label_actors = latest_label_actors(node.labeled.nodes, node.unlabeled.nodes)?;
        let stage_actor = stage.label().and_then(|label| last_label_applier(&label_actors, label.name()));
        Ok(Some(QueuedIssue {
            repo: self.repo.clone(),
            issue_id: IssueId::GitHub(node.number),
            stage,
            title: node.title,
            priority,
            issue_type: node.issue_type.map(|t| IssueType::from_name(&t.name)),
            labels,
            created_at: node.created_at,
            branch_hint: None,
            open_blockers,
            stage_actor,
            previous_stage,
            label_actors,
        }))
    }

    fn open_blocker_names(&self, blockers: Nodes<BlockerNode>) -> Vec<String> {
        let own = self.repo.to_string();
        blockers
            .nodes
            .into_iter()
            .filter(|b| b.state.eq_ignore_ascii_case("OPEN"))
            .map(|b| match b.repository {
                Some(repo) if repo.name_with_owner != own => format!("{}#{}", repo.name_with_owner, b.number),
                _ => format!("#{}", b.number),
            })
            .collect()
    }

    fn closed_issues_labelled(&self, label: &str) -> Result<Vec<RestClosedIssue>> {
        let (owner, name, encoded) = (&self.repo.owner, &self.repo.name, crate::encode_path_segment(label));
        let path = format!("/repos/{owner}/{name}/issues?state=closed&labels={encoded}&per_page=100");
        let issues: Vec<RestClosedIssue> = self.rest_json("GET", &path, Option::<&()>::None)?;
        Ok(issues.into_iter().filter(|issue| issue.pull_request.is_none()).collect())
    }

    fn upsert_feedback_comment(&self, number: u64, body: &str) -> Result<()> {
        let list_path = format!("/repos/{}/{}/issues/{number}/comments?per_page=100", self.repo.owner, self.repo.name);
        let existing: Vec<RestIssueComment> = self.rest_json("GET", &list_path, Option::<&()>::None)?;
        let found_id = existing.into_iter().rev().find(|c| c.body.contains(FEEDBACK_MARKER)).map(|c| c.id);

        if let Some(comment_id) = found_id {
            let patch_path = format!("/repos/{}/{}/issues/comments/{comment_id}", self.repo.owner, self.repo.name);
            let payload = serde_json::json!({ "body": body });
            let _: serde_json::Value = self.rest_json("PATCH", &patch_path, Some(&payload))?;
        } else {
            self.post_comment(number, body)?;
        }
        Ok(())
    }

    fn issue_path(&self, number: u64) -> String {
        format!("/repos/{}/{}/issues/{number}", self.repo.owner, self.repo.name)
    }

    fn update_issue(&self, number: u64, payload: &serde_json::Value) -> Result<()> {
        let _: serde_json::Value = self.rest_json("PATCH", &self.issue_path(number), Some(payload))?;
        Ok(())
    }

    /// Lists pull requests whose head is `branch` in this repository, newest first.
    fn pulls_for_branch<T: for<'de> Deserialize<'de>>(&self, branch: &str) -> Result<Vec<T>> {
        let head = crate::encode_path_segment(&format!("{}:{branch}", self.repo.owner));
        let path = format!("/repos/{}/{}/pulls?head={head}&state=all&per_page=10", self.repo.owner, self.repo.name);
        self.rest_json("GET", &path, Option::<&()>::None)
    }

    fn post_comment(&self, number: u64, body: &str) -> Result<()> {
        let path = format!("/repos/{}/{}/issues/{number}/comments", self.repo.owner, self.repo.name);
        let payload = serde_json::json!({ "body": body });
        let _: serde_json::Value = self.rest_json("POST", &path, Some(&payload))?;
        Ok(())
    }

    fn apply_headers<B>(builder: ureq::RequestBuilder<B>, token: &str) -> ureq::RequestBuilder<B> {
        builder
            .header("Authorization", &format!("Bearer {token}"))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .header("User-Agent", "egregore")
    }

    fn rest_json<Req: Serialize, Resp: for<'de> Deserialize<'de>>(
        &self,
        method: &str,
        path: &str,
        body: Option<&Req>,
    ) -> Result<Resp> {
        let url = format!("{}{path}", self.rest_base_url);
        for attempt in 0..2_u8 {
            let token = self.bearer_token()?;
            let call_result = match (method, body) {
                ("GET", None) => Self::apply_headers(self.agent.get(&url), &token).call(),
                ("POST", Some(payload)) => Self::apply_headers(self.agent.post(&url), &token)
                    .header("Content-Type", "application/json")
                    .send_json(payload),
                ("PATCH", Some(payload)) => Self::apply_headers(self.agent.patch(&url), &token)
                    .header("Content-Type", "application/json")
                    .send_json(payload),
                ("PUT", Some(payload)) => Self::apply_headers(self.agent.put(&url), &token)
                    .header("Content-Type", "application/json")
                    .send_json(payload),
                _ => {
                    return Err(Error::Forge(format!("unsupported REST call {method} {path}")));
                }
            };
            let mut response = call_result.map_err(|err| Error::Http(err.to_string()))?;

            let status = response.status().as_u16();
            if self.invalidate_on_unauthorized(status, attempt) {
                continue;
            }
            if !(200..300).contains(&status) {
                let err_body = response.body_mut().read_to_string().unwrap_or_else(|_| String::new());
                return Err(Error::Forge(format!("{method} {path} failed with HTTP {status}: {err_body}")));
            }

            return response
                .body_mut()
                .read_json::<Resp>()
                .map_err(|err| Error::Forge(format!("{method} {path} returned invalid JSON: {err}")));
        }
        Err(Error::Forge(format!("{method} {path} failed after token refresh")))
    }

    fn put_head_guarded_path(
        &self,
        path: &str,
        payload: &serde_json::Value,
        moved_status: Option<u16>,
    ) -> Result<HeadGuarded> {
        let url = format!("{}{path}", self.rest_base_url);
        for attempt in 0..2_u8 {
            let token = self.bearer_token()?;
            let mut response = Self::apply_headers(self.agent.put(&url), &token)
                .send_json(payload)
                .map_err(|err| Error::Http(err.to_string()))?;
            let status = response.status().as_u16();
            if self.invalidate_on_unauthorized(status, attempt) {
                continue;
            }
            if (200..300).contains(&status) {
                return Ok(HeadGuarded::Applied);
            }
            if moved_status == Some(status) {
                return Ok(HeadGuarded::HeadMoved);
            }
            let body = response.body_mut().read_to_string().unwrap_or_else(|_| String::new());
            return Err(Error::Forge(format!("PUT {path} failed with HTTP {status}: {body}")));
        }
        Err(Error::Forge(format!("PUT {path} failed after token refresh")))
    }

    fn graphql<Resp: for<'de> Deserialize<'de>>(&self, query: &str, variables: &serde_json::Value) -> Result<Resp> {
        let payload = serde_json::json!({ "query": query, "variables": variables });
        for attempt in 0..2_u8 {
            let token = self.bearer_token()?;
            let mut response = Self::apply_headers(self.agent.post(&self.graphql_url), &token)
                .header("Content-Type", "application/json")
                .send_json(&payload)
                .map_err(|err| Error::Http(err.to_string()))?;

            let status = response.status().as_u16();
            if self.invalidate_on_unauthorized(status, attempt) {
                continue;
            }
            if !(200..300).contains(&status) {
                let err_body = response.body_mut().read_to_string().unwrap_or_else(|_| String::new());
                return Err(Error::Forge(format!("GraphQL request failed with HTTP {status}: {err_body}")));
            }

            let envelope: GraphQlEnvelope<Resp> = response
                .body_mut()
                .read_json()
                .map_err(|err| Error::Forge(format!("invalid GraphQL JSON response: {err}")))?;

            if let Some(errors) = envelope.errors
                && !errors.is_empty()
            {
                let joined: Vec<String> = errors.into_iter().map(|e| e.message).collect();
                return Err(Error::Forge(format!("GraphQL errors: {}", joined.join("; "))));
            }

            return envelope.data.ok_or_else(|| Error::Forge("GraphQL response had no `data` field".to_owned()));
        }
        Err(Error::Forge("GraphQL request failed after token refresh".to_owned()))
    }
}

impl IssueTracker for GitHubAdapter {
    fn get_issue(&self, id: &IssueId) -> Result<TrackerIssue> {
        let number = Self::require_github_number(id)?;
        let query = r"
            query($owner: String!, $name: String!, $number: Int!) {
              repository(owner: $owner, name: $name) {
                issue(number: $number) {
                  number
                  title
                  body
                  issueType { name }
                  labels(first: 50) { nodes { name } }
                  blockedBy(first: 50) { nodes { number state repository { nameWithOwner } } }
                  comments(first: 100) {
                    nodes {
                      body
                      createdAt
                      author {
                        __typename
                        login
                      }
                    }
                  }
                }
              }
            }
        ";
        let variables = serde_json::json!({
            "owner": self.repo.owner,
            "name": self.repo.name,
            "number": number,
        });
        let data: GraphQlIssueData = self.graphql(query, &variables)?;
        let raw = data
            .repository
            .and_then(|r| r.issue)
            .ok_or_else(|| Error::Tracker(format!("issue {}#{number} was not found", self.repo)))?;

        let labels: Vec<String> = raw.labels.nodes.into_iter().map(|l| l.name).collect();
        let readiness_state = if labels.iter().any(|l| l == EgregoreLabel::Triage.name()) {
            IssueReadinessState::ReadyForTriage
        } else {
            IssueReadinessState::Other(format!("does not carry the `{}` label", EgregoreLabel::Triage.name()))
        };

        let comments = raw
            .comments
            .nodes
            .into_iter()
            .map(|c| {
                let (author, author_kind) = match c.author {
                    Some(actor) => {
                        let kind = if actor.typename.as_deref() == Some("Bot") {
                            CommentAuthorKind::Bot
                        } else {
                            CommentAuthorKind::Human
                        };
                        (actor.login, kind)
                    }
                    None => ("ghost".to_owned(), CommentAuthorKind::Bot),
                };
                IssueComment { author, body: c.body, created_at: c.created_at, author_kind }
            })
            .collect();

        let open_blockers = self.open_blocker_names(raw.blocked_by);

        Ok(TrackerIssue {
            id: IssueId::GitHub(raw.number),
            title: raw.title,
            body: raw.body,
            readiness_state,
            labels,
            issue_type: raw.issue_type.map(|t| IssueType::from_name(&t.name)),
            comments,
            open_blockers,
        })
    }

    fn mark_ready(&self, id: &IssueId, note: Option<&str>) -> Result<()> {
        let number = Self::require_github_number(id)?;
        self.remove_label(number, EgregoreLabel::Triage.name())?;
        self.remove_label(number, EgregoreLabel::UnderSpecified.name())?;
        self.add_labels(number, &[EgregoreLabel::Implementation.name()])?;
        match note {
            Some(note) => self.upsert_feedback_comment(number, &format!("{FEEDBACK_MARKER}\n{note}")),
            None => Ok(()),
        }
    }

    fn mark_not_ready(&self, id: &IssueId, by: SentBackBy, reasons: &[String]) -> Result<()> {
        let number = Self::require_github_number(id)?;
        self.remove_label(number, EgregoreLabel::Triage.name())?;
        self.remove_label(number, EgregoreLabel::InProgress.name())?;
        self.add_labels(number, &[EgregoreLabel::UnderSpecified.name()])?;

        let mut body = String::from(FEEDBACK_MARKER);
        body.push_str(&format!(
            "\n{} moved this issue to `egregore:under-specified`. Address these and re-apply `egregore:triage`:\n",
            by.name()
        ));
        for reason in reasons {
            body.push_str("\n- ");
            body.push_str(reason);
        }
        self.upsert_feedback_comment(number, &body)
    }

    fn close_as_solved(&self, id: &IssueId, comment: &str) -> Result<()> {
        let number = Self::require_github_number(id)?;
        self.post_comment(number, comment)?;
        self.add_labels(number, &[EgregoreLabel::Duplicate.name()])?;
        self.update_issue(number, &serde_json::json!({ "state": "closed", "state_reason": "completed" }))
    }

    fn write_spec(&self, id: &IssueId, spec: &str) -> Result<()> {
        let number = Self::require_github_number(id)?;
        let current: RestIssueBody = self.rest_json("GET", &self.issue_path(number), Option::<&()>::None)?;
        let body = with_spec(current.body.as_deref().unwrap_or_default(), spec, Collapsible::Details);
        self.update_issue(number, &serde_json::json!({ "body": body }))
    }

    fn stage(&self, id: &IssueId) -> Result<IssueStageState> {
        let number = Self::require_github_number(id)?;
        let raw: RestIssueState = self.rest_json("GET", &self.issue_path(number), Option::<&()>::None)?;
        let events = self.list_issue_events(number)?;
        let labels: Vec<String> = raw.labels.into_iter().map(|label| label.name).collect();
        if raw.state.eq_ignore_ascii_case("closed") {
            let actor = events.iter().rev().find(|event| event.event == "closed").and_then(|event| event.actor.clone());
            let previous_stage = events
                .iter()
                .rev()
                .filter(|event| event.event == "labeled")
                .filter_map(|event| event.label.as_deref().and_then(stage_from_label_name))
                .next();
            return Ok(IssueStageState { stage: Stage::Closed, actor, previous_stage });
        }
        let stage = Stage::from_labels(labels.iter().map(String::as_str))
            .ok_or_else(|| Error::Tracker(format!("issue {}#{number} carries no egregore stage label", self.repo)))?;
        let target_label = stage.label().map(EgregoreLabel::name);
        let actor = events
            .iter()
            .rev()
            .find(|event| event.event == "labeled" && event.label.as_deref() == target_label)
            .and_then(|event| event.actor.clone());
        let previous_stage = previous_stage_from_rest(stage, &labels, &events);
        Ok(IssueStageState { stage, actor, previous_stage })
    }

    fn set_stage(&self, id: &IssueId, stage: Stage) -> Result<IssueTransition> {
        let number = Self::require_github_number(id)?;
        let target_label = stage.label();
        let mut removed = Vec::new();
        for label in EgregoreLabel::STAGE_LABELS {
            if Some(label) != target_label && self.remove_label_if_present(number, label.name())? {
                removed.push(label.name().to_owned());
            }
        }
        match target_label {
            Some(label) => {
                self.add_labels(number, &[label.name()])?;
                Ok(IssueTransition::Labels { removed, added: vec![label.name().to_owned()] })
            }
            None => {
                self.update_issue(number, &serde_json::json!({ "state": "closed" }))?;
                Ok(IssueTransition::Labels { removed, added: Vec::new() })
            }
        }
    }

    fn revert_stage(&self, id: &IssueId, to: Stage, note: &str) -> Result<IssueTransition> {
        let number = Self::require_github_number(id)?;
        let transition = self.set_stage(id, to)?;
        self.post_comment(number, note)?;
        Ok(transition)
    }

    fn list_open_issues(&self) -> Result<Vec<QueuedIssue>> {
        let query = r"
            query($owner: String!, $name: String!, $labels: [String!]) {
              repository(owner: $owner, name: $name) {
                issues(first: 100, states: OPEN, labels: $labels) {
                  nodes {
                    number
                    title
                    createdAt
                    issueType { name }
                    labels(first: 20) { nodes { name } }
                    blockedBy(first: 20) { nodes { number state repository { nameWithOwner } } }
                    labeled: timelineItems(itemTypes: [LABELED_EVENT], last: 100) {
                      nodes { ... on LabeledEvent { createdAt label { name } actor { __typename login } } }
                    }
                    unlabeled: timelineItems(itemTypes: [UNLABELED_EVENT], last: 100) {
                      nodes { ... on UnlabeledEvent { createdAt label { name } actor { __typename login } } }
                    }
                  }
                }
              }
            }
        ";
        let open_labels: Vec<&str> =
            Stage::OPEN.into_iter().filter_map(|stage| stage.label().map(EgregoreLabel::name)).collect();
        let variables = serde_json::json!({
            "owner": self.repo.owner,
            "name": self.repo.name,
            "labels": open_labels,
        });
        let data: GraphQlOpenIssuesData = self.graphql(query, &variables)?;
        let nodes = data.repository.map(|r| r.issues.nodes).unwrap_or_default();
        nodes.into_iter().filter_map(|node| self.queued_issue(node).transpose()).collect()
    }

    fn claim_issue(&self, id: &IssueId) -> Result<IssueTransition> {
        self.move_issue_labels(id, &[EgregoreLabel::Implementation], &[EgregoreLabel::InProgress])
    }

    fn move_issue_labels(
        &self,
        id: &IssueId,
        removed: &[EgregoreLabel],
        added: &[EgregoreLabel],
    ) -> Result<IssueTransition> {
        let number = Self::require_github_number(id)?;
        for label in removed {
            self.remove_label(number, label.name())?;
        }
        let added_names: Vec<&str> = added.iter().map(|label| label.name()).collect();
        self.add_labels(number, &added_names)?;
        Ok(IssueTransition::moved(removed, added))
    }

    fn drop_claim(&self, id: &IssueId, note: &str) -> Result<()> {
        let number = Self::require_github_number(id)?;
        self.remove_label(number, EgregoreLabel::InProgress.name())?;
        self.post_comment(number, note)
    }

    fn list_closed_unreleased_issues(&self) -> Result<Vec<ClosedIssue>> {
        let stage_labels = [EgregoreLabel::Implementation.name(), EgregoreLabel::InProgress.name()];
        let mut closed: Vec<ClosedIssue> = Vec::new();
        for label in stage_labels {
            for issue in self.closed_issues_labelled(label)? {
                let id = IssueId::GitHub(issue.number);
                if closed.iter().any(|seen| seen.id == id) {
                    continue;
                }
                let labels =
                    issue.labels.into_iter().map(|l| l.name).filter(|name| stage_labels.contains(&name.as_str()));
                closed.push(ClosedIssue { id, closed_at: issue.closed_at, labels: labels.collect() });
            }
        }
        Ok(closed)
    }

    fn release_issue(&self, id: &IssueId, labels: &[String]) -> Result<()> {
        let number = Self::require_github_number(id)?;
        labels.iter().try_for_each(|label| self.remove_label(number, label))
    }

    fn create_issue(&self, draft: &IssueDraft) -> Result<IssueId> {
        let path = format!("/repos/{}/{}/issues", self.repo.owner, self.repo.name);
        let mut labels = draft.labels.clone();
        if let Some(priority_label) = draft.priority.name() {
            labels.push(priority_label.to_owned());
        }
        if draft.ready_for_triage {
            labels.push(EgregoreLabel::Triage.name().to_owned());
        }
        let mut payload = serde_json::json!({
            "title": draft.title,
            "body": draft.body,
            "labels": labels,
        });
        if let Some(issue_type) = &draft.issue_type
            && let Some(obj) = payload.as_object_mut()
        {
            obj.insert("type".to_owned(), serde_json::Value::String(issue_type.as_str().to_owned()));
        }
        let created: RestCreatedIssue = self.rest_json("POST", &path, Some(&payload))?;
        Ok(IssueId::GitHub(created.number))
    }

    fn mark_awaiting_decision(&self, id: &IssueId) -> Result<()> {
        let number = Self::require_github_number(id)?;
        self.add_labels(number, &[EgregoreLabel::AwaitingDecision.name()])
    }

    fn clear_awaiting_decision(&self, id: &IssueId) -> Result<()> {
        let number = Self::require_github_number(id)?;
        self.remove_label(number, EgregoreLabel::AwaitingDecision.name())
    }
}

impl CodeForge for GitHubAdapter {
    fn repo_id(&self) -> &RepoId {
        &self.repo
    }

    fn authenticated_actor(&self) -> Result<AuthenticatedActor> {
        match &self.auth {
            GitHubAuth::App(provider) => Ok(AuthenticatedActor { login: provider.bot_login()?, is_bot: true }),
            GitHubAuth::Static(_) => {
                let user: RestAuthenticatedUser = self.rest_json("GET", "/user", Option::<&()>::None)?;
                Ok(AuthenticatedActor { login: user.login, is_bot: user.kind.eq_ignore_ascii_case("Bot") })
            }
        }
    }

    fn comment_on_pull_request(&self, number: u64, body: &str) -> Result<()> {
        self.post_comment(number, body)
    }

    fn get_pull_request(&self, number: u64) -> Result<PullRequest> {
        let path = format!("/repos/{}/{}/pulls/{number}", self.repo.owner, self.repo.name);
        let raw: RestPullRequest = self.rest_json("GET", &path, Option::<&()>::None)?;
        let origin = raw.origin();
        Ok(PullRequest {
            node_id: raw.node_id,
            number: raw.number,
            title: raw.title,
            body: raw.body.unwrap_or_default(),
            head_sha: raw.head.sha,
            head_ref: raw.head.ref_name,
            base_ref: raw.base.ref_name,
            base_sha: raw.base.sha,
            author: raw.user.login,
            origin,
            labels: raw.labels.into_iter().map(|l| l.name).collect(),
            auto_merge_enabled: raw.auto_merge.is_some(),
        })
    }

    fn find_open_pr_for_commit(&self, sha: &str) -> Result<Option<u64>> {
        let commit_path = format!("/repos/{}/{}/commits/{sha}/pulls", self.repo.owner, self.repo.name);
        let associated: Result<Vec<RestPrSummary>> = self.rest_json("GET", &commit_path, Option::<&()>::None);
        if let Ok(prs) = associated
            && let Some(found) = prs.into_iter().find(|pr| pr.state == "open" && pr.head.sha == sha)
        {
            return Ok(Some(found.number));
        }

        let open_path = format!("/repos/{}/{}/pulls?state=open&per_page=100", self.repo.owner, self.repo.name);
        let open_prs: Vec<RestPrSummary> = self.rest_json("GET", &open_path, Option::<&()>::None)?;
        Ok(open_prs.into_iter().find(|pr| pr.head.sha == sha).map(|pr| pr.number))
    }

    fn list_pr_reviews(&self, number: u64) -> Result<Vec<PrReview>> {
        let path = format!("/repos/{}/{}/pulls/{number}/reviews?per_page=100", self.repo.owner, self.repo.name);
        let raw: Vec<RestPrReview> = self.rest_json("GET", &path, Option::<&()>::None)?;
        Ok(raw.into_iter().map(|r| PrReview { author: r.user.login, state: r.state, commit_id: r.commit_id }).collect())
    }

    fn list_issue_events(&self, number: u64) -> Result<Vec<IssueEvent>> {
        let path = format!("/repos/{}/{}/issues/{number}/events?per_page=100", self.repo.owner, self.repo.name);
        let raw: Vec<RestIssueEvent> = self.rest_json("GET", &path, Option::<&()>::None)?;
        Ok(raw
            .into_iter()
            .map(|e| IssueEvent {
                event: e.event,
                label: e.label.map(|l| l.name),
                actor: e.actor.map(|a| a.login),
                created_at: e.created_at,
            })
            .collect())
    }

    fn latest_ci_run(&self, sha: &str) -> Result<Option<CiRun>> {
        let path = format!(
            "/repos/{}/{}/actions/runs?head_sha={sha}&event=pull_request&per_page=50",
            self.repo.owner, self.repo.name
        );
        let raw: RestWorkflowRuns = self.rest_json("GET", &path, Option::<&()>::None)?;
        Ok(raw
            .workflow_runs
            .into_iter()
            .find(|run| run.name == "CI")
            .map(|run| CiRun { conclusion: run.conclusion, created_at: run.created_at }))
    }

    fn default_branch_failure(&self, branch: &str) -> Result<Option<String>> {
        let encoded = crate::encode_path_segment(branch);
        let path = format!("/repos/{}/{}/actions/runs?branch={encoded}&per_page=20", self.repo.owner, self.repo.name);
        let raw: RestWorkflowRuns = self.rest_json("GET", &path, Option::<&()>::None)?;
        let latest_ci = raw.workflow_runs.into_iter().find(|run| run.name == "CI" && run.conclusion.is_some());
        Ok(latest_ci.filter(|run| run.conclusion.as_deref() != Some("success")).map(|run| run.html_url))
    }

    /// Lists the newest hundred failed runs of the `Egregore` workflow. A repository without the workflow has none.
    fn list_failed_triage_runs(&self) -> Result<Vec<FailedTriageRun>> {
        let path = format!("{}/actions/workflows/egregore.yml/runs?status=failure&per_page=100", self.repo_path());
        let Some(raw) = self.rest_get_optional::<RestTriageRuns>(&path)? else {
            return Ok(Vec::new());
        };
        raw.workflow_runs
            .into_iter()
            .filter(|run| run.conclusion.as_deref() == Some("failure"))
            .map(RestTriageRun::into_failed_run)
            .collect()
    }

    fn first_error_line(&self, run_id: u64) -> Result<Option<String>> {
        let jobs_path = format!("{}/actions/runs/{run_id}/jobs", self.repo_path());
        let Some(jobs) = self.rest_get_optional::<RestRunJobs>(&jobs_path)? else {
            return Ok(None);
        };
        let Some(failed) = jobs.jobs.into_iter().find(|job| job.conclusion.as_deref() == Some("failure")) else {
            return Ok(None);
        };
        let log_path = format!("{}/actions/jobs/{}/logs", self.repo_path(), failed.id);
        Ok(self.rest_get_text_optional(&log_path)?.as_deref().and_then(job_log::first_error_line))
    }

    fn pr_state_for_branch(&self, branch: &str) -> Result<PullRequestBranchState> {
        let prs: Vec<RestBranchPr> = self.pulls_for_branch(branch)?;
        if prs.iter().any(|pr| pr.state == "open") {
            return Ok(PullRequestBranchState::Open);
        }
        if let Some(first) = prs.into_iter().next() {
            if first.merged_at.is_some() {
                return Ok(PullRequestBranchState::Merged);
            }
            return Ok(PullRequestBranchState::Closed);
        }
        Ok(PullRequestBranchState::None)
    }

    fn pull_request_for_branch(&self, branch: &str) -> Result<Option<BranchPullRequest>> {
        let prs: Vec<RestBranchPullRequest> = self.pulls_for_branch(branch)?;
        let Some(pr) = crate::open_or_newest(prs, |pr| pr.state == "open") else {
            return Ok(None);
        };
        let state = match (pr.state.as_str(), pr.merged_at, pr.merge_commit_sha) {
            ("open", _, _) => BranchPullRequestState::Open,
            (_, Some(_), Some(merge_commit_sha)) => BranchPullRequestState::Merged { merge_commit_sha },
            (_, Some(_), None) => {
                return Err(Error::Forge(format!("merged pull request #{} has no merge commit SHA", pr.number)));
            }
            (_, None, _) => BranchPullRequestState::Closed,
        };
        Ok(Some(BranchPullRequest { number: pr.number, base_ref: pr.base.ref_name, state }))
    }

    fn change_pull_request_base(&self, number: u64, base: &str) -> Result<()> {
        let path = format!("/repos/{}/{}/pulls/{number}", self.repo.owner, self.repo.name);
        let payload = serde_json::json!({ "base": base });
        let _: serde_json::Value = self.rest_json("PATCH", &path, Some(&payload))?;
        Ok(())
    }

    fn branch_head_sha(&self, branch: &str) -> Result<String> {
        let path = format!("{}/branches/{}", self.repo_path(), crate::encode_path_segment(branch));
        let branch: RestBranchHead = self.rest_json("GET", &path, Option::<&()>::None)?;
        Ok(branch.commit.sha)
    }

    fn contains_commit(&self, descendant: &str, ancestor: &str) -> Result<bool> {
        let path = format!("{}/compare/{ancestor}...{descendant}", self.repo_path());
        let comparison: RestComparison = self.rest_json("GET", &path, Option::<&()>::None)?;
        Ok(comparison.behind_by == 0)
    }

    fn merge_pull_request(&self, number: u64, head_sha: &str, method: MergeMethod) -> Result<HeadGuarded> {
        let path = format!("{}/pulls/{number}/merge", self.repo_path());
        let payload = serde_json::json!({ "sha": head_sha, "merge_method": rest_merge_method(method) });
        self.put_head_guarded_path(&path, &payload, Some(409))
    }

    fn update_pull_request_branch(&self, number: u64, expected_head_sha: &str) -> Result<HeadGuarded> {
        let path = format!("{}/pulls/{number}/update-branch", self.repo_path());
        let payload = serde_json::json!({ "expected_head_sha": expected_head_sha });
        self.put_head_guarded_path(&path, &payload, Some(422))
    }

    fn list_open_pull_requests(&self) -> Result<Vec<OpenPullRequest>> {
        let query = r"
            query($owner: String!, $name: String!) {
              repository(owner: $owner, name: $name) {
                pullRequests(first: 50, states: OPEN) {
                  nodes {
                    number
                    title
                    body
                    headRefOid
                    headRefName
                    baseRefName
                    isDraft
                    mergeable
                    reviewThreads(first: 100) { totalCount nodes { isResolved } }
                    labels(first: 50) { nodes { name } }
                    labeled: timelineItems(itemTypes: [LABELED_EVENT], last: 25) {
                      nodes { ... on LabeledEvent { createdAt label { name } actor { __typename login } } }
                    }
                    unlabeled: timelineItems(itemTypes: [UNLABELED_EVENT], last: 25) {
                      nodes { ... on UnlabeledEvent { createdAt label { name } actor { __typename login } } }
                    }
                    commits(last: 1) {
                      nodes {
                        commit {
                          status { contexts { context state description creator { __typename login } } }
                          checkSuites(last: 20) {
                            nodes {
                              status
                              conclusion
                              createdAt
                              updatedAt
                              workflowRun { url workflow { name } }
                            }
                          }
                        }
                      }
                    }
                  }
                }
              }
            }
        ";
        let variables = serde_json::json!({ "owner": self.repo.owner, "name": self.repo.name });
        let data: GraphQlOpenPrsData = self.graphql(query, &variables)?;
        let nodes = data.repository.map(|r| r.pull_requests.nodes).unwrap_or_default();

        let mut out = Vec::with_capacity(nodes.len());
        for pr in nodes {
            let head_commit = pr.commits.nodes.into_iter().next().map(|n| n.commit);
            let ci = parse_graphql_head_ci(head_commit.as_ref())?;
            let review_triage = head_commit.as_ref().and_then(parse_graphql_review_triage);
            let unresolved_threads = pr.review_threads.has_unresolved();
            out.push(OpenPullRequest {
                number: pr.number,
                title: pr.title,
                head_sha: pr.head_ref_oid,
                head_ref: pr.head_ref_name,
                base_ref: pr.base_ref_name,
                labels: pr.labels.nodes.into_iter().map(|l| l.name).collect(),
                ci,
                review_triage,
                body: pr.body,
                label_actors: latest_label_actors(pr.labeled.nodes, pr.unlabeled.nodes)?,
                mergeable: if pr.is_draft { Mergeability::Blocked } else { parse_mergeable(pr.mergeable.as_deref()) },
                unresolved_threads,
            });
        }
        Ok(out)
    }

    fn list_comments_since(&self, since: u64, watched: &WatchedTargets) -> Result<Vec<ForgeComment>> {
        let mut comments = self.conversation_comments(since, watched)?;
        if !watched.pull_requests.is_empty() {
            comments.extend(self.inline_comments(since, watched)?);
        }
        for &number in &watched.pull_requests {
            comments.extend(self.review_bodies(since, number)?);
        }
        let mut access = BTreeMap::new();
        for comment in &mut comments {
            comment.author_can_write = crate::cached(&mut access, &comment.author, |login| self.can_write(login))?;
        }
        Ok(comments)
    }

    fn commit_status(&self, sha: &str, context: &str) -> Result<Option<CommitStatus>> {
        // The plural endpoint returns statuses newest-first with creator metadata; the singular `/status` omits creator.
        let path = format!("/repos/{}/{}/commits/{sha}/statuses?per_page=100", self.repo.owner, self.repo.name);
        let statuses: Vec<RestCommitStatus> = self.rest_json("GET", &path, Option::<&()>::None)?;
        statuses
            .into_iter()
            .find(|status| status.context == context)
            .map(RestCommitStatus::into_commit_status)
            .transpose()
    }

    fn list_closed_pull_requests(&self, since: u64) -> Result<Vec<ClosedPullRequest>> {
        let path = format!(
            "/repos/{}/{}/pulls?state=closed&sort=updated&direction=desc&per_page=50",
            self.repo.owner, self.repo.name
        );
        let closed: Vec<RestClosedPr> = self.rest_json("GET", &path, Option::<&()>::None)?;
        Ok(closed
            .into_iter()
            .filter_map(|pr| {
                let closed_at = pr.closed_at.as_deref().and_then(crate::parse_rfc3339_epoch_secs)?;
                (closed_at >= since).then(|| ClosedPullRequest {
                    number: pr.number,
                    head_ref: pr.head.ref_name,
                    base_ref: pr.base.ref_name,
                    labels: pr.labels.into_iter().map(|l| l.name).collect(),
                    merged: pr.merged_at.is_some(),
                    closed_at_epoch_secs: closed_at,
                    body: pr.body.unwrap_or_default(),
                })
            })
            .collect())
    }
    fn create_pull_request(&self, draft: &PullRequestDraft) -> Result<CreatedPullRequest> {
        let path = format!("/repos/{}/{}/pulls", self.repo.owner, self.repo.name);
        let payload = serde_json::json!({
            "title": draft.title,
            "body": draft.body,
            "head": draft.head_branch,
            "base": draft.base_branch,
        });
        let created: RestCreatedPullRequest = self.rest_json("POST", &path, Some(&payload))?;
        Ok(CreatedPullRequest { number: created.number, url: created.html_url })
    }

    fn create_commit_status(&self, request: &CommitStatusRequest) -> Result<()> {
        let path = format!("/repos/{}/{}/statuses/{}", self.repo.owner, self.repo.name, request.sha);
        let state = match request.conclusion {
            CheckConclusion::Success => "success",
            CheckConclusion::ActionRequired => "failure",
        };
        let payload = serde_json::json!({
            "state": state,
            "context": request.context,
            "target_url": Some(&request.target_url).filter(|url| !url.is_empty()),
            "description": request.description,
        });
        let _: serde_json::Value = self.rest_json("POST", &path, Some(&payload))?;
        Ok(())
    }

    fn branch_rulesets(&self, branch: &str) -> Result<Vec<BranchRuleset>> {
        let encoded = crate::encode_path_segment(branch);
        let path = format!("/repos/{}/{}/rules/branches/{encoded}?per_page=100", self.repo.owner, self.repo.name);
        let rules: Vec<RestBranchRule> = self.rest_json("GET", &path, Option::<&()>::None)?;
        let mut ids: Vec<u64> = rules
            .into_iter()
            .filter(|rule| rule.ruleset_source_type == "Repository")
            .map(|rule| rule.ruleset_id)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids.into_iter().map(|id| self.get_ruleset(id)?.into_branch_ruleset()).collect()
    }

    fn add_merge_rule(&self, ruleset_id: u64, check: &RequiredCheck) -> Result<()> {
        let mut ruleset = self.get_ruleset(ruleset_id)?;
        require_check(&mut ruleset.rules, check)?;
        let bypass_actors = ruleset.bypass_actors.get_or_insert_with(Vec::new);
        if !bypass_actors.iter().any(RestBypassActor::is_repository_admin) {
            bypass_actors.push(RestBypassActor::repository_admin());
        }
        let path = format!("/repos/{}/{}/rulesets/{ruleset_id}", self.repo.owner, self.repo.name);
        let payload = serde_json::json!({ "rules": ruleset.rules, "bypass_actors": bypass_actors });
        let _: serde_json::Value = self.rest_json("PUT", &path, Some(&payload))?;
        Ok(())
    }

    fn create_merge_rule(&self, name: &str, branch: &str, check: &RequiredCheck) -> Result<()> {
        let mut rules = Vec::new();
        require_check(&mut rules, check)?;
        let path = format!("/repos/{}/{}/rulesets", self.repo.owner, self.repo.name);
        let payload = serde_json::json!({
            "name": name,
            "target": "branch",
            "enforcement": "active",
            "conditions": { "ref_name": { "include": [format!("refs/heads/{branch}")], "exclude": [] } },
            "rules": rules,
            "bypass_actors": [RestBypassActor::repository_admin()],
        });
        let _: serde_json::Value = self.rest_json("POST", &path, Some(&payload))?;
        Ok(())
    }

    fn environment_secret_names(&self, environment: &str) -> Result<Option<Vec<String>>> {
        let encoded = crate::encode_path_segment(environment);
        let path = format!("/repos/{}/{}/environments/{encoded}/secrets?per_page=100", self.repo.owner, self.repo.name);
        let listing: Option<RestEnvironmentSecrets> = self.rest_get_optional(&path)?;
        Ok(listing.map(|listing| listing.secrets.into_iter().map(|secret| secret.name).collect()))
    }

    fn disable_auto_merge(&self, pr_node_id: &str) -> Result<()> {
        let query = r"
            mutation($id: ID!) {
              disablePullRequestAutoMerge(input: {pullRequestId: $id}) {
                pullRequest { number }
              }
            }
        ";
        let _: serde_json::Value = self.graphql(query, &serde_json::json!({ "id": pr_node_id }))?;
        Ok(())
    }

    fn list_labels(&self) -> Result<Vec<RemoteLabel>> {
        let path = format!("/repos/{}/{}/labels?per_page=100", self.repo.owner, self.repo.name);
        self.rest_json("GET", &path, Option::<&()>::None)
    }

    fn create_label(&self, spec: LabelSpec) -> Result<()> {
        let path = format!("/repos/{}/{}/labels", self.repo.owner, self.repo.name);
        let payload = serde_json::json!({
            "name": spec.name,
            "color": spec.color,
            "description": spec.description,
        });
        let _: serde_json::Value = self.rest_json("POST", &path, Some(&payload))?;
        Ok(())
    }

    fn update_label(&self, spec: LabelSpec) -> Result<()> {
        let encoded = crate::encode_path_segment(spec.name);
        let path = format!("/repos/{}/{}/labels/{encoded}", self.repo.owner, self.repo.name);
        let payload = serde_json::json!({
            "new_name": spec.name,
            "color": spec.color,
            "description": spec.description,
        });
        let _: serde_json::Value = self.rest_json("PATCH", &path, Some(&payload))?;
        Ok(())
    }
}

impl GitHubAdapter {
    fn get_ruleset(&self, id: u64) -> Result<RestRuleset> {
        let path = format!("/repos/{}/{}/rulesets/{id}", self.repo.owner, self.repo.name);
        self.rest_json("GET", &path, Option::<&()>::None)
    }
}

/// Puts `check` into the `required_status_checks` rule among `rules`, adding that rule when there is none, in place of
/// any check with the same context.
fn require_check(rules: &mut Vec<RestRule>, check: &RequiredCheck) -> Result<()> {
    let wanted = RestRequiredCheck::from(check);
    let Some(rule) = rules.iter_mut().find(|rule| rule.kind == REQUIRED_STATUS_CHECKS) else {
        rules.push(RestRule {
            kind: REQUIRED_STATUS_CHECKS.to_owned(),
            parameters: Some(serde_json::json!({
                "strict_required_status_checks_policy": false,
                "required_status_checks": [wanted],
            })),
        });
        return Ok(());
    };
    let mut checks = rule.required_checks()?;
    checks.retain(|existing| existing.context != wanted.context);
    checks.push(wanted);
    let checks = serde_json::to_value(checks).map_err(|err| Error::Forge(err.to_string()))?;
    let Some(parameters) = rule.parameters.get_or_insert_with(|| serde_json::json!({})).as_object_mut() else {
        return Err(Error::Forge("a ruleset's required status checks rule has malformed parameters".to_owned()));
    };
    parameters.insert(REQUIRED_STATUS_CHECKS.to_owned(), checks);
    Ok(())
}

impl GitHubAdapter {
    /// Reads every page of a REST list, asking for the largest page GitHub serves.
    fn rest_pages<T: for<'de> Deserialize<'de>>(&self, path: &str) -> Result<Vec<T>> {
        let separator = if path.contains('?') { '&' } else { '?' };
        crate::read_all_pages(|page| {
            let paged = format!("{path}{separator}per_page={}&page={page}", crate::PAGE_SIZE);
            self.rest_json("GET", &paged, Option::<&()>::None)
        })
    }

    /// Lists conversation comments on watched pull requests and issues created at or after `since`.
    fn conversation_comments(&self, since: u64, watched: &WatchedTargets) -> Result<Vec<ForgeComment>> {
        let path = format!("{}/issues/comments?{}", self.repo_path(), created_since_query(since)?);
        let mut comments = Vec::new();
        for comment in self.rest_pages::<RestConversationComment>(&path)? {
            let number = number_at_end(&comment.issue_url)?;
            let target = if watched.pull_requests.contains(&number) {
                CommentTarget::PullRequest(number)
            } else if watched.issues.contains(&number) {
                CommentTarget::Issue(number)
            } else {
                continue;
            };
            let posted = Posted { id: comment.id, user: comment.user, body: comment.body, url: comment.html_url };
            comments.extend(posted.into_comment(CommentKind::Comment, target, &comment.created_at, since, None)?);
        }
        Ok(comments)
    }

    /// Lists inline review comments and replies on watched pull requests created at or after `since`.
    fn inline_comments(&self, since: u64, watched: &WatchedTargets) -> Result<Vec<ForgeComment>> {
        let path = format!("{}/pulls/comments?{}", self.repo_path(), created_since_query(since)?);
        let mut comments = Vec::new();
        for comment in self.rest_pages::<RestReviewComment>(&path)? {
            let number = number_at_end(&comment.pull_request_url)?;
            if !watched.pull_requests.contains(&number) {
                continue;
            }
            let location = CodeLocation { path: comment.path, line: comment.line.or(comment.original_line) };
            let posted = Posted { id: comment.id, user: comment.user, body: comment.body, url: comment.html_url };
            let target = CommentTarget::PullRequest(number);
            comments.extend(posted.into_comment(
                CommentKind::Inline,
                target,
                &comment.created_at,
                since,
                Some(location),
            )?);
        }
        Ok(comments)
    }

    /// Lists the bodies of reviews submitted at or after `since` on pull request `number`. A review without a body is
    /// left out, since its inline comments arrive on their own.
    fn review_bodies(&self, since: u64, number: u64) -> Result<Vec<ForgeComment>> {
        let mut comments = Vec::new();
        for review in self.rest_pages::<RestReviewBody>(&format!("{}/pulls/{number}/reviews", self.repo_path()))? {
            let (Some(body), Some(submitted_at)) =
                (review.body.filter(|body| !body.trim().is_empty()), review.submitted_at)
            else {
                continue;
            };
            let posted = Posted { id: review.id, user: review.user, body, url: review.html_url };
            let target = CommentTarget::PullRequest(number);
            comments.extend(posted.into_comment(CommentKind::Review, target, &submitted_at, since, None)?);
        }
        Ok(comments)
    }

    /// Returns whether `login` may write to the repository. GitHub reports `maintain` as `write` in this field, and
    /// answers 404 for a login that is no collaborator, such as a bot.
    fn can_write(&self, login: &str) -> Result<bool> {
        let path = format!("{}/collaborators/{}/permission", self.repo_path(), crate::encode_path_segment(login));
        let permission: Option<RestPermission> = self.rest_get_optional(&path)?;
        Ok(permission.is_some_and(|permission| matches!(permission.permission.as_str(), "admin" | "write")))
    }

    /// Reads `path` as JSON, or `None` when GitHub answers 404.
    fn rest_get_optional<T: for<'de> Deserialize<'de>>(&self, path: &str) -> Result<Option<T>> {
        self.rest_get_body(path, |body| {
            body.read_json().map_err(|err| Error::Forge(format!("GET {path} returned invalid JSON: {err}")))
        })
    }

    /// Reads `path` as text, or `None` when GitHub answers 404.
    fn rest_get_text_optional(&self, path: &str) -> Result<Option<String>> {
        self.rest_get_body(path, |body| {
            body.read_to_string().map_err(|err| Error::Forge(format!("GET {path} returned unreadable text: {err}")))
        })
    }

    /// Reads `path`'s body with `read`, or `None` when GitHub answers 404.
    fn rest_get_body<T>(&self, path: &str, read: impl FnOnce(&mut ureq::Body) -> Result<T>) -> Result<Option<T>> {
        let url = format!("{}{path}", self.rest_base_url);
        for attempt in 0..2_u8 {
            let token = self.bearer_token()?;
            let mut response =
                Self::apply_headers(self.agent.get(&url), &token).call().map_err(|err| Error::Http(err.to_string()))?;
            let status = response.status().as_u16();
            if self.invalidate_on_unauthorized(status, attempt) {
                continue;
            }
            if status == 404 {
                return Ok(None);
            }
            if !(200..300).contains(&status) {
                let body = response.body_mut().read_to_string().unwrap_or_else(|_| String::new());
                return Err(Error::Forge(format!("GET {path} failed with HTTP {status}: {body}")));
            }
            return read(response.body_mut()).map(Some);
        }
        Err(Error::Forge(format!("GET {path} failed after token refresh")))
    }

    fn repo_path(&self) -> String {
        format!("/repos/{}/{}", self.repo.owner, self.repo.name)
    }
}

/// Query naming comments updated at or after `since`, oldest first. GitHub filters `since` on update time, so callers
/// still drop comments created earlier.
fn created_since_query(since: u64) -> Result<String> {
    let since = crate::encode_path_segment(&crate::format_rfc3339_utc(since)?);
    Ok(format!("since={since}&sort=created&direction=asc"))
}

fn number_at_end(url: &str) -> Result<u64> {
    url.rsplit('/')
        .next()
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| Error::Forge(format!("comment names no issue or pull request number in {url}")))
}

/// Comment fields every kind of GitHub comment shares.
struct Posted {
    id: u64,
    user: Option<RestLogin>,
    body: String,
    url: String,
}

impl Posted {
    /// Returns the comment when it was created at or after `since` by a user GitHub still knows, its write access not
    /// yet resolved.
    fn into_comment(
        self,
        kind: CommentKind,
        target: CommentTarget,
        created_at: &str,
        since: u64,
        location: Option<CodeLocation>,
    ) -> Result<Option<ForgeComment>> {
        let created_at_epoch_secs = crate::parse_rfc3339_epoch_secs(created_at)
            .ok_or_else(|| Error::Forge(format!("comment {} has an unreadable time {created_at}", self.url)))?;
        if created_at_epoch_secs < since {
            return Ok(None);
        }
        let Some(user) = self.user else {
            return Ok(None);
        };
        Ok(Some(ForgeComment {
            id: self.id,
            kind,
            target,
            author: user.login,
            author_can_write: false,
            body: self.body,
            url: self.url,
            created_at_epoch_secs,
            location,
        }))
    }
}

fn parse_graphql_head_ci(commit: Option<&GraphQlPrHeadCommit>) -> Result<HeadCi> {
    let Some(commit) = commit else {
        return Ok(HeadCi::Unfinished);
    };
    let suites = workflow_suites(commit);
    let has_newer_run = suites.iter().any(|run| !run.is_completed());
    let latest = latest_completed_per_workflow(&suites);
    if let Some(failed) = latest.iter().filter(|run| run.concluded("failure")).max_by_key(|run| run.finished_at) {
        let failed_at_epoch_secs = failed
            .finished_at
            .ok_or_else(|| Error::Forge(format!("workflow run {} has an unreadable time", failed.url)))?;
        return Ok(HeadCi::Failed(CiFailure {
            workflow_name: failed.workflow_name.to_owned(),
            run_url: failed.url.to_owned(),
            failed_at_epoch_secs,
            has_newer_run,
        }));
    }
    if has_newer_run || latest.is_empty() {
        return Ok(HeadCi::Unfinished);
    }
    let unsuccessful = latest.iter().filter(|run| !run.concluded("success")).max_by_key(|run| run.finished_at);
    match unsuccessful.and_then(|run| run.suite.conclusion.as_deref()) {
        Some(conclusion) => Ok(HeadCi::Other(conclusion.to_ascii_lowercase())),
        None => Ok(HeadCi::Passed),
    }
}

/// Workflow run on a pull request's head, read from its check suite.
struct WorkflowSuite<'a> {
    suite: &'a GraphQlCheckSuite,
    workflow_name: &'a str,
    url: &'a str,
    /// When the suite last changed, or `None` when the forge wrote an unreadable time.
    finished_at: Option<u64>,
}

impl WorkflowSuite<'_> {
    fn is_completed(&self) -> bool {
        self.suite.conclusion.is_some() && self.suite.status.eq_ignore_ascii_case("COMPLETED")
    }

    fn concluded(&self, conclusion: &str) -> bool {
        self.suite.conclusion.as_deref().is_some_and(|seen| seen.eq_ignore_ascii_case(conclusion))
    }
}

/// Returns the head's workflow runs, leaving out `Review triage`, which judges the pull request rather than building it.
fn workflow_suites(commit: &GraphQlPrHeadCommit) -> Vec<WorkflowSuite<'_>> {
    commit
        .check_suites
        .nodes
        .iter()
        .filter_map(|suite| {
            let run = suite.workflow_run.as_ref()?;
            let workflow_name = run.workflow.as_ref().map_or("CI", |wf| wf.name.as_str());
            let finished_at = crate::parse_rfc3339_epoch_secs(suite.updated_at.as_deref().unwrap_or(&suite.created_at));
            (!workflow_name.eq_ignore_ascii_case(REVIEW_TRIAGE)).then_some(WorkflowSuite {
                suite,
                workflow_name,
                url: run.url.as_str(),
                finished_at,
            })
        })
        .collect()
}

/// Returns each workflow's latest completed run, so a workflow that passed later cannot hide another that failed.
fn latest_completed_per_workflow<'a>(suites: &'a [WorkflowSuite<'a>]) -> Vec<&'a WorkflowSuite<'a>> {
    let mut latest: BTreeMap<&str, &WorkflowSuite<'_>> = BTreeMap::new();
    for run in suites.iter().filter(|run| run.is_completed()) {
        let newer = latest.get(run.workflow_name).is_none_or(|seen| run.finished_at >= seen.finished_at);
        if newer {
            latest.insert(run.workflow_name, run);
        }
    }
    latest.into_values().collect()
}

const fn rest_merge_method(method: MergeMethod) -> &'static str {
    match method {
        MergeMethod::Merge => "merge",
        MergeMethod::Squash => "squash",
        MergeMethod::Rebase => "rebase",
    }
}

fn parse_mergeable(mergeable: Option<&str>) -> Mergeability {
    match mergeable {
        Some("MERGEABLE") => Mergeability::Clean,
        Some("CONFLICTING") => Mergeability::Conflicting,
        Some(_) | None => Mergeability::Unknown,
    }
}

fn parse_graphql_review_triage(commit: &GraphQlPrHeadCommit) -> Option<StatusVerdict> {
    let contexts = &commit.status.as_ref()?.contexts;
    contexts.iter().find(|ctx| ctx.context == REVIEW_TRIAGE).map(|ctx| StatusVerdict {
        state: ctx.state.to_ascii_lowercase(),
        description: ctx.description.clone().unwrap_or_default(),
        creator: ctx.creator.clone().map(|actor| rest_login(Some(actor))),
    })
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
struct GraphQlIssueData {
    repository: Option<GraphQlRepository>,
}

#[derive(Debug, Deserialize)]
struct GraphQlRepository {
    issue: Option<GraphQlIssue>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphQlIssue {
    number: u64,
    title: String,
    body: Option<String>,
    issue_type: Option<NamedNode>,
    labels: Nodes<NamedNode>,
    blocked_by: Nodes<BlockerNode>,
    comments: Nodes<GraphQlComment>,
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
struct BlockerNode {
    number: u64,
    state: String,
    #[serde(default)]
    repository: Option<BlockerRepository>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BlockerRepository {
    name_with_owner: String,
}

#[derive(Debug, Deserialize)]
struct RestClosedIssue {
    number: u64,
    closed_at: String,
    labels: Vec<NamedNode>,
    #[serde(default)]
    pull_request: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphQlComment {
    body: String,
    created_at: String,
    author: Option<GraphQlActor>,
}

#[derive(Debug, Clone, Deserialize)]
struct GraphQlActor {
    #[serde(rename = "__typename")]
    typename: Option<String>,
    login: String,
}

#[derive(Debug, Deserialize)]
struct RestEnvironmentSecrets {
    secrets: Vec<RestSecretName>,
}

#[derive(Debug, Deserialize)]
struct RestSecretName {
    name: String,
}

#[derive(Debug, Deserialize)]
struct RestIssueComment {
    id: u64,
    body: String,
}

#[derive(Debug, Deserialize)]
struct RestPullRequest {
    node_id: String,
    number: u64,
    title: String,
    body: Option<String>,
    head: RestGitRef,
    base: RestGitRef,
    user: RestLogin,
    labels: Vec<NamedNode>,
    #[serde(default)]
    auto_merge: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct RestPrSummary {
    number: u64,
    state: String,
    head: RestHeadSha,
}

#[derive(Debug, Deserialize)]
struct RestBranchName {
    #[serde(rename = "ref")]
    ref_name: String,
}

#[derive(Debug, Deserialize)]
struct RestClosedPr {
    number: u64,
    head: RestBranchName,
    base: RestBranchName,
    #[serde(default)]
    labels: Vec<NamedNode>,
    merged_at: Option<String>,
    closed_at: Option<String>,
    body: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RestConversationComment {
    id: u64,
    issue_url: String,
    html_url: String,
    body: String,
    created_at: String,
    user: Option<RestLogin>,
}

#[derive(Debug, Deserialize)]
struct RestReviewComment {
    id: u64,
    pull_request_url: String,
    html_url: String,
    body: String,
    created_at: String,
    user: Option<RestLogin>,
    path: String,
    line: Option<u64>,
    original_line: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct RestReviewBody {
    id: u64,
    html_url: String,
    body: Option<String>,
    /// Absent on a pending review, which only its author sees.
    submitted_at: Option<String>,
    user: Option<RestLogin>,
}

#[derive(Debug, Deserialize)]
struct RestPermission {
    permission: String,
}

#[derive(Debug, Deserialize)]
struct RestCommitStatus {
    context: String,
    state: String,
    description: Option<String>,
    target_url: Option<String>,
    #[serde(default)]
    creator: Option<RestLogin>,
    created_at: String,
}

impl RestCommitStatus {
    fn into_commit_status(self) -> Result<CommitStatus> {
        let created_at_epoch_secs = crate::parse_rfc3339_epoch_secs(&self.created_at).ok_or_else(|| {
            Error::Forge(format!("status {} has an unreadable time {}", self.context, self.created_at))
        })?;
        Ok(CommitStatus {
            verdict: StatusVerdict {
                state: self.state,
                description: self.description.unwrap_or_default(),
                creator: self.creator.map(|actor| actor.login),
            },
            target_url: self.target_url.unwrap_or_default(),
            created_at_epoch_secs,
        })
    }
}

#[derive(Debug, Deserialize)]
struct RestAuthenticatedUser {
    login: String,
    #[serde(rename = "type", default)]
    kind: String,
}

#[derive(Debug, Deserialize)]
struct RestIssueState {
    state: String,
    labels: Vec<NamedNode>,
}

#[derive(Debug, Deserialize)]
struct RestHeadSha {
    sha: String,
}

#[derive(Debug, Deserialize)]
struct RestGitRef {
    sha: String,
    #[serde(rename = "ref")]
    ref_name: String,
    /// `null` when the fork behind a pull request was deleted.
    #[serde(default)]
    repo: Option<RestRepoId>,
}

#[derive(Debug, Deserialize)]
struct RestRepoId {
    id: u64,
}

impl RestPullRequest {
    /// Treats a head without a known repository as a fork, so a deleted fork still needs the review label.
    fn origin(&self) -> PullRequestOrigin {
        match (&self.head.repo, &self.base.repo) {
            (Some(head), Some(base)) if head.id == base.id => PullRequestOrigin::SameRepository,
            _ => PullRequestOrigin::Fork,
        }
    }
}

#[derive(Debug, Deserialize)]
struct RestLogin {
    login: String,
}

#[derive(Debug, Deserialize)]
struct RestPrReview {
    user: RestLogin,
    state: String,
    commit_id: String,
}

#[derive(Debug, Deserialize)]
struct RestIssueEvent {
    event: String,
    label: Option<NamedNode>,
    actor: Option<RestLogin>,
    created_at: String,
}

#[derive(Debug, Deserialize)]
struct RestTriageRuns {
    workflow_runs: Vec<RestTriageRun>,
}

#[derive(Debug, Deserialize)]
struct RestTriageRun {
    id: u64,
    html_url: String,
    head_sha: String,
    event: String,
    display_title: String,
    conclusion: Option<String>,
    pull_requests: Vec<RestRunPullRequest>,
    created_at: String,
}

impl RestTriageRun {
    fn into_failed_run(self) -> Result<FailedTriageRun> {
        let created_at_epoch_secs = crate::parse_rfc3339_epoch_secs(&self.created_at).ok_or_else(|| {
            Error::Forge(format!("triage run {} has an unreadable time {}", self.html_url, self.created_at))
        })?;
        Ok(FailedTriageRun {
            id: self.id,
            url: self.html_url,
            head_sha: self.head_sha,
            event: self.event,
            display_title: self.display_title,
            pull_requests: self.pull_requests.into_iter().map(|pr| pr.number).collect(),
            created_at_epoch_secs,
        })
    }
}

#[derive(Debug, Deserialize)]
struct RestRunPullRequest {
    number: u64,
}

#[derive(Debug, Deserialize)]
struct RestRunJobs {
    jobs: Vec<RestRunJob>,
}

#[derive(Debug, Deserialize)]
struct RestRunJob {
    id: u64,
    conclusion: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RestWorkflowRuns {
    workflow_runs: Vec<RestWorkflowRun>,
}

#[derive(Debug, Deserialize)]
struct RestWorkflowRun {
    name: String,
    html_url: String,
    conclusion: Option<String>,
    created_at: String,
}

#[derive(Debug, Deserialize)]
struct RestBranchRule {
    ruleset_source_type: String,
    ruleset_id: u64,
}

#[derive(Debug, Deserialize)]
struct RestRuleset {
    id: u64,
    name: String,
    rules: Vec<RestRule>,
    /// Missing when the token cannot administer the repository.
    bypass_actors: Option<Vec<RestBypassActor>>,
}

impl RestRuleset {
    fn into_branch_ruleset(self) -> Result<BranchRuleset> {
        let bypass_actors = self.bypass_actors.ok_or_else(|| {
            Error::Forge(format!("ruleset `{}` hides its bypass actors; reading them needs admin access", self.name))
        })?;
        let mut required_checks = Vec::new();
        for rule in self.rules.iter().filter(|rule| rule.kind == REQUIRED_STATUS_CHECKS) {
            required_checks.extend(rule.required_checks()?.into_iter().map(RequiredCheck::from));
        }
        Ok(BranchRuleset {
            id: self.id,
            name: self.name,
            required_checks,
            bypassers: bypass_actors.iter().map(RestBypassActor::bypasser).collect(),
        })
    }
}

/// A ruleset rule, kept whole so writing the ruleset back leaves rules Egregore does not manage as they were.
#[derive(Debug, Deserialize, Serialize)]
struct RestRule {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parameters: Option<serde_json::Value>,
}

impl RestRule {
    fn required_checks(&self) -> Result<Vec<RestRequiredCheck>> {
        let Some(checks) = self.parameters.as_ref().and_then(|p| p.get(REQUIRED_STATUS_CHECKS)) else {
            return Ok(Vec::new());
        };
        serde_json::from_value(checks.clone())
            .map_err(|err| Error::Forge(format!("invalid required status checks in a ruleset: {err}")))
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct RestRequiredCheck {
    context: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    integration_id: Option<u64>,
}

impl From<&RequiredCheck> for RestRequiredCheck {
    fn from(check: &RequiredCheck) -> Self {
        Self { context: check.context.clone(), integration_id: check.ci_only.then_some(GITHUB_ACTIONS_APP_ID) }
    }
}

impl From<RestRequiredCheck> for RequiredCheck {
    fn from(check: RestRequiredCheck) -> Self {
        Self { context: check.context, ci_only: check.integration_id == Some(GITHUB_ACTIONS_APP_ID) }
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct RestBypassActor {
    actor_id: Option<u64>,
    actor_type: String,
    bypass_mode: String,
}

impl RestBypassActor {
    /// Lets the admin role merge a pull request past the ruleset, without opening direct pushes to the branch.
    fn repository_admin() -> Self {
        Self {
            actor_id: Some(REPOSITORY_ADMIN_ROLE_ID),
            actor_type: "RepositoryRole".to_owned(),
            bypass_mode: "pull_request".to_owned(),
        }
    }

    fn is_repository_admin(&self) -> bool {
        self.actor_type == "RepositoryRole" && self.actor_id == Some(REPOSITORY_ADMIN_ROLE_ID)
    }

    fn bypasser(&self) -> Bypasser {
        if self.is_repository_admin() {
            return Bypasser::RepositoryAdmin;
        }
        match self.actor_id {
            Some(id) => Bypasser::Other(format!("{} {id}", self.actor_type)),
            None => Bypasser::Other(self.actor_type.clone()),
        }
    }
}

#[derive(Debug, Deserialize)]
struct RestCreatedIssue {
    number: u64,
}

#[derive(Debug, Deserialize)]
struct RestIssueBody {
    body: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RestBranchPr {
    state: String,
    merged_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RestBranchPullRequest {
    number: u64,
    state: String,
    merged_at: Option<String>,
    merge_commit_sha: Option<String>,
    base: RestBranchName,
}

#[derive(Debug, Deserialize)]
struct RestCreatedPullRequest {
    number: u64,
    html_url: String,
}

#[derive(Debug, Deserialize)]
struct GraphQlOpenIssuesData {
    repository: Option<GraphQlOpenIssuesRepository>,
}

#[derive(Debug, Deserialize)]
struct GraphQlOpenIssuesRepository {
    issues: Nodes<GraphQlOpenIssue>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphQlOpenIssue {
    number: u64,
    title: String,
    created_at: String,
    issue_type: Option<NamedNode>,
    labels: Nodes<NamedNode>,
    blocked_by: Nodes<BlockerNode>,
    #[serde(default)]
    labeled: Nodes<GraphQlLabelEvent>,
    #[serde(default)]
    unlabeled: Nodes<GraphQlLabelEvent>,
}

/// Timeline `LabeledEvent` or `UnlabeledEvent`. Each kind comes in its own list, so removals never push the
/// application that marked an issue ready out of its window.
#[derive(Debug, Deserialize)]
struct GraphQlLabelEvent {
    label: Option<NamedNode>,
    actor: Option<GraphQlActor>,
    #[serde(rename = "createdAt")]
    created_at: String,
}

/// Returns who last applied and who last removed each label, and when, from `labeled` and `unlabeled` events each
/// listed oldest first, as the REST API names them.
///
/// # Errors
///
/// Returns an error if an event's time is unreadable.
fn latest_label_actors(labeled: Vec<GraphQlLabelEvent>, unlabeled: Vec<GraphQlLabelEvent>) -> Result<Vec<LabelActor>> {
    let mut actors = latest_per_label(labeled, LabelChangeKind::Added)?;
    actors.extend(latest_per_label(unlabeled, LabelChangeKind::Removed)?);
    Ok(actors)
}

fn latest_per_label(events: Vec<GraphQlLabelEvent>, change: LabelChangeKind) -> Result<Vec<LabelActor>> {
    let mut latest: Vec<LabelActor> = Vec::new();
    for event in events.into_iter().rev() {
        let Some(label) = event.label else {
            continue;
        };
        if latest.iter().any(|seen| seen.label == label.name) {
            continue;
        }
        let at_epoch_secs = crate::parse_rfc3339_epoch_secs(&event.created_at).ok_or_else(|| {
            Error::Forge(format!("label event for {} has an unreadable time {}", label.name, event.created_at))
        })?;
        latest.push(LabelActor { label: label.name, change, actor: rest_login(event.actor), at_epoch_secs });
    }
    Ok(latest)
}

/// Returns who last applied `label`.
fn last_label_applier(label_actors: &[LabelActor], label: &str) -> Option<String> {
    label_actors
        .iter()
        .find(|seen| seen.label == label && seen.change == LabelChangeKind::Added)
        .map(|seen| seen.actor.clone())
}

fn stage_from_label_name(label: &str) -> Option<Stage> {
    Stage::OPEN.into_iter().find(|stage| stage.label().map(EgregoreLabel::name) == Some(label))
}

fn previous_stage_from_present_labels(current: Stage, labels: &[String]) -> Option<Stage> {
    labels.iter().filter_map(|label| stage_from_label_name(label)).filter(|&stage| stage != current).max()
}

fn previous_stage_from_rest(current: Stage, labels: &[String], events: &[IssueEvent]) -> Option<Stage> {
    if let Some(stage) = previous_stage_from_present_labels(current, labels) {
        return Some(stage);
    }
    events
        .iter()
        .rev()
        .filter(|event| event.event == "labeled" || event.event == "unlabeled")
        .filter_map(|event| event.label.as_deref().and_then(stage_from_label_name))
        .find(|&stage| stage != current)
}

fn previous_stage_from_graphql(
    current: Stage,
    labels: &[String],
    labeled: &[GraphQlLabelEvent],
    unlabeled: &[GraphQlLabelEvent],
) -> Option<Stage> {
    if let Some(stage) = previous_stage_from_present_labels(current, labels) {
        return Some(stage);
    }
    labeled
        .iter()
        .rev()
        .chain(unlabeled.iter().rev())
        .filter_map(|event| event.label.as_ref().and_then(|label| stage_from_label_name(&label.name)))
        .find(|&stage| stage != current)
}

/// Names `actor` as REST and workflow events do: GraphQL drops a bot's `[bot]` suffix, and a deleted account is
/// `ghost`.
fn rest_login(actor: Option<GraphQlActor>) -> String {
    match actor {
        Some(GraphQlActor { typename, login }) if typename.as_deref() == Some("Bot") => format!("{login}[bot]"),
        Some(GraphQlActor { login, .. }) => login,
        None => "ghost".to_owned(),
    }
}
#[derive(Debug, Deserialize)]
struct GraphQlOpenPrsData {
    repository: Option<GraphQlOpenPrsRepository>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphQlOpenPrsRepository {
    pull_requests: Nodes<GraphQlOpenPr>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphQlOpenPr {
    number: u64,
    title: String,
    #[serde(default)]
    body: String,
    head_ref_oid: String,
    head_ref_name: String,
    base_ref_name: String,
    #[serde(default)]
    is_draft: bool,
    /// `MERGEABLE`, `CONFLICTING`, or `UNKNOWN`. Optional so that a response without it reads as unknown.
    #[serde(default)]
    mergeable: Option<String>,
    #[serde(default)]
    review_threads: GraphQlReviewThreads,
    labels: Nodes<NamedNode>,
    #[serde(default)]
    labeled: Nodes<GraphQlLabelEvent>,
    #[serde(default)]
    unlabeled: Nodes<GraphQlLabelEvent>,
    commits: Nodes<GraphQlCommitNode>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphQlReviewThreads {
    total_count: usize,
    nodes: Vec<GraphQlReviewThread>,
}

impl GraphQlReviewThreads {
    /// Counts a thread beyond the first page as unresolved, since nothing read says otherwise.
    fn has_unresolved(&self) -> bool {
        self.total_count > self.nodes.len() || self.nodes.iter().any(|thread| !thread.is_resolved)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphQlReviewThread {
    is_resolved: bool,
}

#[derive(Debug, Deserialize)]
struct RestBranchHead {
    commit: RestCommitSha,
}

#[derive(Debug, Deserialize)]
struct RestCommitSha {
    sha: String,
}

#[derive(Debug, Deserialize)]
struct RestComparison {
    behind_by: u64,
}

#[derive(Debug, Deserialize)]
struct GraphQlCommitNode {
    commit: GraphQlPrHeadCommit,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphQlPrHeadCommit {
    status: Option<GraphQlCommitStatus>,
    #[serde(default)]
    check_suites: Nodes<GraphQlCheckSuite>,
}

#[derive(Debug, Deserialize)]
struct GraphQlCommitStatus {
    contexts: Vec<GraphQlStatusContext>,
}

#[derive(Debug, Deserialize)]
struct GraphQlStatusContext {
    context: String,
    state: String,
    description: Option<String>,
    #[serde(default)]
    creator: Option<GraphQlActor>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphQlCheckSuite {
    #[serde(default)]
    status: String,
    conclusion: Option<String>,
    created_at: String,
    updated_at: Option<String>,
    workflow_run: Option<GraphQlWorkflowRun>,
}

#[derive(Debug, Deserialize)]
struct GraphQlWorkflowRun {
    url: String,
    workflow: Option<NamedNode>,
}

#[cfg(test)]
mod tests {
    use egregore_domain::labels::EgregoreLabel;
    use egregore_domain::ports::{HeadCi, LabelActor, LabelChangeKind};

    use super::{
        GraphQlLabelEvent, GraphQlPrHeadCommit, last_label_applier, latest_label_actors, parse_graphql_head_ci,
    };

    /// Builds a head commit from `(workflow, status, conclusion, updated_at)` suites.
    fn head(suites: &[(&str, &str, Option<&str>, &str)]) -> GraphQlPrHeadCommit {
        let nodes: Vec<serde_json::Value> = suites
            .iter()
            .map(|(workflow, status, conclusion, at)| {
                serde_json::json!({
                    "status": status,
                    "conclusion": conclusion,
                    "createdAt": "2026-12-08T10:00:00Z",
                    "updatedAt": at,
                    "workflowRun": { "url": format!("https://ci.example/{workflow}"), "workflow": { "name": workflow } },
                })
            })
            .collect();
        serde_json::from_value(serde_json::json!({ "checkSuites": { "nodes": nodes } })).expect("head commit")
    }

    fn ci(suites: &[(&str, &str, Option<&str>, &str)]) -> HeadCi {
        parse_graphql_head_ci(Some(&head(suites))).expect("head CI")
    }

    #[test]
    fn a_head_passes_only_when_every_workflow_passed_and_none_still_runs() {
        let passed = ci(&[
            ("CI", "COMPLETED", Some("SUCCESS"), "2026-12-08T11:00:00Z"),
            ("Docs", "COMPLETED", Some("SUCCESS"), "2026-12-08T11:05:00Z"),
        ]);
        let running = ci(&[
            ("CI", "IN_PROGRESS", None, "2026-12-08T11:00:00Z"),
            ("Docs", "COMPLETED", Some("SUCCESS"), "2026-12-08T11:05:00Z"),
        ]);

        assert_eq!(passed, HeadCi::Passed);
        assert_eq!(running, HeadCi::Unfinished);
    }

    #[test]
    fn a_failed_workflow_is_not_hidden_by_another_that_passed_later() {
        let head_ci = ci(&[
            ("CI", "COMPLETED", Some("FAILURE"), "2026-12-08T11:00:00Z"),
            ("Docs", "COMPLETED", Some("SUCCESS"), "2026-12-08T11:05:00Z"),
        ]);

        let HeadCi::Failed(failure) = head_ci else { panic!("expected a failure, got {head_ci:?}") };
        assert_eq!((failure.workflow_name.as_str(), failure.has_newer_run), ("CI", false));
    }

    #[test]
    fn a_workflow_that_passed_on_a_later_run_no_longer_fails_the_head() {
        let head_ci = ci(&[
            ("CI", "COMPLETED", Some("FAILURE"), "2026-12-08T11:00:00Z"),
            ("CI", "COMPLETED", Some("SUCCESS"), "2026-12-08T11:10:00Z"),
        ]);

        assert_eq!(head_ci, HeadCi::Passed);
    }

    #[test]
    fn a_failure_with_a_run_still_going_reports_the_newer_run() {
        let head_ci = ci(&[
            ("CI", "COMPLETED", Some("FAILURE"), "2026-12-08T11:00:00Z"),
            ("CI", "QUEUED", None, "2026-12-08T11:10:00Z"),
        ]);

        let HeadCi::Failed(failure) = head_ci else { panic!("expected a failure, got {head_ci:?}") };
        assert!(failure.has_newer_run);
    }

    /// 2026-12-05T16:00:00Z, when the first event in each `events` list happened.
    const FIRST_EVENT_AT: u64 = 1_796_486_400;

    /// Returns timeline events a minute apart, starting at `FIRST_EVENT_AT`.
    fn events(changes: &[(&str, &str, &str)]) -> Vec<GraphQlLabelEvent> {
        let nodes = changes
            .iter()
            .enumerate()
            .map(|(minute, (label, actor_type, login))| {
                serde_json::json!({
                    "createdAt": format!("2026-12-05T16:{minute:02}:00Z"),
                    "label": { "name": label },
                    "actor": { "__typename": actor_type, "login": login },
                })
            })
            .collect();
        serde_json::from_value(serde_json::Value::Array(nodes)).expect("timeline events")
    }

    fn actor(label: &str, change: LabelChangeKind, actor: &str, minute: u64) -> LabelActor {
        LabelActor {
            label: label.to_owned(),
            change,
            actor: actor.to_owned(),
            at_epoch_secs: FIRST_EVENT_AT + minute * 60,
        }
    }

    #[test]
    fn the_latest_application_and_removal_of_each_label_names_its_actor_and_time() {
        let labeled =
            events(&[("egregore:triage", "User", "xarillian"), ("egregore:implementation", "Bot", "github-actions")]);
        let unlabeled = events(&[("egregore:triage", "User", "mallory"), ("egregore:triage", "Bot", "github-actions")]);

        let actors = latest_label_actors(labeled, unlabeled).expect("readable times");

        assert_eq!(
            actors,
            [
                actor("egregore:implementation", LabelChangeKind::Added, "github-actions[bot]", 1),
                actor("egregore:triage", LabelChangeKind::Added, "xarillian", 0),
                actor("egregore:triage", LabelChangeKind::Removed, "github-actions[bot]", 1),
            ]
        );
    }

    #[test]
    fn a_label_event_with_an_unreadable_time_fails_the_read() {
        let labeled = serde_json::from_value(serde_json::json!([
            { "createdAt": "yesterday", "label": { "name": "egregore:triage" }, "actor": null }
        ]))
        .expect("timeline events");

        assert!(latest_label_actors(labeled, Vec::new()).is_err());
    }

    #[test]
    fn the_ready_marker_is_whoever_last_applied_implementation_not_whoever_removed_it() {
        let labeled =
            events(&[("egregore:implementation", "User", "mallory"), ("egregore:implementation", "User", "xarillian")]);
        let unlabeled = events(&[("egregore:implementation", "User", "mallory")]);

        assert_eq!(
            last_label_applier(
                &latest_label_actors(labeled, unlabeled).expect("readable times"),
                EgregoreLabel::Implementation.name()
            )
            .as_deref(),
            Some("xarillian")
        );
        assert_eq!(last_label_applier(&[], EgregoreLabel::Implementation.name()), None);
    }
}
