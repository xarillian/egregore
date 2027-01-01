//! GitLab REST adapter implementing [`egregore_factory_rules::ports::CodeForge`] and [`egregore_factory_rules::ports::IssueTracker`].

mod forge;
mod queue;
mod relations;
mod tracker;
mod types;

#[cfg(test)]
mod tests;

use types::*;

use std::fmt;
use std::sync::OnceLock;

use serde::Serialize;
use serde::de::DeserializeOwned;

use egregore_factory_rules::config::ForgeConfig;
use egregore_factory_rules::daemon::Stage;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::labels::EgregoreLabel;
use egregore_factory_rules::labels::LabelNames;
use egregore_factory_rules::queue::QueueFilter;

use egregore_factory_rules::ports::{
    CiFailure, CodeForge as _, CommentKind, ForgeComment, HeadCi, HeadGuarded, IssueId, RepoId, RunOutcome,
    StatusSource, StatusVerdict,
};
use egregore_factory_rules::triage::review_rules::REVIEW_TRIAGE;

use crate::http::TransportResult as _;

const RULESETS_UNSUPPORTED: &str = "GitLab has no branch rulesets that require a commit status";
/// GitLab's Developer role, the lowest that may push to a repository.
const DEVELOPER_ACCESS: u64 = 30;

/// Blocking GitLab v4 REST client serving both as a [`egregore_factory_rules::ports::CodeForge`] and an [`egregore_factory_rules::ports::IssueTracker`].
pub struct GitLabAdapter {
    repo: RepoId,
    api_base_url: String,
    token: String,
    agent: ureq::Agent,
    queue: QueueFilter,
    maintainer: String,
    labels: LabelNames,
    /// The label of issues that are not ready.
    backlog: String,
    own_username: OnceLock<String>,
}

impl fmt::Debug for GitLabAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitLabAdapter")
            .field("repo", &self.repo)
            .field("api_base_url", &self.api_base_url)
            .field("token", &"[REDACTED]")
            .field("queue", &self.queue)
            .field("maintainer", &self.maintainer)
            .finish()
    }
}

impl GitLabAdapter {
    /// Creates an adapter targeting GitLab `host` (or `gitlab.com` when `None`) for `repo`.
    #[must_use]
    pub fn new(repo: RepoId, host: Option<&str>, token: impl Into<String>) -> Self {
        let cfg =
            ForgeConfig { kind: egregore_factory_rules::config::ForgeKind::GitLab, host: host.map(str::to_owned) };
        Self::with_api_base(repo, cfg.effective_gitlab_api_base(), token)
    }

    /// Creates an adapter targeting a custom GitLab `/api/v4` base URL (for integration tests).
    #[must_use]
    pub fn with_api_base(repo: RepoId, api_base_url: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            maintainer: repo.owner.clone(),
            repo,
            api_base_url: api_base_url.into().trim_end_matches('/').to_owned(),
            token: token.into(),
            agent: crate::http::agent(),
            queue: QueueFilter::default(),
            labels: LabelNames::default(),
            backlog: EgregoreLabel::UnderSpecified.name().to_owned(),
            own_username: OnceLock::new(),
        }
    }

    /// Lists unclaimed issues only when they pass `queue`, resolving `@maintainer` to the `maintainer` username.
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

    /// Marks issues that are not ready with the label `backlog`.
    #[must_use]
    pub fn with_backlog(mut self, backlog: impl Into<String>) -> Self {
        self.backlog = backlog.into();
        self
    }

    /// Returns the name of `label` in this project, whose maintainer may name another label as the backlog.
    fn label_name(&self, label: EgregoreLabel) -> &str {
        if label == EgregoreLabel::UnderSpecified { &self.backlog } else { label.name() }
    }

    /// Returns the latest open stage that `labels` hold.
    fn stage_in(&self, labels: &[String]) -> Option<Stage> {
        let holds = |stage: &Stage| {
            let name = stage.label().map(|label| self.label_name(label));
            labels.iter().any(|label| Some(label.as_str()) == name)
        };
        Stage::OPEN.into_iter().filter(holds).max()
    }

    /// Returns the queries that list the open issues at `stage`: claimed issues skip the queue filter.
    fn listing_queries(&self, stage: Stage, label: EgregoreLabel) -> Vec<String> {
        if stage.is_claimed() {
            vec![label_query(label.name())]
        } else {
            self.passing_queries(Some(self.label_name(label)))
        }
    }

    fn passing_queries(&self, stage_label: Option<&str>) -> Vec<String> {
        queue::passing_queries(&self.queue, Some(&self.maintainer), stage_label, &self.labels)
    }

    fn encoded_project(&self) -> String {
        crate::http::encode_path_segment(&self.repo.to_string())
    }

    fn require_gitlab_iid(id: &IssueId) -> Result<u64> {
        match id {
            IssueId::GitLab(n) => Ok(*n),
            IssueId::GitHub(n) => {
                Err(Error::Tracker(format!("GitLab tracker expected a GitLab issue IID, got GitHub issue `#{n}`")))
            }
            IssueId::Linear(ident) => Err(Error::Tracker(format!(
                "GitLab tracker expected a numeric issue IID, got Linear identifier `{ident}`"
            ))),
            IssueId::Forgejo(n) => {
                Err(Error::Tracker(format!("GitLab tracker expected a GitLab issue IID, got Forgejo issue `#{n}`")))
            }
        }
    }

    fn update_issue_labels(&self, iid: u64, add: &[&str], remove: &[&str]) -> Result<()> {
        if add.is_empty() && remove.is_empty() {
            return Ok(());
        }
        let mut payload = serde_json::Map::new();
        if !add.is_empty() {
            payload.insert("add_labels".to_owned(), serde_json::Value::String(add.join(",")));
        }
        if !remove.is_empty() {
            payload.insert("remove_labels".to_owned(), serde_json::Value::String(remove.join(",")));
        }
        self.update_issue(iid, &serde_json::Value::Object(payload))
    }

    fn update_issue(&self, iid: u64, payload: &serde_json::Value) -> Result<()> {
        let path = format!("/projects/{}/issues/{iid}", self.encoded_project());
        let _: serde_json::Value = self.rest_put(&path, Some(payload))?;
        Ok(())
    }

    fn issues_labelled<T: DeserializeOwned>(&self, state: &str, label: &str) -> Result<Vec<T>> {
        self.issues_matching(state, &label_query(label))
    }

    /// Lists every page of issues in `state` that match `query`, a query string without `state` or paging.
    fn issues_matching<T: DeserializeOwned>(&self, state: &str, query: &str) -> Result<Vec<T>> {
        let project = self.encoded_project();
        self.rest_pages(&format!("/projects/{project}/issues?state={state}&{query}"))
    }

    /// Returns the path that lists the open issues matching `query`, or every open one, without paging.
    fn open_issues_path(&self, query: Option<&str>) -> String {
        let narrowing = query.map(|query| format!("&{query}")).unwrap_or_default();
        format!("/projects/{}/issues?state=opened{narrowing}", self.encoded_project())
    }

    /// Returns the note of egregore's own account that holds the triage feedback on issue `iid`.
    fn feedback_note(&self, iid: u64) -> Result<Option<GitLabNote>> {
        let notes_path = format!("/projects/{}/issues/{iid}/notes?per_page=100", self.encoded_project());
        let mut marked: Vec<GitLabNote> = self.rest_get(&notes_path)?;
        marked.retain(|note| note.body.contains(crate::feedback::MARKER));
        if marked.is_empty() {
            return Ok(None);
        }
        let own_username = self.own_username()?;
        Ok(marked.into_iter().rev().find(|note| note.author.username == own_username))
    }

    fn own_username(&self) -> Result<&str> {
        if let Some(username) = self.own_username.get() {
            return Ok(username);
        }
        let username = self.authenticated_actor()?.login;
        Ok(self.own_username.get_or_init(|| username))
    }

    fn upsert_feedback_note(&self, iid: u64, body: &str) -> Result<()> {
        let Some(note) = self.feedback_note(iid)? else {
            return self.post_note(iid, body);
        };
        let patch_path = format!("/projects/{}/issues/{iid}/notes/{}", self.encoded_project(), note.id);
        let _: serde_json::Value = self.rest_put(&patch_path, Some(&serde_json::json!({ "body": body })))?;
        Ok(())
    }

    fn post_note(&self, iid: u64, body: &str) -> Result<()> {
        let path = format!("/projects/{}/issues/{iid}/notes", self.encoded_project());
        let _: serde_json::Value = self.rest_post(&path, &serde_json::json!({ "body": body }))?;
        Ok(())
    }

    fn issue_label_events(&self, iid: u64) -> Result<Vec<GitLabLabelEvent>> {
        let path = format!("/projects/{}/issues/{iid}/resource_label_events?per_page=100", self.encoded_project());
        self.rest_get(&path)
    }

    fn list_open_blockers(&self, iid: u64) -> Result<Vec<String>> {
        Ok(self
            .issue_links(&self.repo.to_string(), iid)?
            .into_iter()
            .filter(|link| link.link_type == "is_blocked_by" && link.state.eq_ignore_ascii_case("opened"))
            .map(|link| format!("#{}", link.iid))
            .collect())
    }

    /// Lists the issues linked to issue `iid` of `project` (its `group/name` path), or none when GitLab refuses or does
    /// not know the issue, as on a tier without linked issues.
    fn issue_links(&self, project: &str, iid: u64) -> Result<Vec<GitLabIssueLink>> {
        let path = format!("/projects/{}/issues/{iid}/links", crate::http::encode_path_segment(project));
        let url = format!("{}{path}", self.api_base_url);
        let mut response = self.apply_headers(self.agent.get(&url)).call().transport()?;
        let status = response.status().as_u16();
        if status == 403 || status == 404 {
            return Ok(Vec::new());
        }
        if !(200..300).contains(&status) {
            let text = crate::http::error_body(&mut response);
            return Err(Error::Tracker(format!("GET {path} failed with HTTP {status}: {text}")));
        }
        response.body_mut().read_json().map_err(|err| Error::Tracker(format!("invalid JSON on GET {path}: {err}")))
    }

    fn apply_headers<B>(&self, builder: ureq::RequestBuilder<B>) -> ureq::RequestBuilder<B> {
        builder
            .header("PRIVATE-TOKEN", &self.token)
            .header("Accept", "application/json")
            .header("User-Agent", "egregore")
    }

    /// Lists merge requests whose source is `branch`, newest first.
    fn merge_requests_for_branch<T: DeserializeOwned>(&self, branch: &str) -> Result<Vec<T>> {
        let project = self.encoded_project();
        let enc_branch = crate::http::encode_path_segment(branch);
        self.rest_get(&format!("/projects/{project}/merge_requests?source_branch={enc_branch}&state=all&per_page=20"))
    }

    fn rest_get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let url = format!("{}{path}", self.api_base_url);
        let response = self.apply_headers(self.agent.get(&url)).call().transport()?;
        crate::http::read_json_response("GET", path, response)
    }

    fn rest_post<T: DeserializeOwned, B: Serialize>(&self, path: &str, body: &B) -> Result<T> {
        let url = format!("{}{path}", self.api_base_url);
        let response = self.apply_headers(self.agent.post(&url)).send_json(body).transport()?;
        crate::http::read_json_response("POST", path, response)
    }

    fn put_head_guarded(
        &self,
        path: &str,
        payload: &serde_json::Value,
        moved_status: Option<u16>,
    ) -> Result<HeadGuarded> {
        let url = format!("{}{path}", self.api_base_url);
        let response = self.apply_headers(self.agent.put(&url)).send_json(payload).transport()?;
        crate::http::read_head_guarded("PUT", path, response, moved_status)
    }

    fn rest_put<T: DeserializeOwned, B: Serialize>(&self, path: &str, body: Option<&B>) -> Result<T> {
        let url = format!("{}{path}", self.api_base_url);
        let req = self.apply_headers(self.agent.put(&url));
        let response = match body {
            Some(payload) => req.send_json(payload),
            None => req.send_empty(),
        }
        .transport()?;
        crate::http::read_json_response("PUT", path, response)
    }
}

impl GitLabAdapter {
    fn head_ci(&self, sha: &str) -> Result<HeadCi> {
        let project = self.encoded_project();
        let path = format!("/projects/{project}/pipelines?sha={sha}&per_page=20");
        let pipelines: Vec<GitLabPipeline> = self.rest_get(&path)?;
        let mut newest_first = pipelines.into_iter();
        let mut has_newer_run = false;
        // Pass over an active pipeline older than the ended one: a pending `Lints` status keeps its pipeline active after
        // the maintainer's approval starts a new one.
        let latest = newest_first.find(|pipeline| {
            has_newer_run |= pipeline.is_active();
            pipeline.has_ended()
        });
        let Some(latest) = latest else {
            return Ok(HeadCi::Unfinished);
        };
        let jobs = if latest.outcome().is_some() { self.pipeline_jobs(sha, latest.id)? } else { Vec::new() };
        if latest.outcome_without_hold(&jobs) != Some(RunOutcome::Passed) {
            let failed_at_epoch_secs = latest.finished_at_epoch_secs()?;
            return Ok(HeadCi::Failed(CiFailure {
                workflow_name: "CI".to_owned(),
                run_url: latest.web_url,
                run_id: None,
                failed_at_epoch_secs,
                has_newer_run,
            }));
        }
        if has_newer_run {
            return Ok(HeadCi::Unfinished);
        }
        // GitLab passes a pipeline whose cancelled job has `allow_failure`.
        if jobs.iter().any(|job| job.status == "canceled") {
            return Ok(HeadCi::Other("cancelled".to_owned()));
        }
        Ok(HeadCi::Passed)
    }

    /// Returns whether `pipeline` on commit `sha` passed or failed, and `None` when it ended another way or still runs.
    /// A pipeline that only a `Review triage` hold failed counts as passed.
    fn pipeline_outcome(&self, sha: &str, pipeline: &GitLabPipeline) -> Result<Option<RunOutcome>> {
        let failed = pipeline.outcome() == Some(RunOutcome::Failed);
        let jobs = if failed { self.pipeline_jobs(sha, pipeline.id)? } else { Vec::new() };
        Ok(pipeline.outcome_without_hold(&jobs))
    }

    /// Lists the newest attempt of each job of pipeline `id` on commit `sha`, and the statuses posted on the pipeline.
    fn pipeline_jobs(&self, sha: &str, id: u64) -> Result<Vec<GitLabCommitStatus>> {
        self.rest_pages(&format!(
            "/projects/{}/repository/commits/{sha}/statuses?pipeline_id={id}",
            self.encoded_project()
        ))
    }

    fn review_triage_verdict(&self, sha: &str) -> Result<Option<StatusVerdict>> {
        Ok(self.latest_status(sha, REVIEW_TRIAGE)?.map(|status| StatusVerdict {
            state: status.status,
            description: status.description.unwrap_or_default(),
            source: StatusSource::Forge(None),
        }))
    }

    /// Returns the most recent status named `context` on commit `sha`, if any.
    fn latest_status(&self, sha: &str, context: &str) -> Result<Option<GitLabCommitStatus>> {
        let path = format!(
            "/projects/{}/repository/commits/{sha}/statuses?name={}",
            self.encoded_project(),
            crate::http::encode_path_segment(context)
        );
        // GitLab sorts statuses oldest first, so the last match is the latest.
        let statuses: Vec<GitLabCommitStatus> = self.rest_get(&path)?;
        Ok(statuses.into_iter().rfind(|status| status.name == context))
    }

    /// Returns whether a resolvable thread on merge request `iid` is unresolved.
    fn reads_unresolved_threads(&self, iid: u64) -> Result<bool> {
        let path = format!("/projects/{}/merge_requests/{iid}/discussions", self.encoded_project());
        let threads: Vec<GitLabThread> = self.rest_pages(&path)?;
        Ok(threads.iter().flat_map(|thread| &thread.notes).any(|note| note.resolvable && note.resolved != Some(true)))
    }

    /// Lists the notes created at or after `since` on `noteable`, each paired with its author's user ID. System notes,
    /// which GitLab writes for events such as a label change, are left out.
    fn discussion_notes(&self, since: u64, noteable: Noteable) -> Result<Vec<(u64, ForgeComment)>> {
        let project = self.encoded_project();
        let discussions: Vec<GitLabDiscussion> =
            self.rest_pages(&format!("/projects/{project}/{}/discussions", noteable.path()))?;
        let web_page = format!("{}/{}/-/{}", self.web_base_url(), self.repo, noteable.path());
        let mut notes = Vec::new();
        for discussion in discussions {
            let thread_kind = discussion.kind();
            for note in discussion.notes.into_iter().filter(|note| !note.system) {
                let created_at_epoch_secs =
                    crate::http::forge_epoch_secs(&format_args!("note {} on {web_page}", note.id), &note.created_at)?;
                if created_at_epoch_secs < since {
                    continue;
                }
                let kind = if note.kind.as_deref() == Some("DiffNote") { CommentKind::Inline } else { thread_kind };
                let comment = ForgeComment {
                    id: note.id,
                    kind,
                    target: noteable.target(),
                    author: note.author.username,
                    author_can_write: false,
                    body: note.body,
                    url: format!("{web_page}#note_{}", note.id),
                    created_at_epoch_secs,
                    location: note.position.and_then(GitLabPosition::into_location),
                };
                notes.push((note.author.id, comment));
            }
        }
        Ok(notes)
    }

    /// Returns whether user `user_id` is a member of the project, directly or through a group, at Developer or higher.
    fn can_write(&self, user_id: u64) -> Result<bool> {
        let path = format!("/projects/{}/members/all/{user_id}", self.encoded_project());
        let url = format!("{}{path}", self.api_base_url);
        let response = self.apply_headers(self.agent.get(&url)).call().transport()?;
        if response.status().as_u16() == 404 {
            return Ok(false);
        }
        let member: GitLabMember = crate::http::read_json_response("GET", &path, response)?;
        Ok(member.access_level >= DEVELOPER_ACCESS)
    }

    /// Reads every page of a REST list.
    fn rest_pages<T: DeserializeOwned>(&self, path: &str) -> Result<Vec<T>> {
        crate::http::read_all_pages(path, "per_page", crate::http::PAGE_SIZE, |paged| self.rest_get(paged))
    }

    /// Returns the web address GitLab serves its pages from: the API base without `/api/v4`.
    fn web_base_url(&self) -> &str {
        self.api_base_url.strip_suffix("/api/v4").unwrap_or(&self.api_base_url)
    }
}
