//! GitHub REST and GraphQL client for issues, pull requests, labels, check runs, and auto-merge.

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config::AutoMergeMode;
use crate::error::{Error, Result};
use crate::issue_rules::IssueType;
use crate::labels::LabelSpec;

const DEFAULT_REST_URL: &str = "https://api.github.com";
const DEFAULT_GRAPHQL_URL: &str = "https://api.github.com/graphql";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Validated `owner/repo` identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RepoId {
    pub owner: String,
    pub name: String,
}

impl RepoId {
    /// Parses a repository slug of the form `owner/repo`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if the slug is not two non-empty segments without whitespace.
    pub fn parse(slug: &str) -> Result<Self> {
        let Some((owner, name)) = slug.split_once('/') else {
            return Err(Error::Validation(format!("repository must be `owner/repo`, got `{slug}`")));
        };
        if owner.is_empty()
            || name.is_empty()
            || name.contains('/')
            || owner.chars().any(char::is_whitespace)
            || name.chars().any(char::is_whitespace)
        {
            return Err(Error::Validation(format!("invalid repository slug `{slug}`")));
        }
        Ok(Self { owner: owner.to_owned(), name: name.to_owned() })
    }
}

impl fmt::Display for RepoId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

/// Author classification used to exclude automated triage comments from classifier input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommentAuthorKind {
    Human,
    Bot,
}

/// Comment on a GitHub issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueComment {
    pub id: Option<u64>,
    pub author: String,
    pub body: String,
    pub created_at: String,
    pub author_kind: CommentAuthorKind,
}

/// GitHub issue snapshot returned by GraphQL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubIssue {
    pub number: u64,
    pub title: String,
    pub body: Option<String>,
    pub labels: Vec<String>,
    pub issue_type: Option<IssueType>,
    pub comments: Vec<IssueComment>,
    pub open_blockers: Vec<u64>,
}

/// Label currently configured on a GitHub repository.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RemoteLabel {
    pub name: String,
    pub color: String,
    pub description: Option<String>,
}

/// Pull request metadata retrieved from GitHub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubPullRequest {
    pub node_id: String,
    pub number: u64,
    pub title: String,
    pub body: String,
    pub head_sha: String,
    pub head_ref: String,
    pub base_ref: String,
    pub base_sha: String,
    pub author: String,
    pub labels: Vec<String>,
    pub additions: usize,
    pub deletions: usize,
}

/// Pull request review entry used for maintainer sign-off detection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrReview {
    pub author: String,
    pub state: String,
    pub commit_id: String,
}

/// Issue/PR timeline event used to verify post-push label timing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueEvent {
    pub event: String,
    pub label: Option<String>,
    pub actor: Option<String>,
    pub created_at: String,
}

/// Latest CI workflow run for a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiRun {
    pub conclusion: Option<String>,
    pub created_at: String,
}

/// Payload for publishing a GitHub check run on a pull request head commit.
#[derive(Debug, Clone, Serialize)]
pub struct CheckRunRequest {
    pub name: String,
    pub head_sha: String,
    pub conclusion: String,
    pub details_url: String,
    pub output: CheckRunOutput,
}

/// Title and Markdown summary attached to a GitHub check run.
#[derive(Debug, Clone, Serialize)]
pub struct CheckRunOutput {
    pub title: String,
    pub summary: String,
}

/// Blocking HTTP client for GitHub REST and GraphQL APIs.
pub struct GitHubClient {
    rest_base_url: String,
    graphql_url: String,
    token: String,
    agent: ureq::Agent,
}

impl fmt::Debug for GitHubClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubClient")
            .field("rest_base_url", &self.rest_base_url)
            .field("graphql_url", &self.graphql_url)
            .field("token", &"[REDACTED]")
            .finish()
    }
}

impl GitHubClient {
    /// Creates a client targeting `api.github.com`.
    #[must_use]
    pub fn new(token: impl Into<String>) -> Self {
        Self::with_urls(DEFAULT_REST_URL, DEFAULT_GRAPHQL_URL, token)
    }

    /// Creates a client targeting custom REST and GraphQL base URLs (for integration tests).
    #[must_use]
    pub fn with_urls(
        rest_base_url: impl Into<String>,
        graphql_url: impl Into<String>,
        token: impl Into<String>,
    ) -> Self {
        let config =
            ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(REQUEST_TIMEOUT)).build();
        let rest = rest_base_url.into().trim_end_matches('/').to_owned();
        Self { rest_base_url: rest, graphql_url: graphql_url.into(), token: token.into(), agent: config.into() }
    }

    /// Fetches a GitHub issue via GraphQL, including labels, issue type, comments, and `blockedBy`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] on transport error or [`Error::GitHub`] on API/GraphQL errors.
    pub fn get_issue(&self, repo: &RepoId, number: u64) -> Result<GitHubIssue> {
        let query = r"
            query($owner: String!, $name: String!, $number: Int!) {
              repository(owner: $owner, name: $name) {
                issue(number: $number) {
                  number
                  title
                  body
                  issueType { name }
                  labels(first: 50) { nodes { name } }
                  blockedBy(first: 50) { nodes { number state } }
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
            "owner": repo.owner,
            "name": repo.name,
            "number": number,
        });
        let data: GraphQlIssueData = self.graphql(query, &variables)?;
        let raw = data
            .repository
            .and_then(|r| r.issue)
            .ok_or_else(|| Error::GitHub(format!("issue {repo}#{number} was not found")))?;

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
                IssueComment { id: None, author, body: c.body, created_at: c.created_at, author_kind }
            })
            .collect();

        let open_blockers = raw
            .blocked_by
            .nodes
            .into_iter()
            .filter(|b| b.state.eq_ignore_ascii_case("OPEN"))
            .map(|b| b.number)
            .collect();

        Ok(GitHubIssue {
            number: raw.number,
            title: raw.title,
            body: raw.body,
            labels: raw.labels.nodes.into_iter().map(|l| l.name).collect(),
            issue_type: raw.issue_type.map(|t| IssueType::from_name(&t.name)),
            comments,
            open_blockers,
        })
    }

    /// Adds one or more labels to a GitHub issue or pull request.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] or [`Error::GitHub`] if the request fails.
    pub fn add_labels(&self, repo: &RepoId, number: u64, labels: &[&str]) -> Result<()> {
        if labels.is_empty() {
            return Ok(());
        }
        let path = format!("/repos/{}/{}/issues/{number}/labels", repo.owner, repo.name);
        let payload = serde_json::json!({ "labels": labels });
        let _: serde_json::Value = self.rest_json("POST", &path, Some(&payload))?;
        Ok(())
    }

    /// Removes a label from a GitHub issue or pull request, ignoring 404 if already absent.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] or [`Error::GitHub`] on non-404 failures.
    pub fn remove_label(&self, repo: &RepoId, number: u64, label: &str) -> Result<()> {
        let encoded = encode_path_segment(label);
        let path = format!("/repos/{}/{}/issues/{number}/labels/{encoded}", repo.owner, repo.name);
        let url = format!("{}{path}", self.rest_base_url);
        let mut response = self.apply_headers(self.agent.delete(&url)).call()?;
        let status = response.status().as_u16();
        if status == 404 || (200..300).contains(&status) {
            return Ok(());
        }
        let body = response.body_mut().read_to_string().unwrap_or_else(|_| String::new());
        Err(Error::GitHub(format!("DELETE {path} failed with HTTP {status}: {body}")))
    }

    /// Creates or updates a single feedback comment identified by `marker` on an issue.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] or [`Error::GitHub`] if listing or writing the comment fails.
    pub fn upsert_feedback_comment(&self, repo: &RepoId, number: u64, marker: &str, body: &str) -> Result<()> {
        let list_path = format!("/repos/{}/{}/issues/{number}/comments?per_page=100", repo.owner, repo.name);
        let existing: Vec<RestIssueComment> = self.rest_json("GET", &list_path, Option::<&()>::None)?;
        let found_id = existing.into_iter().rev().find(|c| c.body.contains(marker)).map(|c| c.id);
        let payload = serde_json::json!({ "body": body });

        if let Some(comment_id) = found_id {
            let patch_path = format!("/repos/{}/{}/issues/comments/{comment_id}", repo.owner, repo.name);
            let _: serde_json::Value = self.rest_json("PATCH", &patch_path, Some(&payload))?;
        } else {
            let post_path = format!("/repos/{}/{}/issues/{number}/comments", repo.owner, repo.name);
            let _: serde_json::Value = self.rest_json("POST", &post_path, Some(&payload))?;
        }
        Ok(())
    }

    /// Lists all labels defined on `repo`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] or [`Error::GitHub`] on failure.
    pub fn list_labels(&self, repo: &RepoId) -> Result<Vec<RemoteLabel>> {
        let path = format!("/repos/{}/{}/labels?per_page=100", repo.owner, repo.name);
        self.rest_json("GET", &path, Option::<&()>::None)
    }

    /// Creates a repository label.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] or [`Error::GitHub`] on failure.
    pub fn create_label(&self, repo: &RepoId, spec: LabelSpec) -> Result<()> {
        let path = format!("/repos/{}/{}/labels", repo.owner, repo.name);
        let payload = serde_json::json!({
            "name": spec.name,
            "color": spec.color,
            "description": spec.description,
        });
        let _: serde_json::Value = self.rest_json("POST", &path, Some(&payload))?;
        Ok(())
    }

    /// Updates an existing repository label's color and description.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] or [`Error::GitHub`] on failure.
    pub fn update_label(&self, repo: &RepoId, spec: LabelSpec) -> Result<()> {
        let encoded = encode_path_segment(spec.name);
        let path = format!("/repos/{}/{}/labels/{encoded}", repo.owner, repo.name);
        let payload = serde_json::json!({
            "new_name": spec.name,
            "color": spec.color,
            "description": spec.description,
        });
        let _: serde_json::Value = self.rest_json("PATCH", &path, Some(&payload))?;
        Ok(())
    }

    /// Fetches a pull request by number.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] or [`Error::GitHub`] on failure.
    pub fn get_pull_request(&self, repo: &RepoId, number: u64) -> Result<GitHubPullRequest> {
        let path = format!("/repos/{}/{}/pulls/{number}", repo.owner, repo.name);
        let raw: RestPullRequest = self.rest_json("GET", &path, Option::<&()>::None)?;
        Ok(GitHubPullRequest {
            node_id: raw.node_id,
            number: raw.number,
            title: raw.title,
            body: raw.body.unwrap_or_default(),
            head_sha: raw.head.sha,
            head_ref: raw.head.ref_name,
            base_ref: raw.base.ref_name,
            base_sha: raw.base.sha,
            author: raw.user.login,
            labels: raw.labels.into_iter().map(|l| l.name).collect(),
            additions: raw.additions,
            deletions: raw.deletions,
        })
    }

    /// Finds the open pull request whose current head SHA matches `sha`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] or [`Error::GitHub`] on failure.
    pub fn find_open_pr_for_commit(&self, repo: &RepoId, sha: &str) -> Result<Option<u64>> {
        let commit_path = format!("/repos/{}/{}/commits/{sha}/pulls", repo.owner, repo.name);
        let associated: Result<Vec<RestPrSummary>> = self.rest_json("GET", &commit_path, Option::<&()>::None);
        if let Ok(prs) = associated
            && let Some(found) = prs.into_iter().find(|pr| pr.state == "open" && pr.head.sha == sha)
        {
            return Ok(Some(found.number));
        }

        let open_path = format!("/repos/{}/{}/pulls?state=open&per_page=100", repo.owner, repo.name);
        let open_prs: Vec<RestPrSummary> = self.rest_json("GET", &open_path, Option::<&()>::None)?;
        Ok(open_prs.into_iter().find(|pr| pr.head.sha == sha).map(|pr| pr.number))
    }

    /// Lists reviews submitted on pull request `number`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] or [`Error::GitHub`] on failure.
    pub fn list_pr_reviews(&self, repo: &RepoId, number: u64) -> Result<Vec<PrReview>> {
        let path = format!("/repos/{}/{}/pulls/{number}/reviews?per_page=100", repo.owner, repo.name);
        let raw: Vec<RestPrReview> = self.rest_json("GET", &path, Option::<&()>::None)?;
        Ok(raw.into_iter().map(|r| PrReview { author: r.user.login, state: r.state, commit_id: r.commit_id }).collect())
    }

    /// Lists issue/PR timeline events (used to verify post-push label application timestamps).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] or [`Error::GitHub`] on failure.
    pub fn list_issue_events(&self, repo: &RepoId, number: u64) -> Result<Vec<IssueEvent>> {
        let path = format!("/repos/{}/{}/issues/{number}/events?per_page=100", repo.owner, repo.name);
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

    /// Fetches the latest `CI` workflow run for `sha` on `pull_request` events.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] or [`Error::GitHub`] on failure.
    pub fn latest_ci_run(&self, repo: &RepoId, sha: &str) -> Result<Option<CiRun>> {
        let path =
            format!("/repos/{}/{}/actions/runs?head_sha={sha}&event=pull_request&per_page=50", repo.owner, repo.name);
        let raw: RestWorkflowRuns = self.rest_json("GET", &path, Option::<&()>::None)?;
        Ok(raw
            .workflow_runs
            .into_iter()
            .find(|run| run.name == "CI")
            .map(|run| CiRun { conclusion: run.conclusion, created_at: run.created_at }))
    }

    /// Publishes a completed check run on a commit SHA.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] or [`Error::GitHub`] on failure.
    pub fn create_check_run(&self, repo: &RepoId, request: &CheckRunRequest) -> Result<()> {
        let path = format!("/repos/{}/{}/check-runs", repo.owner, repo.name);
        let _: serde_json::Value = self.rest_json("POST", &path, Some(request))?;
        Ok(())
    }

    /// Enables GitHub auto-merge on a pull request node ID using `mode`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] or [`Error::GitHub`] on failure.
    pub fn enable_auto_merge(&self, pr_node_id: &str, mode: AutoMergeMode) -> Result<()> {
        let Some(method) = mode.graphql_method() else {
            return Ok(());
        };
        let query = r"
            mutation($id: ID!, $method: PullRequestMergeMethod!) {
              enablePullRequestAutoMerge(input: {pullRequestId: $id, mergeMethod: $method}) {
                pullRequest { number }
              }
            }
        ";
        let variables = serde_json::json!({ "id": pr_node_id, "method": method });
        let _: serde_json::Value = self.graphql(query, &variables)?;
        Ok(())
    }

    fn apply_headers<B>(&self, builder: ureq::RequestBuilder<B>) -> ureq::RequestBuilder<B> {
        builder
            .header("Authorization", &format!("Bearer {}", self.token))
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
        let mut response = match (method, body) {
            ("GET", None) => self.apply_headers(self.agent.get(&url)).call()?,
            ("POST", Some(payload)) => self
                .apply_headers(self.agent.post(&url))
                .header("Content-Type", "application/json")
                .send_json(payload)?,
            ("PATCH", Some(payload)) => self
                .apply_headers(self.agent.patch(&url))
                .header("Content-Type", "application/json")
                .send_json(payload)?,
            _ => {
                return Err(Error::GitHub(format!("unsupported REST call {method} {path}")));
            }
        };

        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let err_body = response.body_mut().read_to_string().unwrap_or_else(|_| String::new());
            return Err(Error::GitHub(format!("{method} {path} failed with HTTP {status}: {err_body}")));
        }

        response
            .body_mut()
            .read_json::<Resp>()
            .map_err(|err| Error::GitHub(format!("{method} {path} returned invalid JSON: {err}")))
    }

    fn graphql<Resp: for<'de> Deserialize<'de>>(&self, query: &str, variables: &serde_json::Value) -> Result<Resp> {
        let payload = serde_json::json!({ "query": query, "variables": variables });
        let mut response = self
            .apply_headers(self.agent.post(&self.graphql_url))
            .header("Content-Type", "application/json")
            .send_json(&payload)?;

        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let err_body = response.body_mut().read_to_string().unwrap_or_else(|_| String::new());
            return Err(Error::GitHub(format!("GraphQL request failed with HTTP {status}: {err_body}")));
        }

        let envelope: GraphQlEnvelope<Resp> = response
            .body_mut()
            .read_json()
            .map_err(|err| Error::GitHub(format!("invalid GraphQL JSON response: {err}")))?;

        if let Some(errors) = envelope.errors
            && !errors.is_empty()
        {
            let joined: Vec<String> = errors.into_iter().map(|e| e.message).collect();
            return Err(Error::GitHub(format!("GraphQL errors: {}", joined.join("; "))));
        }

        envelope.data.ok_or_else(|| Error::GitHub("GraphQL response had no `data` field".to_owned()))
    }
}

fn encode_path_segment(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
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

#[derive(Debug, Deserialize)]
struct NamedNode {
    name: String,
}

#[derive(Debug, Deserialize)]
struct BlockerNode {
    number: u64,
    state: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphQlComment {
    body: String,
    created_at: String,
    author: Option<GraphQlActor>,
}

#[derive(Debug, Deserialize)]
struct GraphQlActor {
    #[serde(rename = "__typename")]
    typename: Option<String>,
    login: String,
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
    additions: usize,
    deletions: usize,
}

#[derive(Debug, Deserialize)]
struct RestPrSummary {
    number: u64,
    state: String,
    head: RestHeadSha,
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
struct RestWorkflowRuns {
    workflow_runs: Vec<RestWorkflowRun>,
}

#[derive(Debug, Deserialize)]
struct RestWorkflowRun {
    name: String,
    conclusion: Option<String>,
    created_at: String,
}

#[cfg(test)]
mod tests {
    use super::{RepoId, encode_path_segment};

    #[test]
    fn repo_id_parses_valid_slug_and_rejects_malformed_ones() {
        let parsed = RepoId::parse("xarillian/egregore").expect("valid slug");
        assert_eq!(parsed.owner, "xarillian");
        assert_eq!(parsed.name, "egregore");
        assert_eq!(parsed.to_string(), "xarillian/egregore");

        assert!(RepoId::parse("xarillian").is_err());
        assert!(RepoId::parse("/egregore").is_err());
        assert!(RepoId::parse("xarillian/").is_err());
        assert!(RepoId::parse("a/b/c").is_err());
        assert!(RepoId::parse("a/b c").is_err());
    }

    #[test]
    fn encodes_colon_and_spaces_for_label_urls() {
        assert_eq!(encode_path_segment("egregore:triage"), "egregore%3Atriage");
        assert_eq!(encode_path_segment("area: parity"), "area%3A%20parity");
    }
}
