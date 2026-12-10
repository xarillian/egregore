//! GitLab REST v4 adapter implementing [`CodeForge`] and [`IssueTracker`].

mod pickup;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use egregore_domain::config::{ForgeConfig, MergeMethod, TriageOnFail};
use egregore_domain::daemon::{QueuedIssue, Stage};
use egregore_domain::error::{Error, Result};
use egregore_domain::labels::{EgregoreLabel, LabelSpec, Priority};
use egregore_domain::pickup::PickupFilter;

use crate::encode_path_segment;
use egregore_domain::ports::{
    AuthenticatedActor, BranchPullRequest, BranchPullRequestState, BranchRuleset, CiFailure, CiRun, ClosedIssue,
    ClosedPullRequest, CodeForge, CodeLocation, CommentAuthorKind, CommentKind, CommentTarget, CommitStatus,
    CommitStatusRequest, CreatedPullRequest, FailedTriageRun, ForgeComment, HeadCi, HeadGuarded, IssueComment,
    IssueDraft, IssueEvent, IssueId, IssueReadinessState, IssueTracker, IssueTransition, Mergeability, OpenPullRequest,
    PrReview, PullRequest, PullRequestBranchState, PullRequestDraft, PullRequestOrigin, RemoteLabel, RepoId,
    RequiredCheck, SentBackBy, StatusVerdict, TrackerIssue, WatchedTargets,
};
use egregore_domain::spec::{Collapsible, with_spec};
use egregore_domain::triage::issue_rules::IssueType;
use egregore_domain::triage::review_rules::{CheckConclusion, REVIEW_TRIAGE};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const FEEDBACK_MARKER: &str = "<!-- egregore:triage-feedback -->";
const RULESETS_UNSUPPORTED: &str = "GitLab has no branch rulesets that require a commit status";
/// GitLab's Developer role, the lowest that may push to a repository.
const DEVELOPER_ACCESS: u64 = 30;

/// Blocking GitLab v4 REST client serving both as a [`CodeForge`] and an [`IssueTracker`].
pub struct GitLabAdapter {
    repo: RepoId,
    api_base_url: String,
    token: String,
    agent: ureq::Agent,
    pickup: PickupFilter,
    maintainer: String,
}

impl fmt::Debug for GitLabAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitLabAdapter")
            .field("repo", &self.repo)
            .field("api_base_url", &self.api_base_url)
            .field("token", &"[REDACTED]")
            .field("pickup", &self.pickup)
            .field("maintainer", &self.maintainer)
            .finish()
    }
}

impl GitLabAdapter {
    /// Creates an adapter targeting GitLab `host` (or `gitlab.com` when `None`) for `repo`.
    #[must_use]
    pub fn new(repo: RepoId, host: Option<&str>, token: impl Into<String>) -> Self {
        let cfg = ForgeConfig { kind: egregore_domain::config::ForgeKind::GitLab, host: host.map(str::to_owned) };
        Self::with_api_base(repo, cfg.effective_gitlab_api_base(), token)
    }

    /// Creates an adapter targeting a custom GitLab `/api/v4` base URL (for integration tests).
    #[must_use]
    pub fn with_api_base(repo: RepoId, api_base_url: impl Into<String>, token: impl Into<String>) -> Self {
        let config =
            ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(REQUEST_TIMEOUT)).build();
        Self {
            maintainer: repo.owner.clone(),
            repo,
            api_base_url: api_base_url.into().trim_end_matches('/').to_owned(),
            token: token.into(),
            agent: config.into(),
            pickup: PickupFilter::default(),
        }
    }

    /// Lists unclaimed issues only when they pass `pickup`, resolving `@maintainer` to the `maintainer` username.
    #[must_use]
    pub fn with_pickup(mut self, pickup: PickupFilter, maintainer: impl Into<String>) -> Self {
        self.pickup = pickup;
        self.maintainer = maintainer.into();
        self
    }

    /// Returns the queries that list the open issues at `stage`: claimed issues skip the pickup filter.
    fn listing_queries(&self, stage: Stage, label: EgregoreLabel) -> Vec<String> {
        if stage.is_claimed() {
            vec![label_query(label.name())]
        } else {
            pickup::unclaimed_queries(&self.pickup, Some(&self.maintainer), label.name())
        }
    }

    fn encoded_project(&self) -> String {
        crate::encode_path_segment(&self.repo.to_string())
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

    /// Lists issues in `state` that match `query`, a query string without `state` or paging.
    fn issues_matching<T: DeserializeOwned>(&self, state: &str, query: &str) -> Result<Vec<T>> {
        let project = self.encoded_project();
        self.rest_get(&format!("/projects/{project}/issues?state={state}&{query}&per_page=100"))
    }

    fn upsert_feedback_note(&self, iid: u64, body: &str) -> Result<()> {
        let project = self.encoded_project();
        let notes_path = format!("/projects/{project}/issues/{iid}/notes?per_page=100");
        let existing: Vec<GitLabNote> = self.rest_get(&notes_path)?;
        let found_id = existing.into_iter().rev().find(|n| n.body.contains(FEEDBACK_MARKER)).map(|n| n.id);
        let Some(note_id) = found_id else {
            return self.post_note(iid, body);
        };
        let patch_path = format!("/projects/{project}/issues/{iid}/notes/{note_id}");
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
        let project = self.encoded_project();
        let path = format!("/projects/{project}/issues/{iid}/links");
        let url = format!("{}{path}", self.api_base_url);
        let mut response =
            self.apply_headers(self.agent.get(&url)).call().map_err(|err| Error::Http(err.to_string()))?;
        let status = response.status().as_u16();
        if status == 403 || status == 404 {
            return Ok(Vec::new());
        }
        if !(200..300).contains(&status) {
            let text = response.body_mut().read_to_string().unwrap_or_else(|_| String::new());
            return Err(Error::Tracker(format!("GET {path} failed with HTTP {status}: {text}")));
        }
        let links: Vec<GitLabIssueLink> = response
            .body_mut()
            .read_json()
            .map_err(|err| Error::Tracker(format!("invalid JSON on GET {path}: {err}")))?;
        Ok(links
            .into_iter()
            .filter(|l| l.link_type == "is_blocked_by" && l.state.eq_ignore_ascii_case("opened"))
            .map(|l| format!("#{}", l.iid))
            .collect())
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
        let enc_branch = crate::encode_path_segment(branch);
        self.rest_get(&format!("/projects/{project}/merge_requests?source_branch={enc_branch}&state=all&per_page=20"))
    }

    fn rest_get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let url = format!("{}{path}", self.api_base_url);
        let response = self.apply_headers(self.agent.get(&url)).call().map_err(|err| Error::Http(err.to_string()))?;
        read_json_response("GET", path, response)
    }

    fn rest_post<T: DeserializeOwned, B: Serialize>(&self, path: &str, body: &B) -> Result<T> {
        let url = format!("{}{path}", self.api_base_url);
        let response =
            self.apply_headers(self.agent.post(&url)).send_json(body).map_err(|err| Error::Http(err.to_string()))?;
        read_json_response("POST", path, response)
    }

    fn put_request(&self, path: &str) -> ureq::RequestBuilder<ureq::typestate::WithBody> {
        self.apply_headers(self.agent.put(&format!("{}{path}", self.api_base_url)))
    }

    fn rest_put<T: DeserializeOwned, B: Serialize>(&self, path: &str, body: Option<&B>) -> Result<T> {
        let url = format!("{}{path}", self.api_base_url);
        let req = self.apply_headers(self.agent.put(&url));
        let response = match body {
            Some(payload) => req.send_json(payload),
            None => req.send_empty(),
        }
        .map_err(|err| Error::Http(err.to_string()))?;
        read_json_response("PUT", path, response)
    }
}

fn read_json_response<T: DeserializeOwned>(
    method: &str,
    path: &str,
    mut response: ureq::http::Response<ureq::Body>,
) -> Result<T> {
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        let text = response.body_mut().read_to_string().unwrap_or_else(|_| String::new());
        return Err(Error::Forge(format!("{method} {path} failed with HTTP {status}: {text}")));
    }
    response.body_mut().read_json().map_err(|err| Error::Forge(format!("invalid JSON on {method} {path}: {err}")))
}

impl IssueTracker for GitLabAdapter {
    fn get_issue(&self, id: &IssueId) -> Result<TrackerIssue> {
        let iid = Self::require_gitlab_iid(id)?;
        let project = self.encoded_project();
        let issue_path = format!("/projects/{project}/issues/{iid}");
        let raw: GitLabIssue = self.rest_get(&issue_path)?;

        let notes_path = format!("/projects/{project}/issues/{iid}/notes?per_page=100");
        let notes: Vec<GitLabNote> = self.rest_get(&notes_path)?;
        let comments = notes
            .into_iter()
            .filter(|n| !n.system)
            .map(|n| IssueComment {
                author: n.author.username,
                body: n.body,
                created_at: n.created_at,
                author_kind: if n.author.bot == Some(true) { CommentAuthorKind::Bot } else { CommentAuthorKind::Human },
            })
            .collect();

        let readiness_state = if raw.labels.iter().any(|l| l == EgregoreLabel::Triage.name()) {
            IssueReadinessState::ReadyForTriage
        } else {
            IssueReadinessState::OutsideTriageStage(format!(
                "does not carry the `{}` label",
                EgregoreLabel::Triage.name()
            ))
        };

        let issue_type = infer_issue_type(&raw.labels, raw.issue_type.as_deref());
        let open_blockers = self.list_open_blockers(iid)?;

        Ok(TrackerIssue {
            id: IssueId::GitLab(raw.iid),
            title: raw.title,
            body: raw.description,
            readiness_state,
            labels: raw.labels,
            issue_type,
            comments,
            open_blockers,
        })
    }

    fn list_open_issues(&self) -> Result<Vec<QueuedIssue>> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        let labelled = Stage::OPEN.into_iter().filter_map(|stage| Some((stage, stage.label()?)));
        let queries: Vec<String> = labelled.flat_map(|(stage, label)| self.listing_queries(stage, label)).collect();
        for query in queries {
            let raw: Vec<GitLabIssue> = self.issues_matching("opened", &query)?;
            for issue in raw {
                if !seen.insert(issue.iid) {
                    continue;
                }
                let Some(parsed_stage) = Stage::from_labels(issue.labels.iter().map(String::as_str)) else {
                    continue;
                };
                let priority = Priority::from_labels(issue.labels.iter().map(String::as_str));
                let issue_type = infer_issue_type(&issue.labels, issue.issue_type.as_deref());
                let open_blockers = self.list_open_blockers(issue.iid)?;
                let (stage_actor, previous_stage) = if parsed_stage == Stage::Ready {
                    let events = self.issue_label_events(issue.iid)?;
                    (
                        gitlab_stage_actor(parsed_stage, &events),
                        gitlab_previous_stage(parsed_stage, &issue.labels, &events),
                    )
                } else {
                    (None, None)
                };
                out.push(QueuedIssue {
                    repo: self.repo.clone(),
                    issue_id: IssueId::GitLab(issue.iid),
                    stage: parsed_stage,
                    title: issue.title,
                    priority,
                    issue_type,
                    labels: issue.labels,
                    created_at: issue.created_at,
                    branch_hint: None,
                    open_blockers,
                    stage_actor,
                    previous_stage,
                    label_actors: Vec::new(),
                });
            }
        }
        Ok(out)
    }

    fn claim_issue(&self, id: &IssueId) -> Result<IssueTransition> {
        let iid = Self::require_gitlab_iid(id)?;
        let (removed, added) = (EgregoreLabel::Implementation.name(), EgregoreLabel::InProgress.name());
        self.update_issue_labels(iid, &[added], &[removed])?;
        Ok(IssueTransition::Labels { removed: vec![removed.to_owned()], added: vec![added.to_owned()] })
    }

    fn drop_claim(&self, id: &IssueId, note: &str) -> Result<()> {
        let iid = Self::require_gitlab_iid(id)?;
        self.update_issue_labels(iid, &[], &[EgregoreLabel::InProgress.name()])?;
        self.post_note(iid, note)
    }

    fn list_closed_unreleased_issues(&self) -> Result<Vec<ClosedIssue>> {
        let stage_labels = [EgregoreLabel::Implementation.name(), EgregoreLabel::InProgress.name()];
        let mut by_iid = BTreeMap::new();
        for label in stage_labels {
            let raw: Vec<GitLabClosedIssue> = self.issues_labelled("closed", label)?;
            by_iid.extend(raw.into_iter().map(|issue| (issue.iid, issue)));
        }
        Ok(by_iid
            .into_values()
            .map(|issue| ClosedIssue {
                id: IssueId::GitLab(issue.iid),
                closed_at: issue.closed_at,
                labels: issue.labels.into_iter().filter(|name| stage_labels.contains(&name.as_str())).collect(),
            })
            .collect())
    }

    fn release_issue(&self, id: &IssueId, labels: &[String]) -> Result<()> {
        let iid = Self::require_gitlab_iid(id)?;
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        self.update_issue_labels(iid, &[], &labels)
    }

    fn mark_ready(&self, id: &IssueId, note: Option<&str>) -> Result<()> {
        let iid = Self::require_gitlab_iid(id)?;
        self.update_issue_labels(
            iid,
            &[EgregoreLabel::Implementation.name()],
            &[EgregoreLabel::Triage.name(), EgregoreLabel::UnderSpecified.name()],
        )?;
        match note {
            Some(note) => self.upsert_feedback_note(iid, &format!("{FEEDBACK_MARKER}\n{note}")),
            None => Ok(()),
        }
    }

    fn mark_not_ready(&self, id: &IssueId, by: SentBackBy, reasons: &[String], on_fail: TriageOnFail) -> Result<()> {
        let iid = Self::require_gitlab_iid(id)?;
        if on_fail.moves() {
            self.update_issue_labels(
                iid,
                &[EgregoreLabel::UnderSpecified.name()],
                &[EgregoreLabel::Triage.name(), EgregoreLabel::InProgress.name()],
            )?;
        }
        if !on_fail.comments() {
            return Ok(());
        }

        let mut body = String::from(FEEDBACK_MARKER);
        body.push_str(&format!(
            "\n{} {}",
            by.name(),
            if on_fail.moves() {
                "moved this issue to `egregore:under-specified`. Address these and re-apply `egregore:triage`:\n"
            } else {
                "left this issue's labels as they are. Address these and re-apply `egregore:triage`:\n"
            }
        ));
        for reason in reasons {
            body.push_str("\n- ");
            body.push_str(reason);
        }
        self.upsert_feedback_note(iid, &body)
    }

    fn comment_on_issue(&self, id: &IssueId, body: &str) -> Result<()> {
        self.post_note(Self::require_gitlab_iid(id)?, body)
    }

    fn close_as_solved(&self, id: &IssueId, comment: &str) -> Result<()> {
        let iid = Self::require_gitlab_iid(id)?;
        self.post_note(iid, comment)?;
        let close = serde_json::json!({ "add_labels": EgregoreLabel::Duplicate.name(), "state_event": "close" });
        self.update_issue(iid, &close)
    }

    fn write_spec(&self, id: &IssueId, spec: &str) -> Result<()> {
        let iid = Self::require_gitlab_iid(id)?;
        let path = format!("/projects/{}/issues/{iid}", self.encoded_project());
        let current: GitLabIssue = self.rest_get(&path)?;
        let description = with_spec(current.description.as_deref().unwrap_or_default(), spec, Collapsible::Details);
        let _: serde_json::Value = self.rest_put(&path, Some(&serde_json::json!({ "description": description })))?;
        Ok(())
    }

    fn set_stage(&self, id: &IssueId, stage: Stage) -> Result<IssueTransition> {
        let iid = Self::require_gitlab_iid(id)?;
        if stage == Stage::InReview {
            return Err(Error::Tracker(format!("GitLab issue {}#{iid} holds no review stage", self.repo)));
        }
        let path = format!("/projects/{}/issues/{iid}", self.encoded_project());
        let raw: GitLabIssue = self.rest_get(&path)?;
        let target_label = stage.label();
        let removed: Vec<&str> = EgregoreLabel::STAGE_LABELS
            .into_iter()
            .filter(|&label| Some(label) != target_label && raw.labels.iter().any(|l| l == label.name()))
            .map(EgregoreLabel::name)
            .collect();
        let removed_owned: Vec<String> = removed.iter().map(|&name| name.to_owned()).collect();
        match target_label {
            Some(label) => {
                self.update_issue_labels(iid, &[label.name()], &removed)?;
                Ok(IssueTransition::Labels { removed: removed_owned, added: vec![label.name().to_owned()] })
            }
            None => {
                let mut payload = serde_json::Map::new();
                payload.insert("state_event".to_owned(), serde_json::Value::String("close".to_owned()));
                if !removed.is_empty() {
                    payload.insert("remove_labels".to_owned(), serde_json::Value::String(removed.join(",")));
                }
                self.update_issue(iid, &serde_json::Value::Object(payload))?;
                Ok(IssueTransition::Labels { removed: removed_owned, added: Vec::new() })
            }
        }
    }

    fn revert_stage(&self, id: &IssueId, to: Stage, note: &str) -> Result<IssueTransition> {
        let iid = Self::require_gitlab_iid(id)?;
        let transition = self.set_stage(id, to)?;
        self.post_note(iid, note)?;
        Ok(transition)
    }

    fn create_issue(&self, draft: &IssueDraft) -> Result<IssueId> {
        let project = self.encoded_project();
        let path = format!("/projects/{project}/issues");
        let mut labels = draft.labels.clone();
        if let Some(priority_label) = draft.priority.name() {
            labels.push(priority_label.to_owned());
        }
        if draft.ready_for_triage {
            labels.push(EgregoreLabel::Triage.name().to_owned());
        }
        if let Some(issue_type) = &draft.issue_type {
            labels.push(issue_type.as_str().to_owned());
        }
        let payload = serde_json::json!({
            "title": draft.title,
            "description": draft.body,
            "labels": labels.join(","),
        });
        let created: GitLabCreatedIssue = self.rest_post(&path, &payload)?;
        Ok(IssueId::GitLab(created.iid))
    }
}

impl CodeForge for GitLabAdapter {
    fn repo_id(&self) -> &RepoId {
        &self.repo
    }

    fn authenticated_actor(&self) -> Result<AuthenticatedActor> {
        let user: GitLabUser = self.rest_get("/user")?;
        Ok(AuthenticatedActor { login: user.username, is_bot: user.bot.unwrap_or(false) })
    }

    fn comment_on_pull_request(&self, number: u64, body: &str) -> Result<()> {
        let path = format!("/projects/{}/merge_requests/{number}/notes", self.encoded_project());
        let _: serde_json::Value = self.rest_post(&path, &serde_json::json!({ "body": body }))?;
        Ok(())
    }

    fn get_pull_request(&self, number: u64) -> Result<PullRequest> {
        let project = self.encoded_project();
        let mr_path = format!("/projects/{project}/merge_requests/{number}");
        let raw: GitLabMergeRequest = self.rest_get(&mr_path)?;
        let origin = raw.origin();

        let head_sha = raw.diff_refs.as_ref().and_then(|d| d.head_sha.clone()).unwrap_or(raw.sha);
        let base_sha = raw.diff_refs.as_ref().and_then(|d| d.base_sha.clone()).unwrap_or_default();

        Ok(PullRequest {
            node_id: raw.iid.to_string(),
            number: raw.iid,
            title: raw.title,
            body: raw.description.unwrap_or_default(),
            head_sha,
            head_ref: raw.source_branch,
            base_ref: raw.target_branch,
            base_sha,
            author: raw.author.username,
            origin,
            labels: raw.labels,
            auto_merge_enabled: raw.merge_when_pipeline_succeeds,
        })
    }

    fn find_open_pr_for_commit(&self, sha: &str) -> Result<Option<u64>> {
        let project = self.encoded_project();
        let path = format!("/projects/{project}/repository/commits/{sha}/merge_requests");
        let mrs: Vec<GitLabMrSummary> = self.rest_get(&path)?;
        Ok(mrs.into_iter().find(|mr| mr.state == "opened").map(|mr| mr.iid))
    }

    fn list_pr_reviews(&self, number: u64) -> Result<Vec<PrReview>> {
        let project = self.encoded_project();
        let mr_path = format!("/projects/{project}/merge_requests/{number}");
        let mr: GitLabMergeRequest = self.rest_get(&mr_path)?;
        let head_sha = mr.diff_refs.as_ref().and_then(|d| d.head_sha.clone()).unwrap_or(mr.sha);

        let approvals_path = format!("/projects/{project}/merge_requests/{number}/approvals");
        let approvals: GitLabApprovals = self.rest_get(&approvals_path)?;
        if approvals.approved_by.is_empty() {
            return Ok(Vec::new());
        }
        // GitLab Free keeps approvals across later pushes, so compare approval notes against the newest diff version.
        let versions_path = format!("/projects/{project}/merge_requests/{number}/versions");
        let versions: Vec<GitLabMrVersion> = self.rest_get(&versions_path)?;
        let notes_path = format!("/projects/{project}/merge_requests/{number}/notes?sort=desc&per_page=100");
        let notes: Vec<GitLabNote> = self.rest_get(&notes_path)?;
        Ok(resolve_approval_reviews(&head_sha, approvals.approved_by, &versions, &notes))
    }

    fn list_issue_events(&self, number: u64) -> Result<Vec<IssueEvent>> {
        let project = self.encoded_project();
        let path = format!("/projects/{project}/merge_requests/{number}/resource_label_events?per_page=100");
        let events: Vec<GitLabLabelEvent> = self.rest_get(&path)?;
        Ok(events
            .into_iter()
            .filter(|e| e.action == "add")
            .map(|e| IssueEvent {
                event: "labeled".to_owned(),
                label: e.label.map(|l| l.name),
                actor: e.user.map(|u| u.username),
                created_at: e.created_at,
            })
            .collect())
    }

    fn latest_ci_run(&self, sha: &str) -> Result<Option<CiRun>> {
        let project = self.encoded_project();
        let path = format!("/projects/{project}/pipelines?sha={sha}&per_page=20");
        let pipelines: Vec<GitLabPipeline> = self.rest_get(&path)?;
        Ok(pipelines
            .into_iter()
            .next()
            .map(|p| CiRun { conclusion: map_pipeline_conclusion(&p.status), created_at: p.created_at }))
    }

    fn default_branch_failure(&self, branch: &str) -> Result<Option<String>> {
        let project = self.encoded_project();
        let enc_branch = crate::encode_path_segment(branch);
        let path = format!("/projects/{project}/pipelines?ref={enc_branch}&per_page=20");
        let pipelines: Vec<GitLabPipeline> = self.rest_get(&path)?;
        let latest = pipelines.into_iter().find(|p| matches!(p.status.as_str(), "success" | "failed" | "canceled"));
        Ok(latest.filter(|p| p.status != "success").map(|p| p.web_url))
    }

    /// Returns no runs: GitLab runs triage in `.gitlab-ci.yml` pipelines, whose jobs the adapter does not read yet.
    fn list_failed_triage_runs(&self) -> Result<Vec<FailedTriageRun>> {
        Ok(Vec::new())
    }

    fn first_error_line(&self, _run_id: u64) -> Result<Option<String>> {
        Err(Error::Forge("failed triage run reporting is not supported on GitLab yet".to_owned()))
    }

    fn pr_state_for_branch(&self, branch: &str) -> Result<PullRequestBranchState> {
        let mrs: Vec<GitLabMrSummary> = self.merge_requests_for_branch(branch)?;
        if mrs.iter().any(|mr| mr.state == "opened") {
            return Ok(PullRequestBranchState::Open);
        }
        if mrs.iter().any(|mr| mr.state == "merged") {
            return Ok(PullRequestBranchState::Merged);
        }
        if mrs.iter().any(|mr| mr.state == "closed") {
            return Ok(PullRequestBranchState::Closed);
        }
        Ok(PullRequestBranchState::None)
    }

    fn pull_request_for_branch(&self, branch: &str) -> Result<Option<BranchPullRequest>> {
        let mrs: Vec<GitLabBranchMr> = self.merge_requests_for_branch(branch)?;
        let Some(mr) = crate::open_or_newest(mrs, |mr| mr.state == "opened") else {
            return Ok(None);
        };
        let state = match mr.state.as_str() {
            // A fast-forward merge makes no merge commit, so the merged head stands in for it.
            "merged" => match mr.merge_commit_sha.or(mr.squash_commit_sha).or(mr.sha) {
                Some(merge_commit_sha) => BranchPullRequestState::Merged { merge_commit_sha },
                None => return Err(Error::Forge(format!("merged merge request !{} has no commit SHA", mr.iid))),
            },
            "closed" => BranchPullRequestState::Closed,
            // `locked` means GitLab is merging it right now, so it has not ended yet.
            _ => BranchPullRequestState::Open,
        };
        Ok(Some(BranchPullRequest { number: mr.iid, base_ref: mr.target_branch, state }))
    }

    fn change_pull_request_base(&self, number: u64, base: &str) -> Result<()> {
        let path = format!("/projects/{}/merge_requests/{number}", self.encoded_project());
        let payload = serde_json::json!({ "target_branch": base });
        let _: serde_json::Value = self.rest_put(&path, Some(&payload))?;
        Ok(())
    }

    fn branch_head_sha(&self, branch: &str) -> Result<String> {
        let path =
            format!("/projects/{}/repository/branches/{}", self.encoded_project(), crate::encode_path_segment(branch));
        let branch: GitLabBranch = self.rest_get(&path)?;
        Ok(branch.commit.id)
    }

    fn contains_commit(&self, descendant: &str, ancestor: &str) -> Result<bool> {
        let project = self.encoded_project();
        let path = format!("/projects/{project}/repository/merge_base?refs%5B%5D={descendant}&refs%5B%5D={ancestor}");
        let merge_base: GitLabCommitId = self.rest_get(&path)?;
        Ok(merge_base.id == ancestor)
    }

    /// Leaves `Merge` and `Rebase` to the project's own merge method, since GitLab's merge call chooses only whether
    /// to squash.
    fn merge_pull_request(&self, number: u64, head_sha: &str, method: MergeMethod) -> Result<HeadGuarded> {
        let path = format!("/projects/{}/merge_requests/{number}/merge", self.encoded_project());
        let payload = serde_json::json!({ "sha": head_sha, "squash": method == MergeMethod::Squash });
        crate::put_head_guarded(self.put_request(&path), &path, &payload, Some(409))
    }

    fn update_pull_request_branch(&self, number: u64, _expected_head_sha: &str) -> Result<HeadGuarded> {
        let path = format!("/projects/{}/merge_requests/{number}/rebase", self.encoded_project());
        crate::put_head_guarded(self.put_request(&path), &path, &serde_json::json!({}), None)
    }

    fn list_open_pull_requests(&self) -> Result<Vec<OpenPullRequest>> {
        let project = self.encoded_project();
        // Without the recheck, GitLab may leave `merge_status` unchecked until someone opens the merge request.
        let path =
            format!("/projects/{project}/merge_requests?state=opened&per_page=50&with_merge_status_recheck=true");
        let open_mrs: Vec<GitLabOpenMr> = self.rest_get(&path)?;
        let mut out = Vec::with_capacity(open_mrs.len());
        for mr in open_mrs {
            let review_triage = self.review_triage_verdict(&mr.sha)?;
            let passed = review_triage.as_ref().is_some_and(StatusVerdict::passed);
            let mergeable = mr.mergeability();
            out.push(OpenPullRequest {
                number: mr.iid,
                title: mr.title,
                head_sha: mr.sha.clone(),
                head_ref: mr.source_branch,
                base_ref: mr.target_branch,
                labels: mr.labels,
                ci: self.head_ci(&mr.sha)?,
                review_triage,
                body: mr.description.unwrap_or_default(),
                label_actors: Vec::new(),
                mergeable,
                unresolved_threads: passed && self.has_unresolved_threads(mr.iid)?,
            });
        }
        Ok(out)
    }

    fn list_comments_since(&self, since: u64, watched: &WatchedTargets) -> Result<Vec<ForgeComment>> {
        let mut notes = Vec::new();
        for &iid in &watched.pull_requests {
            notes.extend(self.discussion_notes(since, Noteable::MergeRequest(iid))?);
        }
        for &iid in &watched.issues {
            notes.extend(self.discussion_notes(since, Noteable::Issue(iid))?);
        }
        let mut access = BTreeMap::new();
        let mut comments = Vec::with_capacity(notes.len());
        for (author_id, mut comment) in notes {
            comment.author_can_write = crate::cached(&mut access, &author_id, |&id| self.can_write(id))?;
            comments.push(comment);
        }
        Ok(comments)
    }

    fn commit_status(&self, sha: &str, context: &str) -> Result<Option<CommitStatus>> {
        let path = format!(
            "/projects/{}/repository/commits/{sha}/statuses?name={}",
            self.encoded_project(),
            crate::encode_path_segment(context)
        );
        // GitLab sorts statuses oldest first, so the last match is the latest.
        let statuses: Vec<GitLabCommitStatus> = self.rest_get(&path)?;
        statuses
            .into_iter()
            .rfind(|status| status.name == context)
            .map(GitLabCommitStatus::into_commit_status)
            .transpose()
    }

    fn list_closed_pull_requests(&self, since: u64) -> Result<Vec<ClosedPullRequest>> {
        let project = self.encoded_project();
        let after = crate::encode_path_segment(&crate::format_rfc3339_utc(since)?);
        let path = format!("/projects/{project}/merge_requests?state=all&updated_after={after}&per_page=50");
        let mrs: Vec<GitLabUpdatedMr> = self.rest_get(&path)?;
        let ended_at = |at: Option<&str>| at.and_then(crate::parse_rfc3339_epoch_secs).filter(|at| *at >= since);
        Ok(mrs
            .into_iter()
            .filter_map(|mr| {
                let closed_at = match mr.state.as_str() {
                    "merged" => ended_at(mr.merged_at.as_deref()),
                    "closed" => ended_at(mr.closed_at.as_deref()),
                    _ => None,
                }?;
                Some(ClosedPullRequest {
                    number: mr.iid,
                    head_ref: mr.source_branch,
                    base_ref: mr.target_branch,
                    labels: mr.labels,
                    merged: mr.state == "merged",
                    closed_at_epoch_secs: closed_at,
                    body: mr.description.unwrap_or_default(),
                })
            })
            .collect())
    }
    fn create_pull_request(&self, draft: &PullRequestDraft) -> Result<CreatedPullRequest> {
        let project = self.encoded_project();
        let path = format!("/projects/{project}/merge_requests");
        let payload = serde_json::json!({
            "title": draft.title,
            "description": draft.body,
            "source_branch": draft.head_branch,
            "target_branch": draft.base_branch,
        });
        let created: GitLabCreatedMr = self.rest_post(&path, &payload)?;
        Ok(CreatedPullRequest { number: created.iid, url: created.web_url })
    }

    fn create_commit_status(&self, request: &CommitStatusRequest) -> Result<()> {
        let project = self.encoded_project();
        let path = format!("/projects/{project}/statuses/{}", request.sha);
        let state = match request.conclusion {
            CheckConclusion::Success => "success",
            CheckConclusion::ActionRequired => "failed",
        };
        let description: String = request.description.chars().take(255).collect();
        let payload = serde_json::json!({
            "state": state,
            "name": request.context,
            "target_url": request.target_url,
            "description": description,
        });
        let _: serde_json::Value = self.rest_post(&path, &payload)?;
        Ok(())
    }

    fn branch_rulesets(&self, _branch: &str) -> Result<Vec<BranchRuleset>> {
        Err(Error::Forge(RULESETS_UNSUPPORTED.to_owned()))
    }

    fn add_merge_rule(&self, _ruleset_id: u64, _check: &RequiredCheck) -> Result<()> {
        Err(Error::Forge(RULESETS_UNSUPPORTED.to_owned()))
    }

    fn create_merge_rule(&self, _name: &str, _branch: &str, _check: &RequiredCheck) -> Result<()> {
        Err(Error::Forge(RULESETS_UNSUPPORTED.to_owned()))
    }

    fn environment_secret_names(&self, _environment: &str) -> Result<Option<Vec<String>>> {
        Err(Error::Forge("listing GitLab environment variables is not supported".to_owned()))
    }

    fn disable_auto_merge(&self, pr_node_id: &str) -> Result<()> {
        let project = self.encoded_project();
        let path = format!("/projects/{project}/merge_requests/{pr_node_id}/cancel_merge_when_pipeline_succeeds");
        let _: serde_json::Value = self.rest_post(&path, &serde_json::json!({}))?;
        Ok(())
    }

    fn list_labels(&self) -> Result<Vec<RemoteLabel>> {
        let project = self.encoded_project();
        let path = format!("/projects/{project}/labels?per_page=100");
        let raw: Vec<GitLabLabel> = self.rest_get(&path)?;
        Ok(raw
            .into_iter()
            .map(|l| RemoteLabel {
                name: l.name,
                color: l.color.trim_start_matches('#').to_owned(),
                description: l.description,
            })
            .collect())
    }

    fn create_label(&self, spec: LabelSpec) -> Result<()> {
        let project = self.encoded_project();
        let path = format!("/projects/{project}/labels");
        let payload = serde_json::json!({
            "name": spec.name,
            "color": format!("#{}", spec.color),
            "description": spec.description,
        });
        let _: serde_json::Value = self.rest_post(&path, &payload)?;
        Ok(())
    }

    fn update_label(&self, spec: LabelSpec) -> Result<()> {
        let project = self.encoded_project();
        let encoded_name = crate::encode_path_segment(spec.name);
        let path = format!("/projects/{project}/labels/{encoded_name}");
        let payload = serde_json::json!({
            "color": format!("#{}", spec.color),
            "description": spec.description,
        });
        let _: serde_json::Value = self.rest_put(&path, Some(&payload))?;
        Ok(())
    }
}

impl GitLabAdapter {
    fn head_ci(&self, sha: &str) -> Result<HeadCi> {
        let project = self.encoded_project();
        let path = format!("/projects/{project}/pipelines?sha={sha}&per_page=20");
        let pipelines: Vec<GitLabPipeline> = self.rest_get(&path)?;
        let has_newer_run = pipelines.iter().any(|p| matches!(p.status.as_str(), "running" | "pending" | "created"));
        let Some(latest) =
            pipelines.into_iter().find(|p| matches!(p.status.as_str(), "success" | "failed" | "canceled"))
        else {
            return Ok(HeadCi::Unfinished);
        };
        match latest.status.as_str() {
            "success" => Ok(HeadCi::Passed),
            "failed" | "canceled" => {
                let ts = latest.updated_at.as_deref().unwrap_or(&latest.created_at);
                let failed_at_epoch_secs = crate::forge_epoch_secs(&format_args!("pipeline {}", latest.web_url), ts)?;
                Ok(HeadCi::Failed(CiFailure {
                    workflow_name: "CI".to_owned(),
                    run_url: latest.web_url,
                    failed_at_epoch_secs,
                    has_newer_run,
                }))
            }
            other => Ok(HeadCi::Other(other.to_owned())),
        }
    }

    fn review_triage_verdict(&self, sha: &str) -> Result<Option<StatusVerdict>> {
        let project = self.encoded_project();
        let name = crate::encode_path_segment(REVIEW_TRIAGE);
        let path = format!("/projects/{project}/repository/statuses/{sha}?name={name}&per_page=20");
        let statuses: Vec<GitLabCommitStatus> = self.rest_get(&path)?;
        Ok(statuses.into_iter().max_by_key(|status| status.id).map(|status| StatusVerdict {
            state: status.status,
            description: status.description.unwrap_or_default(),
            creator: None,
        }))
    }

    /// Returns whether a resolvable thread on merge request `iid` is unresolved.
    fn has_unresolved_threads(&self, iid: u64) -> Result<bool> {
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
                    crate::forge_epoch_secs(&format_args!("note {} on {web_page}", note.id), &note.created_at)?;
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
        let response = self.apply_headers(self.agent.get(&url)).call().map_err(|err| Error::Http(err.to_string()))?;
        if response.status().as_u16() == 404 {
            return Ok(false);
        }
        let member: GitLabMember = read_json_response("GET", &path, response)?;
        Ok(member.access_level >= DEVELOPER_ACCESS)
    }

    /// Reads every page of a REST list.
    fn rest_pages<T: DeserializeOwned>(&self, path: &str) -> Result<Vec<T>> {
        crate::read_all_pages(|page| self.rest_get(&format!("{path}?per_page={}&page={page}", crate::PAGE_SIZE)))
    }

    /// Returns the web address GitLab serves its pages from: the API base without `/api/v4`.
    fn web_base_url(&self) -> &str {
        self.api_base_url.strip_suffix("/api/v4").unwrap_or(&self.api_base_url)
    }
}

/// Merge request or issue that GitLab notes sit on, by IID.
#[derive(Debug, Clone, Copy)]
enum Noteable {
    MergeRequest(u64),
    Issue(u64),
}

impl Noteable {
    fn path(self) -> String {
        match self {
            Self::MergeRequest(iid) => format!("merge_requests/{iid}"),
            Self::Issue(iid) => format!("issues/{iid}"),
        }
    }

    const fn target(self) -> CommentTarget {
        match self {
            Self::MergeRequest(iid) => CommentTarget::PullRequest(iid),
            Self::Issue(iid) => CommentTarget::Issue(iid),
        }
    }
}

fn map_pipeline_conclusion(status: &str) -> Option<String> {
    match status {
        "success" => Some("success".to_owned()),
        "failed" | "canceled" => Some("failure".to_owned()),
        _ => None,
    }
}

fn infer_issue_type(labels: &[String], api_type: Option<&str>) -> Option<IssueType> {
    for label in labels {
        let stripped = label.strip_prefix("type::").or_else(|| label.strip_prefix("type:")).unwrap_or(label);
        let parsed = IssueType::from_name(stripped);
        if !matches!(parsed, IssueType::Other(_)) {
            return Some(parsed);
        }
    }
    api_type.filter(|t| !t.eq_ignore_ascii_case("issue")).map(IssueType::from_name)
}

fn stage_from_label_name(label: &str) -> Option<Stage> {
    Stage::OPEN.into_iter().find(|stage| stage.label().map(EgregoreLabel::name) == Some(label))
}

fn gitlab_stage_actor(stage: Stage, events: &[GitLabLabelEvent]) -> Option<String> {
    let target = stage.label()?.name();
    events
        .iter()
        .rev()
        .find(|event| event.action == "add" && event.label.as_ref().map(|l| l.name.as_str()) == Some(target))
        .and_then(|event| event.user.as_ref().map(|user| user.username.clone()))
}

fn gitlab_previous_stage(current: Stage, labels: &[String], events: &[GitLabLabelEvent]) -> Option<Stage> {
    if let Some(present) =
        labels.iter().filter_map(|label| stage_from_label_name(label)).filter(|&stage| stage != current).max()
    {
        return Some(present);
    }
    events
        .iter()
        .rev()
        .filter(|event| event.action == "add" || event.action == "remove")
        .filter_map(|event| event.label.as_ref().and_then(|label| stage_from_label_name(&label.name)))
        .find(|&stage| stage != current)
}

fn resolve_approval_reviews(
    head_sha: &str,
    approved_by: Vec<GitLabApprovalEntry>,
    versions: &[GitLabMrVersion],
    notes: &[GitLabNote],
) -> Vec<PrReview> {
    let latest_version_at = versions.first().and_then(|v| crate::parse_rfc3339_epoch_secs(&v.created_at));
    approved_by
        .into_iter()
        .map(|entry| {
            let username = entry.user.username;
            let commit_id = approval_commit_id(head_sha, &username, versions, latest_version_at, notes);
            PrReview { author: username, state: "APPROVED".to_owned(), commit_id }
        })
        .collect()
}

fn approval_commit_id(
    head_sha: &str,
    username: &str,
    versions: &[GitLabMrVersion],
    latest_version_at: Option<u64>,
    notes: &[GitLabNote],
) -> String {
    let Some(latest_at) = latest_version_at else {
        return head_sha.to_owned();
    };
    let latest_approval_at = notes
        .iter()
        .filter(|note| {
            note.system
                && note.author.username.eq_ignore_ascii_case(username)
                && note.body.trim().eq_ignore_ascii_case("approved this merge request")
        })
        .filter_map(|note| crate::parse_rfc3339_epoch_secs(&note.created_at))
        .max();
    match latest_approval_at {
        Some(approval_at) if approval_at >= latest_at => head_sha.to_owned(),
        Some(approval_at) => versions
            .iter()
            .find(|v| {
                v.head_commit_sha != head_sha
                    && crate::parse_rfc3339_epoch_secs(&v.created_at).is_some_and(|at| at <= approval_at)
            })
            .map_or_else(|| "stale-approval".to_owned(), |v| v.head_commit_sha.clone()),
        None if versions.len() <= 1 => head_sha.to_owned(),
        None => versions
            .iter()
            .find(|v| v.head_commit_sha != head_sha)
            .map_or_else(|| "stale-approval".to_owned(), |v| v.head_commit_sha.clone()),
    }
}

#[derive(Debug, Deserialize)]
struct GitLabIssue {
    iid: u64,
    title: String,
    description: Option<String>,
    labels: Vec<String>,
    issue_type: Option<String>,
    created_at: String,
}

#[derive(Debug, Deserialize)]
struct GitLabClosedIssue {
    iid: u64,
    closed_at: String,
    labels: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct GitLabCreatedIssue {
    iid: u64,
}

#[derive(Debug, Deserialize)]
struct GitLabNote {
    id: u64,
    body: String,
    created_at: String,
    system: bool,
    author: GitLabUser,
}

#[derive(Debug, Deserialize)]
struct GitLabDiscussion {
    individual_note: bool,
    notes: Vec<GitLabDiscussionNote>,
}

impl GitLabDiscussion {
    /// Returns the kind of a note in this discussion that sits on no diff line: a lone note is a plain comment.
    const fn kind(&self) -> CommentKind {
        if self.individual_note { CommentKind::Comment } else { CommentKind::Discussion }
    }
}

#[derive(Debug, Deserialize)]
struct GitLabDiscussionNote {
    id: u64,
    #[serde(rename = "type")]
    kind: Option<String>,
    body: String,
    created_at: String,
    system: bool,
    author: GitLabNoteAuthor,
    position: Option<GitLabPosition>,
}

#[derive(Debug, Deserialize)]
struct GitLabNoteAuthor {
    id: u64,
    username: String,
}

/// Where a `DiffNote` sits. A note on a removed line has only the old side.
#[derive(Debug, Deserialize)]
struct GitLabPosition {
    new_path: Option<String>,
    new_line: Option<u64>,
    old_path: Option<String>,
    old_line: Option<u64>,
}

impl GitLabPosition {
    fn into_location(self) -> Option<CodeLocation> {
        let path = self.new_path.or(self.old_path)?;
        Some(CodeLocation { path, line: self.new_line.or(self.old_line) })
    }
}

#[derive(Debug, Deserialize)]
struct GitLabMember {
    access_level: u64,
}

#[derive(Debug, Deserialize)]
struct GitLabUser {
    username: String,
    bot: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct GitLabIssueLink {
    iid: u64,
    state: String,
    link_type: String,
}

#[derive(Debug, Deserialize)]
struct GitLabDiffRefs {
    base_sha: Option<String>,
    head_sha: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitLabMergeRequest {
    iid: u64,
    title: String,
    description: Option<String>,
    sha: String,
    source_branch: String,
    target_branch: String,
    author: GitLabUser,
    #[serde(default)]
    labels: Vec<String>,
    diff_refs: Option<GitLabDiffRefs>,
    #[serde(default)]
    merge_when_pipeline_succeeds: bool,
    source_project_id: Option<u64>,
    target_project_id: Option<u64>,
}

impl GitLabMergeRequest {
    /// Treats a merge request without both project IDs as coming from a fork, so it still needs the review label.
    fn origin(&self) -> PullRequestOrigin {
        match (self.source_project_id, self.target_project_id) {
            (Some(source), Some(target)) if source == target => PullRequestOrigin::SameRepository,
            _ => PullRequestOrigin::Fork,
        }
    }
}

#[derive(Debug, Deserialize)]
struct GitLabMrSummary {
    iid: u64,
    state: String,
}

#[derive(Debug, Deserialize)]
struct GitLabBranchMr {
    iid: u64,
    state: String,
    target_branch: String,
    merge_commit_sha: Option<String>,
    squash_commit_sha: Option<String>,
    sha: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitLabOpenMr {
    iid: u64,
    title: String,
    sha: String,
    source_branch: String,
    #[serde(default)]
    target_branch: String,
    #[serde(default)]
    labels: Vec<String>,
    description: Option<String>,
    #[serde(default)]
    has_conflicts: bool,
    #[serde(default)]
    merge_status: Option<String>,
    #[serde(default)]
    detailed_merge_status: Option<String>,
}

impl GitLabOpenMr {
    fn mergeability(&self) -> Mergeability {
        match self.merge_status.as_deref() {
            None | Some("unchecked" | "checking" | "cannot_be_merged_recheck") => Mergeability::Unknown,
            Some(_) if self.has_conflicts => Mergeability::Conflicting,
            Some(_) if self.refused_for_the_maintainer() => Mergeability::Blocked,
            Some(_) => Mergeability::Clean,
        }
    }

    /// Returns whether GitLab would refuse the merge for a reason the daemon does not settle itself. A branch behind
    /// its target, CI, and unresolved threads are left out, since the daemon handles each of them on its own.
    fn refused_for_the_maintainer(&self) -> bool {
        self.detailed_merge_status.as_deref().is_some_and(|status| {
            !matches!(
                status,
                "mergeable"
                    | "need_rebase"
                    | "ci_must_pass"
                    | "ci_still_running"
                    | "discussions_not_resolved"
                    | "conflict"
                    | "unchecked"
                    | "checking"
                    | "preparing"
                    | "approvals_syncing"
            )
        })
    }
}

#[derive(Debug, Deserialize)]
struct GitLabThread {
    notes: Vec<GitLabThreadNote>,
}

#[derive(Debug, Deserialize)]
struct GitLabThreadNote {
    #[serde(default)]
    resolvable: bool,
    /// GitLab sends this only on a resolvable note.
    resolved: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct GitLabBranch {
    commit: GitLabCommitId,
}

#[derive(Debug, Deserialize)]
struct GitLabCommitId {
    id: String,
}

#[derive(Debug, Deserialize)]
struct GitLabUpdatedMr {
    iid: u64,
    state: String,
    source_branch: String,
    #[serde(default)]
    target_branch: String,
    #[serde(default)]
    labels: Vec<String>,
    merged_at: Option<String>,
    closed_at: Option<String>,
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitLabCommitStatus {
    id: u64,
    #[serde(default)]
    name: String,
    status: String,
    description: Option<String>,
    target_url: Option<String>,
    created_at: String,
}

impl GitLabCommitStatus {
    fn into_commit_status(self) -> Result<CommitStatus> {
        let created_at_epoch_secs = crate::forge_epoch_secs(&format_args!("status {}", self.id), &self.created_at)?;
        Ok(CommitStatus {
            verdict: StatusVerdict {
                state: self.status,
                description: self.description.unwrap_or_default(),
                creator: None,
            },
            target_url: self.target_url.unwrap_or_default(),
            created_at_epoch_secs,
        })
    }
}

#[derive(Debug, Deserialize)]
struct GitLabCreatedMr {
    iid: u64,
    web_url: String,
}

#[derive(Debug, Deserialize)]
struct GitLabApprovals {
    #[serde(default)]
    approved_by: Vec<GitLabApprovalEntry>,
}

#[derive(Debug, Deserialize)]
struct GitLabApprovalEntry {
    user: GitLabUser,
}

#[derive(Debug, Deserialize)]
struct GitLabMrVersion {
    head_commit_sha: String,
    created_at: String,
}

#[derive(Debug, Deserialize)]
struct GitLabLabelName {
    name: String,
}

#[derive(Debug, Deserialize)]
struct GitLabLabelEvent {
    action: String,
    label: Option<GitLabLabelName>,
    user: Option<GitLabUser>,
    created_at: String,
}

#[derive(Debug, Deserialize)]
struct GitLabPipeline {
    status: String,
    web_url: String,
    created_at: String,
    updated_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitLabLabel {
    name: String,
    color: String,
    description: Option<String>,
}

/// Returns the query for issues carrying `label`.
fn label_query(label: &str) -> String {
    format!("labels={}", encode_path_segment(label))
}

#[cfg(test)]
mod tests {
    use egregore_domain::ports::Mergeability;

    use super::GitLabOpenMr;

    fn mergeability(merge_status: &str, detailed_merge_status: &str) -> Mergeability {
        let mr: GitLabOpenMr = serde_json::from_value(serde_json::json!({
            "iid": 7,
            "title": "Seven",
            "sha": "sha-7",
            "source_branch": "egregore/issue-7",
            "merge_status": merge_status,
            "detailed_merge_status": detailed_merge_status,
        }))
        .expect("merge request");
        mr.mergeability()
    }

    #[test]
    fn a_merge_request_waiting_on_the_maintainer_reads_as_blocked() {
        for status in ["not_approved", "draft_status", "blocked_status", "requested_changes"] {
            assert_eq!(mergeability("can_be_merged", status), Mergeability::Blocked, "{status}");
        }
    }

    #[test]
    fn a_merge_request_the_daemon_can_bring_up_to_date_reads_as_clean() {
        for status in ["mergeable", "need_rebase", "ci_must_pass", "discussions_not_resolved"] {
            assert_eq!(mergeability("can_be_merged", status), Mergeability::Clean, "{status}");
        }
    }
}
