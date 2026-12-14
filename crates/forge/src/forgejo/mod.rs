//! Forgejo `/api/v1` adapter implementing [`egregore_domain::ports::CodeForge`] and, through its stage store, an
//! [`egregore_domain::ports::IssueTracker`].

mod forge;
mod staged;
mod tracker;
mod types;

#[cfg(test)]
mod tests;

use types::*;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;

use egregore_domain::error::{Error, Result};
use egregore_domain::labels::LabelNames;
use egregore_domain::pickup::PickupFilter;
use egregore_domain::ports::{IssueId, RepoId, StatusVerdict};
use egregore_domain::triage::review_rules::REVIEW_TRIAGE;

pub use staged::StagedForgejoTracker;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
pub(super) const FEEDBACK_MARKER: &str = "<!-- egregore:triage-feedback -->";
/// Paths Forgejo reads workflows from, in the order it prefers them.
const WORKFLOW_DIRECTORIES: [&str; 3] = [".forgejo/workflows", ".gitea/workflows", ".github/workflows"];
/// The workflow `egregore sync` writes, which is triage rather than the project's own CI.
const TRIAGE_WORKFLOW: &str = "egregore.yml";
/// Forgejo caps a page at fifty items by default.
const PAGE_SIZE: u32 = 50;
/// Blocking Forgejo REST client serving as a [`egregore_domain::ports::CodeForge`] and, wrapped with a
/// [`egregore_domain::ports::StageStore`], an [`egregore_domain::ports::IssueTracker`].
pub struct ForgejoAdapter {
    repo: RepoId,
    api_base_url: String,
    web_base_url: String,
    token: String,
    agent: ureq::Agent,
    pickup: PickupFilter,
    maintainer: String,
    label_ids: Mutex<BTreeMap<String, u64>>,
    labels: LabelNames,
    user: Mutex<Option<String>>,
    has_ci: Mutex<Option<bool>>,
}

impl fmt::Debug for ForgejoAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ForgejoAdapter")
            .field("repo", &self.repo)
            .field("api_base_url", &self.api_base_url)
            .field("token", &"[REDACTED]")
            .field("pickup", &self.pickup)
            .field("maintainer", &self.maintainer)
            .finish()
    }
}

impl ForgejoAdapter {
    /// Creates an adapter targeting the Forgejo API at `api_base_url` for `repo`.
    #[must_use]
    pub fn new(repo: RepoId, api_base_url: impl Into<String>, token: impl Into<String>) -> Self {
        let api_base_url = api_base_url.into().trim_end_matches('/').to_owned();
        let web_base_url = api_base_url.strip_suffix("/api/v1").unwrap_or(&api_base_url).to_owned();
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(REQUEST_TIMEOUT))
            .build()
            .into();
        Self {
            maintainer: repo.owner.clone(),
            repo,
            api_base_url,
            web_base_url,
            token: token.into(),
            agent,
            pickup: PickupFilter::default(),
            label_ids: Mutex::new(BTreeMap::new()),
            labels: LabelNames::default(),
            user: Mutex::new(None),
            has_ci: Mutex::new(None),
        }
    }

    /// Uses the project's own names for the priority and duplicate labels.
    #[must_use]
    pub fn with_labels(mut self, labels: LabelNames) -> Self {
        self.labels = labels;
        self
    }

    /// Lists unclaimed issues only when they pass `pickup`, resolving `@maintainer` to the `maintainer` login.
    #[must_use]
    pub fn with_pickup(mut self, pickup: PickupFilter, maintainer: impl Into<String>) -> Self {
        self.pickup = pickup;
        self.maintainer = maintainer.into();
        self
    }

    /// Sets the maintainer whose review a new pull request requests.
    #[must_use]
    pub fn with_maintainer(mut self, maintainer: impl Into<String>) -> Self {
        self.maintainer = maintainer.into();
        self
    }

    fn require_number(id: &IssueId) -> Result<u64> {
        match id {
            IssueId::Forgejo(number) => Ok(*number),
            IssueId::GitHub(number) | IssueId::GitLab(number) => Err(Error::Tracker(format!(
                "Forgejo tracker expected a Forgejo issue number, got a numeric issue `#{number}`"
            ))),
            IssueId::Linear(ident) => Err(Error::Tracker(format!(
                "Forgejo tracker expected a numeric issue number, got Linear identifier `{ident}`"
            ))),
        }
    }

    fn encoded_repo(&self) -> String {
        format!(
            "/repos/{}/{}",
            crate::http::encode_path_segment(&self.repo.owner),
            crate::http::encode_path_segment(&self.repo.name)
        )
    }

    fn web_page(&self, kind: &str, number: u64) -> String {
        format!("{}/{}/{}/{kind}/{number}", self.web_base_url, self.repo.owner, self.repo.name)
    }

    fn apply_headers<B>(&self, builder: ureq::RequestBuilder<B>) -> ureq::RequestBuilder<B> {
        builder
            .header("Authorization", format!("token {}", self.token))
            .header("Accept", "application/json")
            .header("User-Agent", "egregore")
    }

    fn rest_get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let url = format!("{}{path}", self.api_base_url);
        let response = self.apply_headers(self.agent.get(&url)).call().map_err(|err| Error::Http(err.to_string()))?;
        read_json_response("GET", path, response)
    }

    fn rest_get_optional<T: DeserializeOwned>(&self, path: &str) -> Result<Option<T>> {
        let url = format!("{}{path}", self.api_base_url);
        let response = self.apply_headers(self.agent.get(&url)).call().map_err(|err| Error::Http(err.to_string()))?;
        let status = response.status().as_u16();
        if status == 404 {
            return Ok(None);
        }
        read_json_response("GET", path, response).map(Some)
    }

    fn rest_post<T: DeserializeOwned, B: Serialize>(&self, path: &str, body: &B) -> Result<T> {
        let url = format!("{}{path}", self.api_base_url);
        let response =
            self.apply_headers(self.agent.post(&url)).send_json(body).map_err(|err| Error::Http(err.to_string()))?;
        read_json_response("POST", path, response)
    }

    fn rest_patch<T: DeserializeOwned, B: Serialize>(&self, path: &str, body: &B) -> Result<T> {
        let url = format!("{}{path}", self.api_base_url);
        let response =
            self.apply_headers(self.agent.patch(&url)).send_json(body).map_err(|err| Error::Http(err.to_string()))?;
        read_json_response("PATCH", path, response)
    }

    /// Reads every page of a REST list, each page asking for [`PAGE_SIZE`] items.
    fn rest_pages<T: DeserializeOwned>(&self, path: &str) -> Result<Vec<T>> {
        let separator = if path.contains('?') { '&' } else { '?' };
        let mut all = Vec::new();
        let mut page = 1_u32;
        loop {
            let items: Vec<T> = self.rest_get(&format!("{path}{separator}limit={PAGE_SIZE}&page={page}"))?;
            let full = items.len() == usize::try_from(PAGE_SIZE).unwrap_or(usize::MAX);
            all.extend(items);
            if !full {
                return Ok(all);
            }
            page = page.saturating_add(1);
        }
    }

    /// Returns the login of the user the token belongs to.
    fn current_user(&self) -> Result<String> {
        if let Some(login) = self.lock(&self.user)?.clone() {
            return Ok(login);
        }
        let user: ForgejoUser = self.rest_get("/user")?;
        *self.lock(&self.user)? = Some(user.login.clone());
        Ok(user.login)
    }

    fn lock<'a, T>(&self, mutex: &'a Mutex<T>) -> Result<std::sync::MutexGuard<'a, T>> {
        mutex.lock().map_err(|err| Error::Forge(format!("Forgejo adapter cache lock failed: {err}")))
    }

    /// Resolves `names` to their label IDs, loading the repository's labels once.
    fn label_ids(&self, names: &[&str]) -> Result<Vec<u64>> {
        let mut cache = self.lock(&self.label_ids)?;
        if cache.is_empty() {
            let labels: Vec<ForgejoLabel> = self.rest_pages(&format!("{}/labels", self.encoded_repo()))?;
            for label in labels {
                cache.insert(label.name, label.id);
            }
        }
        names
            .iter()
            .map(|name| {
                cache
                    .get(*name)
                    .copied()
                    .ok_or_else(|| Error::Tracker(format!("Forgejo repository {} has no label `{name}`", self.repo)))
            })
            .collect()
    }

    fn add_labels(&self, number: u64, names: &[&str]) -> Result<()> {
        if names.is_empty() {
            return Ok(());
        }
        let ids = self.label_ids(names)?;
        let path = format!("{}/issues/{number}/labels", self.encoded_repo());
        let _: Vec<ForgejoLabel> = self.rest_post(&path, &serde_json::json!({ "labels": ids }))?;
        Ok(())
    }

    /// Replaces the issue's assignees with `login`, or clears them when `None`.
    fn assign(&self, number: u64, login: Option<&str>) -> Result<()> {
        let path = format!("{}/issues/{number}", self.encoded_repo());
        let assignees = login.map_or_else(Vec::new, |login| vec![login.to_owned()]);
        let _: ForgejoIssue = self.rest_patch(&path, &serde_json::json!({ "assignees": assignees }))?;
        Ok(())
    }

    fn set_state(&self, number: u64, state: &str) -> Result<()> {
        let path = format!("{}/issues/{number}", self.encoded_repo());
        let _: ForgejoIssue = self.rest_patch(&path, &serde_json::json!({ "state": state }))?;
        Ok(())
    }

    fn set_body(&self, number: u64, body: &str) -> Result<()> {
        let path = format!("{}/issues/{number}", self.encoded_repo());
        let _: ForgejoIssue = self.rest_patch(&path, &serde_json::json!({ "body": body }))?;
        Ok(())
    }

    fn post_comment(&self, number: u64, body: &str) -> Result<()> {
        let path = format!("{}/issues/{number}/comments", self.encoded_repo());
        let _: ForgejoComment = self.rest_post(&path, &serde_json::json!({ "body": body }))?;
        Ok(())
    }

    /// Posts `body` as a repository issue comment, or updates the last triage feedback note when one exists.
    fn upsert_feedback_note(&self, number: u64, body: &str) -> Result<()> {
        let path = format!("{}/issues/{number}/comments", self.encoded_repo());
        let comments: Vec<ForgejoComment> = self.rest_pages(&path)?;
        let existing = comments
            .into_iter()
            .rev()
            .find(|comment| comment.body.as_deref().is_some_and(|body| body.contains(FEEDBACK_MARKER)));
        let Some(comment) = existing else {
            return self.post_comment(number, body);
        };
        let path = format!("{}/issues/comments/{}", self.encoded_repo(), comment.id);
        let _: ForgejoComment = self.rest_patch(&path, &serde_json::json!({ "body": body }))?;
        Ok(())
    }

    fn raw_issue_comments(&self, number: u64) -> Result<Vec<ForgejoComment>> {
        self.rest_pages(&format!("{}/issues/{number}/comments", self.encoded_repo()))
    }

    fn issue(&self, number: u64) -> Result<ForgejoIssue> {
        self.rest_get(&format!("{}/issues/{number}", self.encoded_repo()))
    }

    /// Lists open issues, leaving out the pull requests Forgejo lists alongside them.
    fn open_issues(&self, raw: Option<&str>) -> Result<Vec<ForgejoIssue>> {
        let mut path = format!("{}/issues?state=open&type=issues", self.encoded_repo());
        if let Some(raw) = raw {
            path.push('&');
            path.push_str(raw);
        }
        Ok(self.rest_pages::<ForgejoIssue>(&path)?.into_iter().filter(|issue| issue.pull_request.is_none()).collect())
    }

    fn closed_issues(&self) -> Result<Vec<ForgejoIssue>> {
        self.rest_pages(&format!("{}/issues?state=closed&type=issues", self.encoded_repo()))
    }

    /// Returns the issues that block `number`, read from its dependencies.
    fn dependencies(&self, number: u64) -> Result<Vec<ForgejoIssue>> {
        let path = format!("{}/issues/{number}/dependencies?limit={PAGE_SIZE}", self.encoded_repo());
        self.rest_get_optional(&path).map(|found| found.unwrap_or_default())
    }

    /// Returns whether the repository carries at least one workflow other than the triage stub.
    fn has_ci_workflow(&self) -> Result<bool> {
        if let Some(known) = *self.lock(&self.has_ci)? {
            return Ok(known);
        }
        let mut present = false;
        for directory in WORKFLOW_DIRECTORIES {
            let path = format!("{}/contents/{directory}", self.encoded_repo());
            let entries: Option<Vec<ForgejoContentEntry>> = self.rest_get_optional(&path)?;
            let Some(entries) = entries else {
                continue;
            };
            if entries.iter().any(|entry| entry.name != TRIAGE_WORKFLOW) {
                present = true;
                break;
            }
        }
        *self.lock(&self.has_ci)? = Some(present);
        Ok(present)
    }

    fn can_write(&self, login: &str) -> Result<bool> {
        let path =
            format!("{}/collaborators/{}/permission", self.encoded_repo(), crate::http::encode_path_segment(login));
        let Some(permission) = self.rest_get_optional::<ForgejoCollaboratorPermission>(&path)? else {
            return Ok(false);
        };
        Ok(matches!(permission.permission.as_str(), "write" | "admin" | "owner"))
    }

    /// Returns the newest status named `context` on `sha`.
    fn latest_status(&self, sha: &str, context: &str) -> Result<Option<ForgejoCommitStatus>> {
        let path = format!("{}/commits/{sha}/status", self.encoded_repo());
        let combined: ForgejoCombinedStatus = self.rest_get(&path)?;
        Ok(combined
            .statuses
            .into_iter()
            .filter(|status| status.context_matches(context))
            .max_by_key(|status| crate::http::parse_rfc3339_epoch_secs(&status.created_at)))
    }

    /// Reads the head CI run for `sha`, if the project ran one.
    ///
    /// Forgejo's `head_sha` filter does not match a pull request run's commit, so the runs are filtered here.
    fn head_ci_run(&self, sha: &str) -> Result<Option<ForgejoActionRun>> {
        let path = format!("{}/actions/runs?event=pull_request&limit={PAGE_SIZE}", self.encoded_repo());
        Ok(self
            .rest_get_optional::<ForgejoActionRuns>(&path)?
            .unwrap_or_default()
            .workflow_runs
            .into_iter()
            .filter(|run| run.commit_sha.as_deref() == Some(sha))
            .max_by_key(|run| run.created_epoch_secs()))
    }

    fn latest_status_verdict(&self, sha: &str) -> Result<Option<StatusVerdict>> {
        Ok(self.latest_status(sha, REVIEW_TRIAGE)?.map(|status| StatusVerdict {
            state: status.status,
            description: status.description.unwrap_or_default(),
            creator: status.creator.map(|user| user.login),
        }))
    }
}

fn read_json_response<T: DeserializeOwned>(
    method: &str,
    path: &str,
    mut response: ureq::http::Response<ureq::Body>,
) -> Result<T> {
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        let body = read_body(response.body_mut())?;
        return Err(Error::Forge(format!("{method} {path} failed with HTTP {status}: {body}")));
    }
    response.body_mut().read_json().map_err(|err| Error::Forge(format!("invalid JSON on {method} {path}: {err}")))
}

fn read_body(body: &mut ureq::Body) -> Result<String> {
    body.read_to_string().map_err(|err| Error::Http(err.to_string()))
}
