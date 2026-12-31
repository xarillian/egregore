use std::collections::BTreeMap;

use egregore_contracts::git::added_and_removed;
use egregore_contracts::work::LinesChanged;
use egregore_factory_rules::config::MergeMethod;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::labels::LabelSpec;
use egregore_factory_rules::ports::{
    AuthenticatedActor, BranchPullRequest, BranchPullRequestState, BranchRuleset, CiRun, ClosedPullRequest, CodeForge,
    CommitStatus, CommitStatusRequest, CreatedPullRequest, FailedTriageRun, FinishedRun, ForgeComment, HeadGuarded,
    IssueEvent, JobLog, OpenPullRequest, PrReview, PullRequest, PullRequestDraft, PullRequestOrigin, RemoteLabel,
    RepoId, ReportComment, RequiredCheck, StatusState, StatusVerdict, WatchedTargets,
};
use egregore_factory_rules::triage::lints::LINTS;
use serde::de::IgnoredAny;

use super::types::*;
/// Blocking GitLab v4 REST client serving both as a [`CodeForge`] and an [`IssueTracker`].
use super::*;
use crate::http::opened_at;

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

    fn report_comments(&self, number: u64, opening: &str) -> Result<Vec<ReportComment>> {
        let mut access = BTreeMap::new();
        let mut reports = Vec::new();
        for (author_id, note) in self.discussion_notes(0, Noteable::MergeRequest(number))? {
            if note.body.starts_with(opening) && crate::http::cached(&mut access, &author_id, |&id| self.can_write(id))?
            {
                reports.push(ReportComment { id: note.id, author: note.author, body: note.body });
            }
        }
        Ok(reports)
    }

    fn edit_pull_request_comment(&self, number: u64, comment_id: u64, body: &str) -> Result<()> {
        let path = format!("/projects/{}/merge_requests/{number}/notes/{comment_id}", self.encoded_project());
        let _: serde_json::Value = self.rest_put(&path, Some(&serde_json::json!({ "body": body })))?;
        Ok(())
    }

    fn pull_request_url(&self, number: u64) -> String {
        format!("{}/{}/-/merge_requests/{number}", self.web_base_url(), self.repo)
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

    fn pull_request_size(&self, number: u64) -> Result<Option<LinesChanged>> {
        let path = format!("/projects/{}/merge_requests/{number}/diffs", self.encoded_project());
        let files: Vec<GitLabFileDiff> = self.rest_pages(&path)?;
        if files.iter().any(GitLabFileDiff::is_left_out) {
            return Ok(None);
        }
        let mut size = LinesChanged { added: 0, removed: 0 };
        for file in &files {
            let (added, removed) = added_and_removed(&file.diff);
            size.added += line_count(added)?;
            size.removed += line_count(removed)?;
        }
        Ok(Some(size))
    }

    fn find_open_pr_for_commit(&self, sha: &str) -> Result<Option<u64>> {
        let project = self.encoded_project();
        let path = format!("/projects/{project}/repository/commits/{sha}/merge_requests");
        let mrs: Vec<GitLabMrSummary> = self.rest_get(&path)?;
        Ok(mrs.into_iter().find(|mr| mr.state == "opened").map(|mr| mr.iid))
    }

    fn dispatch_review_triage(&self, _number: u64, _head_sha: &str, _default_branch: &str) -> Result<()> {
        Err(Error::Forge("GitLab starts review triage from its own pipeline events".to_owned()))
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

    fn approve_pull_request(&self, number: u64, head_sha: &str) -> Result<HeadGuarded> {
        let merge_request = format!("/projects/{}/merge_requests/{number}", self.encoded_project());
        // GitLab refuses a second approval, also while the first is of an earlier head, so take that one back.
        let approvals: GitLabApprovals = self.rest_get(&format!("{merge_request}/approvals"))?;
        if !approvals.approved_by.is_empty() {
            let login = self.authenticated_actor()?.login;
            if approvals.approved_by.iter().any(|approval| approval.user.username.eq_ignore_ascii_case(&login)) {
                let path = format!("{merge_request}/unapprove");
                let IgnoredAny = self.rest_post(&path, &serde_json::json!({}))?;
            }
        }
        let path = format!("{merge_request}/approve");
        let url = format!("{}{path}", self.api_base_url);
        let payload = serde_json::json!({ "sha": head_sha });
        let response = self.apply_headers(self.agent.post(&url)).send_json(&payload).transport()?;
        crate::http::read_head_guarded("POST", &path, response, Some(409))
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

    fn head_pushed_by(&self, sha: &str) -> Result<Option<String>> {
        Ok(self.latest_ci_run(sha)?.map(|run| run.created_at))
    }

    /// Reads a hundred pipelines, so that a failed one does not fall off the page behind cancelled ones.
    fn default_branch_failure(&self, branch: &str) -> Result<Option<String>> {
        let project = self.encoded_project();
        let enc_branch = crate::http::encode_path_segment(branch);
        let path = format!("/projects/{project}/pipelines?ref={enc_branch}&per_page=100");
        let pipelines: Vec<GitLabPipeline> = self.rest_get(&path)?;
        let latest = pipelines.into_iter().find(|p| p.outcome().is_some());
        Ok(latest.filter(|p| p.outcome() == Some(RunOutcome::Failed)).map(|p| p.web_url))
    }

    /// Reads the merge request's pipelines, which are all runs of the one workflow that `head_ci` names.
    fn finished_workflow_runs(&self, pr: &OpenPullRequest, _workflow_name: &str) -> Result<Vec<FinishedRun>> {
        let project = self.encoded_project();
        let path = format!("/projects/{project}/merge_requests/{}/pipelines?per_page=100", pr.number);
        let pipelines: Vec<GitLabPipeline> = self.rest_get(&path)?;
        let mut finished = Vec::new();
        for pipeline in &pipelines {
            let sha = pipeline.commit()?;
            if let Some(outcome) = self.pipeline_outcome(sha, pipeline)? {
                finished.push(pipeline.finished_run(sha, outcome)?);
            }
        }
        Ok(finished)
    }

    /// Returns no runs: GitLab runs triage in `.gitlab-ci.yml` pipelines, whose jobs the adapter does not read yet.
    fn list_failed_triage_runs(&self) -> Result<Vec<FailedTriageRun>> {
        Ok(Vec::new())
    }

    fn first_error_line(&self, _run_id: u64) -> Result<Option<String>> {
        Err(Error::Forge("failed triage run reporting is not supported on GitLab yet".to_owned()))
    }

    /// Returns no logs: the daemon does not read GitLab job logs yet.
    fn failed_job_logs(&self, _run_id: u64) -> Result<Vec<JobLog>> {
        Ok(Vec::new())
    }

    fn pull_request_for_branch(&self, branch: &str) -> Result<Option<BranchPullRequest>> {
        let mrs: Vec<GitLabBranchMr> = self.merge_requests_for_branch(branch)?;
        let Some(mr) = crate::http::open_or_newest(mrs, |mr| mr.state == "opened") else {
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

    fn default_branch(&self) -> Result<String> {
        self.rest_get::<crate::http::Repository>(&format!("/projects/{}", self.encoded_project()))?
            .into_default_branch(&self.repo)
    }

    fn branch_head_sha(&self, branch: &str) -> Result<String> {
        let path = format!(
            "/projects/{}/repository/branches/{}",
            self.encoded_project(),
            crate::http::encode_path_segment(branch)
        );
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
        self.put_head_guarded(&path, &payload, Some(409))
    }

    fn update_pull_request_branch(&self, number: u64, _expected_head_sha: &str) -> Result<HeadGuarded> {
        let path = format!("/projects/{}/merge_requests/{number}/rebase", self.encoded_project());
        self.put_head_guarded(&path, &serde_json::json!({}), None)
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
                approval: egregore_factory_rules::ports::Approval::None,
                title: mr.title,
                opened_at: opened_at(mr.iid, mr.created_at.as_deref())?,
                head_sha: mr.sha.clone(),
                head_ref: mr.source_branch,
                base_ref: mr.target_branch,
                labels: mr.labels,
                ci: self.head_ci(&mr.sha)?,
                review_triage,
                lints: self.commit_status(&mr.sha, LINTS)?,
                body: mr.description.unwrap_or_default(),
                label_actors: Vec::new(),
                mergeable,
                origin: PullRequestOrigin::of_repositories(mr.source_project_id, mr.target_project_id),
                unresolved_threads: passed && self.reads_unresolved_threads(mr.iid)?,
            });
        }
        Ok(out)
    }

    fn has_unresolved_threads(&self, pr: &OpenPullRequest) -> Result<bool> {
        self.reads_unresolved_threads(pr.number)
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
            comment.author_can_write = crate::http::cached(&mut access, &author_id, |&id| self.can_write(id))?;
            comments.push(comment);
        }
        Ok(comments)
    }

    fn commit_status(&self, sha: &str, context: &str) -> Result<Option<CommitStatus>> {
        self.latest_status(sha, context)?.map(GitLabCommitStatus::into_commit_status).transpose()
    }

    fn list_closed_pull_requests(&self, since: u64) -> Result<Vec<ClosedPullRequest>> {
        let project = self.encoded_project();
        let after = crate::http::encode_path_segment(&egregore_contracts::time::rfc3339_utc(since)?);
        let path = format!("/projects/{project}/merge_requests?state=all&updated_after={after}");
        let mrs: Vec<GitLabUpdatedMr> = self.rest_pages(&path)?;
        let ended_at = |at: Option<&str>| at.and_then(crate::http::parse_rfc3339_epoch_secs).filter(|at| *at >= since);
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
                    title: mr.title,
                    url: self.pull_request_url(mr.iid),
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
        let state = match request.state {
            StatusState::Success => "success",
            StatusState::Failure => "failed",
            StatusState::Pending => "pending",
        };
        let description: String = request.description.chars().take(255).collect();
        let mut payload = serde_json::json!({
            "state": state,
            "name": request.context,
            "description": description,
        });
        if !request.target_url.is_empty() {
            payload["target_url"] = request.target_url.as_str().into();
        }
        let _: serde_json::Value = self.rest_post(&path, &payload)?;
        Ok(())
    }

    fn branch_rulesets(&self, _branch: &str) -> Result<Vec<BranchRuleset>> {
        Err(Error::Forge(RULESETS_UNSUPPORTED.to_owned()))
    }

    fn add_merge_rule(&self, _ruleset_id: u64, _check: &RequiredCheck) -> Result<()> {
        Err(Error::Forge(RULESETS_UNSUPPORTED.to_owned()))
    }

    fn create_merge_rule(&self, _name: &str, _branch: &str, _check: &RequiredCheck) -> Result<String> {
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
        let encoded_name = crate::http::encode_path_segment(&spec.name);
        let path = format!("/projects/{project}/labels/{encoded_name}");
        let payload = serde_json::json!({
            "color": format!("#{}", spec.color),
            "description": spec.description,
        });
        let _: serde_json::Value = self.rest_put(&path, Some(&payload))?;
        Ok(())
    }
}

fn line_count(lines: usize) -> Result<u64> {
    u64::try_from(lines).map_err(|err| Error::Forge(format!("a diff of {lines} lines: {err}")))
}
