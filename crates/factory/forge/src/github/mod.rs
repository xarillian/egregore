//! GitHub REST and GraphQL adapter implementing [`CodeForge`] and [`egregore_factory_rules::ports::IssueTracker`].

pub mod app_auth;
mod forge;
mod job_log;
mod queue;
mod relations;
mod retire;
mod status;
mod tracker;
mod types;

#[cfg(test)]
mod tests;

use std::fmt;
use std::sync::{Arc, OnceLock};
use types::*;

use serde::Serialize;
use serde::de::DeserializeOwned;

use egregore_factory_rules::daemon::{QueuedIssue, Stage};
use egregore_factory_rules::error::{Error, Result};

use egregore_factory_rules::issue_status::IssueStatus;
use egregore_factory_rules::labels::LabelNames;
use egregore_factory_rules::ports::{
    CodeForge, CodeLocation, CommentKind, CommentTarget, ForgeComment, HeadGuarded, IssueId, RepoId, RequiredCheck,
    WatchedTargets,
};
use egregore_factory_rules::queue::{Assignee, AssigneeTerm, QueueFilter};
use egregore_factory_rules::triage::issue_rules::IssueType;

use crate::http::TransportResult as _;

pub use app_auth::GitHubAppTokenProvider;
pub use retire::RetireReport;

const DEFAULT_REST_URL: &str = "https://api.github.com";
const DEFAULT_GRAPHQL_URL: &str = "https://api.github.com/graphql";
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

/// Blocking GitHub client serving both as a [`CodeForge`] and an [`egregore_factory_rules::ports::IssueTracker`].
pub struct GitHubAdapter {
    repo: RepoId,
    rest_base_url: String,
    graphql_url: String,
    auth: GitHubAuth,
    agent: ureq::Agent,
    statuses: OnceLock<Vec<status::PlanningStatus>>,
    queue: QueueFilter,
    maintainer: String,
    labels: LabelNames,
    /// The status of issues that are not ready.
    backlog: String,
    /// The login `@daemon` searches for, or `None` for an App bot, which GitHub never lets anyone assign an issue to.
    daemon_login: OnceLock<Option<String>>,
    /// The authenticated login for this token, cached once resolved.
    own_login: OnceLock<String>,
}

impl fmt::Debug for GitHubAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubAdapter")
            .field("repo", &self.repo)
            .field("rest_base_url", &self.rest_base_url)
            .field("graphql_url", &self.graphql_url)
            .field("auth", &self.auth)
            .field("queue", &self.queue)
            .field("maintainer", &self.maintainer)
            .finish_non_exhaustive()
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
        Self {
            maintainer: repo.owner.clone(),
            repo,
            rest_base_url: rest_base_url.into().trim_end_matches('/').to_owned(),
            graphql_url: graphql_url.into(),
            auth,
            agent: crate::http::agent(),
            statuses: OnceLock::new(),
            queue: QueueFilter::default(),
            labels: LabelNames::default(),
            backlog: IssueStatus::Backlog.name().to_owned(),
            daemon_login: OnceLock::new(),
            own_login: OnceLock::new(),
        }
    }

    /// Lists unclaimed issues only when they pass `queue`, resolving `@maintainer` to the `maintainer` login.
    #[must_use]
    pub fn with_queue(mut self, queue: QueueFilter, maintainer: impl Into<String>) -> Self {
        self.queue = queue;
        self.maintainer = maintainer.into();
        self
    }

    /// Uses the project's own names for the priority and duplicate labels.
    #[must_use]
    pub fn with_labels(mut self, labels: LabelNames) -> Self {
        self.labels = labels;
        self
    }

    /// Moves issues that are not ready to the status named `backlog`.
    #[must_use]
    pub fn with_backlog(mut self, backlog: impl Into<String>) -> Self {
        self.backlog = backlog.into();
        self
    }

    /// Returns the queue assignees with `@daemon` resolved to the credentials' login, each login sent once. A bot
    /// daemon drops out, since no issue can be assigned to it.
    fn queue_assignees(&self) -> Result<Vec<AssigneeTerm<'_>>> {
        if !self.queue.assignees().contains(&Assignee::Daemon) {
            return Ok(self.queue.assignee_terms(None, Some(&self.maintainer)));
        }
        Ok(match self.daemon_login()? {
            Some(login) => self.queue.assignee_terms(Some(login), Some(&self.maintainer)),
            None => {
                let mut terms = self.queue.assignee_terms(None, Some(&self.maintainer));
                terms.retain(|term| *term != AssigneeTerm::Daemon);
                terms
            }
        })
    }

    fn daemon_login(&self) -> Result<Option<&str>> {
        if let Some(login) = self.daemon_login.get() {
            return Ok(login.as_deref());
        }
        let actor = self.authenticated_actor()?;
        let _cached = self.own_login.get_or_init(|| actor.login.clone());
        let login = (!actor.is_bot).then_some(actor.login);
        Ok(self.daemon_login.get_or_init(|| login).as_deref())
    }

    fn own_login(&self) -> Result<&str> {
        if let Some(login) = self.own_login.get() {
            return Ok(login);
        }
        let login = self.authenticated_actor()?.login;
        Ok(self.own_login.get_or_init(|| login))
    }

    fn bearer_token(&self) -> Result<String> {
        match &self.auth {
            GitHubAuth::Static(token) => Ok(token.clone()),
            GitHubAuth::App(provider) => provider.token(),
        }
    }

    /// Sends a request built by `send` with the current token. When GitHub answers 401 to an App token, sends it once
    /// more with a freshly exchanged one, since GitHub may revoke an installation token before it expires.
    fn send_authorized(&self, send: impl Fn(&str) -> Result<crate::http::Response>) -> Result<crate::http::Response> {
        let response = send(&self.bearer_token()?)?;
        if response.status().as_u16() == 401
            && let GitHubAuth::App(provider) = &self.auth
        {
            provider.invalidate();
            return send(&self.bearer_token()?);
        }
        Ok(response)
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
            IssueId::Forgejo(n) => {
                Err(Error::Tracker(format!("GitHub tracker expected a GitHub issue ID, got Forgejo issue `#{n}`")))
            }
        }
    }

    fn add_labels(&self, number: u64, labels: &[&str]) -> Result<()> {
        if labels.is_empty() {
            return Ok(());
        }
        let path = format!("{}/labels", self.issue_path(number));
        let payload = serde_json::json!({ "labels": labels });
        let _: serde_json::Value = self.rest_json("POST", &path, Some(&payload))?;
        Ok(())
    }

    /// Removes `label` from the issue. A label the issue does not carry is already removed.
    fn remove_label(&self, number: u64, label: &str) -> Result<()> {
        let encoded = crate::http::encode_path_segment(label);
        self.delete_if_present(&format!("{}/labels/{encoded}", self.issue_path(number))).map(drop)
    }

    /// Sends a DELETE to `path` and returns whether it found something to delete.
    fn delete_if_present(&self, path: &str) -> Result<bool> {
        let url = format!("{}{path}", self.rest_base_url);
        let response =
            self.send_authorized(|token| with_github_headers(self.agent.delete(&url), token).call().transport())?;
        if response.status().as_u16() == 404 {
            return Ok(false);
        }
        crate::http::require_success("DELETE", path, response).map(|_| true)
    }

    /// Returns the issue `node` describes at `stage`.
    fn queued_issue(&self, node: GraphQlOpenIssue, stage: Stage) -> Result<QueuedIssue> {
        let labels: Vec<String> = node.labels.nodes.into_iter().map(|l| l.name).collect();
        let priority = self.labels.from_labels(labels.iter().map(String::as_str));
        let open_blockers = self.open_blocker_names(node.blocked_by);
        let label_actors = latest_label_actors(node.labeled.nodes, node.unlabeled.nodes)?;
        Ok(QueuedIssue {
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
            stage_actor: None,
            previous_stage: None,
            label_actors,
        })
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

    fn upsert_feedback_comment(&self, number: u64, body: &str) -> Result<()> {
        let mut marked: Vec<RestIssueComment> = self.rest_pages(&format!("{}/comments", self.issue_path(number)))?;
        marked.retain(|c| c.body.contains(crate::feedback::MARKER));
        let found_id = if marked.is_empty() {
            None
        } else {
            let own_login = self.own_login()?;
            marked
                .into_iter()
                .rev()
                .find(|c| c.user.as_ref().is_some_and(|user| user.login.eq_ignore_ascii_case(own_login)))
                .map(|c| c.id)
        };

        match found_id {
            Some(comment_id) => self.edit_comment(comment_id, body),
            None => self.post_comment(number, body),
        }
    }

    fn edit_comment(&self, comment_id: u64, body: &str) -> Result<()> {
        let path = format!("{}/issues/comments/{comment_id}", self.repo_path());
        let payload = serde_json::json!({ "body": body });
        let _: serde_json::Value = self.rest_json("PATCH", &path, Some(&payload))?;
        Ok(())
    }

    fn issue_path(&self, number: u64) -> String {
        format!("{}/issues/{number}", self.repo_path())
    }

    fn update_issue(&self, number: u64, payload: &serde_json::Value) -> Result<()> {
        let _: serde_json::Value = self.rest_json("PATCH", &self.issue_path(number), Some(payload))?;
        Ok(())
    }

    /// Lists pull requests whose head is `branch` in this repository, newest first.
    fn pulls_for_branch<T: DeserializeOwned>(&self, branch: &str) -> Result<Vec<T>> {
        let head = crate::http::encode_path_segment(&format!("{}:{branch}", self.repo.owner));
        self.rest_get(&format!("{}/pulls?head={head}&state=all&per_page=10", self.repo_path()))
    }

    fn post_comment(&self, number: u64, body: &str) -> Result<()> {
        let path = format!("{}/comments", self.issue_path(number));
        let payload = serde_json::json!({ "body": body });
        let _: serde_json::Value = self.rest_json("POST", &path, Some(&payload))?;
        Ok(())
    }

    fn rest_get<Resp: DeserializeOwned>(&self, path: &str) -> Result<Resp> {
        self.rest_json("GET", path, Option::<&()>::None)
    }

    fn rest_json<Req: Serialize, Resp: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<&Req>,
    ) -> Result<Resp> {
        let url = format!("{}{path}", self.rest_base_url);
        let response = self.send_authorized(|token| {
            match (method, body) {
                ("GET", None) => with_github_headers(self.agent.get(&url), token).call(),
                ("POST", Some(payload)) => with_github_headers(self.agent.post(&url), token).send_json(payload),
                ("PATCH", Some(payload)) => with_github_headers(self.agent.patch(&url), token).send_json(payload),
                ("PUT", Some(payload)) => with_github_headers(self.agent.put(&url), token).send_json(payload),
                _ => return Err(Error::Forge(format!("unsupported REST call {method} {path}"))),
            }
            .transport()
        })?;
        crate::http::read_json_response(method, path, response)
    }

    fn put_head_guarded(
        &self,
        path: &str,
        payload: &serde_json::Value,
        moved_status: Option<u16>,
    ) -> Result<HeadGuarded> {
        let url = format!("{}{path}", self.rest_base_url);
        let response = self
            .send_authorized(|token| with_github_headers(self.agent.put(&url), token).send_json(payload).transport())?;
        crate::http::read_head_guarded("PUT", path, response, moved_status)
    }

    fn graphql<Resp: DeserializeOwned>(&self, query: &str, variables: &serde_json::Value) -> Result<Resp> {
        let payload = serde_json::json!({ "query": query, "variables": variables });
        let response = self.send_authorized(|token| {
            with_github_headers(self.agent.post(&self.graphql_url), token).send_json(&payload).transport()
        })?;
        let envelope: crate::http::GraphQlEnvelope =
            crate::http::read_json_response("POST", &self.graphql_url, response)?;
        envelope.into_data("GraphQL", Error::Forge)
    }

    fn repository_not_found(&self) -> Error {
        Error::Forge(format!("GitHub has no repository {}", self.repo))
    }

    /// Returns the nodes of every page of the list that `page_of` takes from an answer. `query` must read the cursor
    /// from `$after`.
    fn graphql_pages<Resp: DeserializeOwned, T>(
        &self,
        query: &str,
        mut variables: serde_json::Value,
        page_of: impl Fn(Resp) -> Result<Page<T>>,
    ) -> Result<Vec<T>> {
        let mut nodes = Vec::new();
        loop {
            let page = page_of(self.graphql(query, &variables)?)?;
            nodes.extend(page.nodes);
            match page.page_info.next_cursor() {
                Some(cursor) => variables["after"] = cursor.into(),
                None => return Ok(nodes),
            }
        }
    }
}

/// Adds the headers every GitHub REST and GraphQL request carries, authenticated with `token`.
pub(super) fn with_github_headers<B>(builder: ureq::RequestBuilder<B>, token: &str) -> ureq::RequestBuilder<B> {
    builder
        .header("Authorization", &format!("Bearer {token}"))
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header("User-Agent", "egregore")
}

impl GitHubAdapter {
    /// Returns the first of `runs` that GitHub cancelled because a job ran past its `timeout-minutes`.
    ///
    /// GitHub concludes such a run as `cancelled`, like one that a newer push cancelled. The annotation on the job is
    /// what tells them apart. Sends no request when no run was cancelled.
    fn newest_timed_out<'a>(&self, runs: &'a [RestWorkflowRun]) -> Result<Option<&'a RestWorkflowRun>> {
        let cancelled = runs.iter().filter(|run| run.conclusion.as_deref() == Some(CANCELLED));
        let suites: Vec<&str> = cancelled.filter_map(|run| run.check_suite_node_id.as_deref()).collect();
        if suites.is_empty() {
            return Ok(None);
        }
        let query = r"
            query($suites: [ID!]!) {
              nodes(ids: $suites) {
                ... on CheckSuite {
                  id
                  checkRuns(first: 100, filterBy: { checkType: LATEST }) {
                    nodes { conclusion annotations(first: 10) { nodes { message } } }
                  }
                }
              }
            }
        ";
        let data: GraphQlCheckSuitesData = self.graphql(query, &serde_json::json!({ "suites": suites }))?;
        let timed_out: Vec<String> = data
            .nodes
            .into_iter()
            .flatten()
            .filter(GraphQlSuiteJobs::has_timed_out_job)
            .map(|suite| suite.id)
            .collect();
        Ok(runs.iter().find(|run| run.check_suite_node_id.as_ref().is_some_and(|suite| timed_out.contains(suite))))
    }

    fn get_ruleset(&self, id: u64) -> Result<RestRuleset> {
        self.rest_get(&format!("{}/rulesets/{id}", self.repo_path()))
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
    fn rest_pages<T: DeserializeOwned>(&self, path: &str) -> Result<Vec<T>> {
        crate::http::read_all_pages(path, "per_page", crate::http::PAGE_SIZE, |paged| self.rest_get(paged))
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
        let path = format!("{}/collaborators/{}/permission", self.repo_path(), crate::http::encode_path_segment(login));
        let permission: Option<RestPermission> = self.rest_get_optional(&path)?;
        Ok(permission.is_some_and(|permission| matches!(permission.permission.as_str(), "admin" | "write")))
    }

    /// Reads `path` as JSON, or `None` when GitHub answers 404.
    fn rest_get_optional<T: DeserializeOwned>(&self, path: &str) -> Result<Option<T>> {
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

    /// Reads `path`'s body with `read`, or `None` when GitHub answers 404, or 410 for a deleted issue.
    fn rest_get_body<T>(&self, path: &str, read: impl FnOnce(&mut ureq::Body) -> Result<T>) -> Result<Option<T>> {
        let url = format!("{}{path}", self.rest_base_url);
        let response =
            self.send_authorized(|token| with_github_headers(self.agent.get(&url), token).call().transport())?;
        if matches!(response.status().as_u16(), 404 | 410) {
            return Ok(None);
        }
        read(crate::http::require_success("GET", path, response)?.body_mut()).map(Some)
    }

    /// Lists the workflow runs that a pull request event started on `sha`, newest first.
    fn pull_request_runs(&self, sha: &str) -> Result<Vec<types::RestWorkflowRun>> {
        let path = format!("{}/actions/runs?head_sha={sha}&event=pull_request&per_page=50", self.repo_path());
        Ok(self.rest_get::<types::RestWorkflowRuns>(&path)?.workflow_runs)
    }

    fn repo_path(&self) -> String {
        format!("/repos/{}/{}", self.repo.owner, self.repo.name)
    }
}

/// Query naming comments updated at or after `since`, oldest first. GitHub filters `since` on update time, so callers
/// still drop comments created earlier.
fn created_since_query(since: u64) -> Result<String> {
    let since = crate::http::encode_path_segment(&egregore_contracts::time::rfc3339_utc(since)?);
    Ok(format!("since={since}&sort=created&direction=asc"))
}

fn number_at_end(url: &str) -> Result<u64> {
    url.rsplit('/')
        .next()
        .and_then(|n| n.parse().ok())
        .ok_or_else(|| Error::Forge(format!("comment names no issue or pull request number in {url}")))
}
