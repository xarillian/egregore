//! Forgejo implementation of [`egregore_factory_rules::ports::CodeForge`].

use std::collections::BTreeMap;

use super::types::*;
use super::{ForgejoAdapter, PAGE_SIZE, latest_in};
use egregore_contracts::work::LinesChanged;
use egregore_factory_rules::config::MergeMethod;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::labels::LabelSpec;
use egregore_factory_rules::ports::{
    Approval, AuthenticatedActor, BranchPullRequest, BranchPullRequestState, BranchRuleset, Bypasser, CheckSource,
    CiFailure, CiRun, ClosedPullRequest, CodeForge, CommentKind, CommentTarget, CommitStatus, CommitStatusRequest,
    CreatedPullRequest, FailedTriageRun, FinishedRun, ForgeComment, HeadCi, HeadGuarded, IssueEvent, JobLog,
    Mergeability, OpenPullRequest, PrReview, PullRequest, PullRequestDraft, RemoteLabel, RepoId, ReportComment,
    RequiredCheck, RunOutcome, StatusVerdict, WatchedTargets,
};
use egregore_factory_rules::triage::lints::LINTS;
use egregore_factory_rules::triage::review_rules::{REVIEW_TRIAGE, SignOff, maintainer_sign_off};

use crate::http::TransportResult as _;
use crate::http::opened_at;

const CI_WORKFLOW: &str = "CI";
const AUTO_MERGE_UNSUPPORTED: &str = "Forgejo exposes no auto-merge field, so it cannot be disabled";

impl CodeForge for ForgejoAdapter {
    fn repo_id(&self) -> &RepoId {
        &self.repo
    }

    fn authenticated_actor(&self) -> Result<AuthenticatedActor> {
        let user: ForgejoUser = self.rest_get("/user")?;
        Ok(AuthenticatedActor { login: user.login, is_bot: false })
    }

    fn comment_on_pull_request(&self, number: u64, body: &str) -> Result<()> {
        self.post_comment(number, body)
    }

    fn report_comments(&self, number: u64, opening: &str) -> Result<Vec<ReportComment>> {
        Ok(self
            .raw_issue_comments(number)?
            .into_iter()
            .filter_map(|comment| {
                let body = comment.body.filter(|body| body.starts_with(opening))?;
                Some(ReportComment { id: comment.id, author: comment.user?.login, body })
            })
            .collect())
    }

    fn edit_pull_request_comment(&self, _number: u64, comment_id: u64, body: &str) -> Result<()> {
        self.edit_comment(comment_id, body)
    }

    fn pull_request_url(&self, number: u64) -> String {
        self.web_page("pulls", number)
    }

    fn get_pull_request(&self, number: u64) -> Result<PullRequest> {
        let raw: ForgejoPullRequest = self.rest_get(&format!("{}/pulls/{number}", self.encoded_repo()))?;
        let labels = raw.label_names();
        let origin = raw.origin();
        Ok(PullRequest {
            node_id: raw.number.to_string(),
            number: raw.number,
            title: raw.title,
            body: raw.body.unwrap_or_default(),
            head_sha: raw.head.sha,
            head_ref: raw.head.branch,
            base_ref: raw.base.branch,
            base_sha: raw.base.sha,
            author: raw.user.map(|user| user.login).unwrap_or_default(),
            origin,
            labels,
            auto_merge_enabled: false,
        })
    }

    fn pull_request_size(&self, number: u64) -> Result<Option<LinesChanged>> {
        let files: Vec<ForgejoChangedFile> =
            self.rest_pages(&format!("{}/pulls/{number}/files", self.encoded_repo()))?;
        Ok(Some(LinesChanged {
            added: files.iter().map(|file| file.additions).sum(),
            removed: files.iter().map(|file| file.deletions).sum(),
        }))
    }

    fn find_open_pr_for_commit(&self, sha: &str) -> Result<Option<u64>> {
        Ok(self.open_pull_requests()?.into_iter().find(|pull| pull.head.sha == sha).map(|pull| pull.number))
    }

    fn dispatch_review_triage(&self, number: u64, head_sha: &str, default_branch: &str) -> Result<()> {
        let path = format!("{}/actions/workflows/{}/dispatches", self.encoded_repo(), super::TRIAGE_WORKFLOW);
        let payload = serde_json::json!({
            "ref": default_branch,
            "inputs": {
                "pr_number": number.to_string(),
                "head_sha": head_sha,
                "event_name": "workflow_dispatch",
                "run_url": self.web_page("pulls", number),
            },
        });
        crate::http::require_success("POST", &path, self.post(&path, &payload)?).map(drop)
    }

    fn list_pr_reviews(&self, number: u64) -> Result<Vec<PrReview>> {
        Ok(self.reviews(number)?.into_iter().map(ForgejoReview::into_pr_review).collect())
    }

    fn approve_pull_request(&self, number: u64, head_sha: &str) -> Result<HeadGuarded> {
        let path = format!("{}/pulls/{number}/reviews", self.encoded_repo());
        let payload = serde_json::json!({ "commit_id": head_sha, "event": "APPROVED" });
        crate::http::read_head_guarded("POST", &path, self.post(&path, &payload)?, None)
    }

    fn list_issue_events(&self, number: u64) -> Result<Vec<IssueEvent>> {
        let path = format!("{}/issues/{number}/timeline", self.encoded_repo());
        let timeline: Vec<ForgejoTimeline> = self.rest_pages(&path)?;
        Ok(timeline
            .into_iter()
            .filter(|event| event.kind.as_deref() == Some("label"))
            .filter_map(|event| {
                Some(IssueEvent {
                    event: "labeled".to_owned(),
                    label: event.label.map(|label| label.name),
                    actor: event.user.map(|user| user.login),
                    created_at: event.created_at?,
                })
            })
            .collect())
    }

    fn latest_ci_run(&self, sha: &str) -> Result<Option<CiRun>> {
        Ok(self.head_ci_run(sha)?.map(|run| CiRun {
            conclusion: run.conclusion().map(str::to_owned),
            created_at: run.created.unwrap_or_default(),
        }))
    }

    fn head_pushed_by(&self, sha: &str) -> Result<Option<String>> {
        Ok(self.latest_ci_run(sha)?.map(|run| run.created_at))
    }

    fn default_branch_failure(&self, branch: &str) -> Result<Option<String>> {
        let encoded = crate::http::encode_path_segment(branch);
        let path = format!("{}/actions/runs?ref={encoded}&limit={PAGE_SIZE}", self.encoded_repo());
        let Some(runs) = self.rest_get_optional::<ForgejoActionRuns>(&path)? else {
            return Ok(None);
        };
        let latest = runs
            .workflow_runs
            .into_iter()
            .filter(|run| run.outcome().is_some() && !run.is_triage_run())
            .max_by_key(ForgejoActionRun::creation_order);
        Ok(latest.filter(|run| run.outcome() == Some(RunOutcome::Failed)).and_then(|run| run.html_url))
    }

    /// Reads every pull request's runs, because Forgejo cannot filter them by pull request. A run names its workflow's
    /// file and not the workflow, so the workflow is the one of the run that `head_ci` reports as failed. Returns no runs
    /// when `head_ci` reports no failure.
    fn finished_workflow_runs(&self, pr: &OpenPullRequest, _workflow_name: &str) -> Result<Vec<FinishedRun>> {
        let runs = self.pull_request_runs()?;
        let Some(failed) = failed_run(&newest_finished_per_workflow(&ci_runs_on(&runs, &pr.head_sha))) else {
            return Ok(Vec::new());
        };
        runs.iter()
            .filter(|run| run.pull_request_number() == Some(pr.number) && run.workflow_id == failed.workflow_id)
            .filter_map(|run| run.finished_run().transpose())
            .collect()
    }

    fn list_failed_triage_runs(&self) -> Result<Vec<FailedTriageRun>> {
        let path = format!("{}/actions/runs?status=failure&limit={PAGE_SIZE}", self.encoded_repo());
        let Some(runs) = self.rest_get_optional::<ForgejoActionRuns>(&path)? else {
            return Ok(Vec::new());
        };
        Ok(runs
            .workflow_runs
            .into_iter()
            .filter(ForgejoActionRun::is_triage_run)
            .map(|run| {
                let pull_requests = run.pull_request_number().into_iter().collect();
                let created_at_epoch_secs = run.created_epoch_secs();
                FailedTriageRun {
                    id: run.id,
                    url: run.html_url.unwrap_or_default(),
                    head_sha: run.commit_sha.unwrap_or_default(),
                    event: run.event.unwrap_or_default(),
                    display_title: run.title.unwrap_or_default(),
                    pull_requests,
                    created_at_epoch_secs,
                }
            })
            .collect())
    }

    /// Returns `None`: Forgejo serves a run's logs as an archive, which the adapter does not read.
    fn first_error_line(&self, _run_id: u64) -> Result<Option<String>> {
        Ok(None)
    }

    /// Returns no logs: Forgejo serves a run's logs as an archive, which the adapter does not read.
    fn failed_job_logs(&self, _run_id: u64) -> Result<Vec<JobLog>> {
        Ok(Vec::new())
    }

    fn pull_request_for_branch(&self, branch: &str) -> Result<Option<BranchPullRequest>> {
        let pulls = self.pull_requests_for_branch(branch)?;
        let Some(pull) = crate::http::open_or_newest(pulls, |pull| pull.state == "open") else {
            return Ok(None);
        };
        let state = if pull.is_merged() {
            let merge_commit_sha = pull.merge_commit_sha.unwrap_or(pull.head.sha);
            BranchPullRequestState::Merged { merge_commit_sha }
        } else if pull.state == "closed" {
            BranchPullRequestState::Closed
        } else {
            BranchPullRequestState::Open
        };
        Ok(Some(BranchPullRequest { number: pull.number, base_ref: pull.base.branch, state }))
    }

    fn default_branch(&self) -> Result<String> {
        self.rest_get::<crate::http::Repository>(&self.encoded_repo())?.into_default_branch(&self.repo)
    }

    fn branch_head_sha(&self, branch: &str) -> Result<String> {
        let path = format!("{}/branches/{}", self.encoded_repo(), crate::http::encode_path_segment(branch));
        let branch: ForgejoBranch = self.rest_get(&path)?;
        Ok(branch.commit.id)
    }

    fn contains_commit(&self, descendant: &str, ancestor: &str) -> Result<bool> {
        // A comparison from `descendant` to `ancestor` has no commits only when `ancestor` is reachable from
        // `descendant`.
        let path = format!("{}/compare/{descendant}...{ancestor}", self.encoded_repo());
        let comparison: ForgejoCompare = self.rest_get(&path)?;
        Ok(comparison.total_commits == 0)
    }

    fn merge_pull_request(&self, number: u64, head_sha: &str, method: MergeMethod) -> Result<HeadGuarded> {
        let path = format!("{}/pulls/{number}/merge", self.encoded_repo());
        let payload = serde_json::json!({
            "Do": merge_method(method),
            "head_commit_id": head_sha,
        });
        // Forgejo refuses a merge whose named head is no longer the pull request's head.
        crate::http::read_head_guarded("POST", &path, self.post(&path, &payload)?, Some(409))
    }

    fn update_pull_request_branch(&self, number: u64, _expected_head_sha: &str) -> Result<HeadGuarded> {
        let path = format!("{}/pulls/{number}/update", self.encoded_repo());
        crate::http::read_head_guarded("POST", &path, self.post(&path, &serde_json::json!({}))?, None)
    }

    fn change_pull_request_base(&self, number: u64, base: &str) -> Result<()> {
        let path = format!("{}/pulls/{number}", self.encoded_repo());
        let _: ForgejoPullRequest = self.rest_patch(&path, &serde_json::json!({ "base": base }))?;
        Ok(())
    }

    fn list_open_pull_requests(&self) -> Result<Vec<OpenPullRequest>> {
        let mut open = Vec::new();
        for pull in self.open_pull_requests()? {
            let statuses = self.head_statuses(&pull.head.sha)?;
            let review_triage = latest_in(statuses.clone(), REVIEW_TRIAGE).map(ForgejoCommitStatus::into_verdict);
            let passed = review_triage.as_ref().is_some_and(StatusVerdict::passed);
            let reviews = self.reviews(pull.number)?;
            let approval = self.approval(&pull.head.sha, &reviews);
            let may_merge = passed || approval.is_maintainer();
            let head_sha = pull.head.sha.clone();
            let head_sha_for_ci = pull.head.sha.clone();
            let head_ref = pull.head.branch.clone();
            let labels = pull.label_names();
            let origin = pull.origin();
            open.push(OpenPullRequest {
                number: pull.number,
                approval,
                title: pull.title,
                opened_at: opened_at(pull.number, pull.created_at.as_deref())?,
                head_sha,
                head_ref,
                base_ref: pull.base.branch,
                labels,
                ci: self.head_ci(&head_sha_for_ci)?,
                review_triage,
                lints: latest_in(statuses, LINTS).map(ForgejoCommitStatus::into_commit_status).transpose()?,
                body: pull.body.unwrap_or_default(),
                label_actors: Vec::new(),
                mergeable: mergeability(pull.mergeable),
                origin,
                unresolved_threads: may_merge && self.reads_unresolved_threads(pull.number, &reviews)?,
            });
        }
        Ok(open)
    }

    fn has_unresolved_threads(&self, pr: &OpenPullRequest) -> Result<bool> {
        self.reads_unresolved_threads(pr.number, &self.reviews(pr.number)?)
    }

    fn list_comments_since(&self, since: u64, watched: &WatchedTargets) -> Result<Vec<ForgeComment>> {
        let mut comments = Vec::new();
        for &number in &watched.pull_requests {
            comments.extend(self.pull_request_comments(since, number)?);
        }
        for &number in &watched.issues {
            comments.extend(self.issue_thread_comments(since, CommentTarget::Issue(number))?);
        }
        let mut writes = BTreeMap::new();
        let mut out = Vec::with_capacity(comments.len());
        for (author, row) in comments {
            let author_can_write = crate::http::cached(&mut writes, &author, |login| self.can_write(login))?;
            out.push(ForgeComment {
                id: row.id,
                kind: row.kind,
                target: row.target,
                author,
                author_can_write,
                body: row.body,
                url: row.url,
                created_at_epoch_secs: row.created_at_epoch_secs,
                location: row.location,
            });
        }
        Ok(out)
    }

    fn list_closed_pull_requests(&self, since: u64) -> Result<Vec<ClosedPullRequest>> {
        let path = format!("{}/pulls?state=closed", self.encoded_repo());
        let pulls: Vec<ForgejoPullRequest> = self.rest_pages(&path)?;
        Ok(pulls
            .into_iter()
            .filter_map(|pull| {
                let ended = if pull.is_merged() { &pull.merged_at } else { &pull.closed_at };
                let closed_at_epoch_secs =
                    ended.as_deref().and_then(crate::http::parse_rfc3339_epoch_secs).filter(|at| *at >= since)?;
                let labels = pull.label_names();
                let merged = pull.is_merged();
                Some(ClosedPullRequest {
                    number: pull.number,
                    title: pull.title,
                    url: self.pull_request_url(pull.number),
                    head_ref: pull.head.branch,
                    base_ref: pull.base.branch,
                    labels,
                    merged,
                    closed_at_epoch_secs,
                    body: pull.body.unwrap_or_default(),
                })
            })
            .collect())
    }

    fn commit_status(&self, sha: &str, context: &str) -> Result<Option<CommitStatus>> {
        latest_in(self.head_statuses(sha)?, context).map(ForgejoCommitStatus::into_commit_status).transpose()
    }

    fn create_pull_request(&self, draft: &PullRequestDraft) -> Result<CreatedPullRequest> {
        let path = format!("{}/pulls", self.encoded_repo());
        let payload = serde_json::json!({
            "title": draft.title,
            "body": draft.body,
            "head": draft.head_branch,
            "base": draft.base_branch,
        });
        let created: ForgejoCreatedPullRequest = self.rest_post(&path, &payload)?;
        if !self.current_user()?.eq_ignore_ascii_case(&self.maintainer) {
            let reviewers = format!("{}/pulls/{}/requested_reviewers", self.encoded_repo(), created.number);
            let _: serde_json::Value =
                self.rest_post(&reviewers, &serde_json::json!({ "reviewers": [self.maintainer] }))?;
        }
        Ok(CreatedPullRequest { number: created.number, url: created.html_url })
    }

    fn create_commit_status(&self, request: &CommitStatusRequest) -> Result<()> {
        let path = format!("{}/statuses/{}", self.encoded_repo(), request.sha);
        let mut payload = serde_json::json!({
            "context": request.context,
            "description": request.description,
            "state": request.state.as_str(),
        });
        if !request.target_url.is_empty() {
            payload["target_url"] = request.target_url.as_str().into();
        }
        let _: ForgejoCommitStatus = self.rest_post(&path, &payload)?;
        Ok(())
    }

    fn branch_rulesets(&self, branch: &str) -> Result<Vec<BranchRuleset>> {
        let protections: Vec<ForgejoBranchProtection> =
            self.rest_pages(&format!("{}/branch_protections", self.encoded_repo()))?;
        Ok(protections
            .into_iter()
            .filter(|protection| protection.matches_branch(branch))
            .map(|protection| BranchRuleset {
                id: protection.rule().map_or(0, rule_id),
                name: protection.rule().unwrap_or(branch).to_owned(),
                required_checks: required_checks(&protection),
                bypassers: bypassers(&protection),
            })
            .collect())
    }

    fn add_merge_rule(&self, ruleset_id: u64, check: &RequiredCheck) -> Result<()> {
        let protections: Vec<ForgejoBranchProtection> =
            self.rest_pages(&format!("{}/branch_protections", self.encoded_repo()))?;
        let protection = protections
            .iter()
            .find(|protection| protection.rule().is_some_and(|rule| rule_id(rule) == ruleset_id))
            .ok_or_else(|| Error::Forge(format!("Forgejo branch protection {ruleset_id} was not found")))?;
        let Some(rule) = protection.rule() else {
            return Err(Error::Forge("Forgejo branch protection carries no rule name".to_owned()));
        };
        let mut contexts = protection.status_check_contexts.clone();
        if !contexts.contains(&check.context) {
            contexts.push(check.context.clone());
        }
        let path = format!("{}/branch_protections/{}", self.encoded_repo(), crate::http::encode_path_segment(rule));
        let payload = serde_json::json!({
            "enable_status_check": true,
            "status_check_contexts": contexts,
            "apply_to_admins": false,
        });
        let _: ForgejoBranchProtection = self.rest_patch(&path, &payload)?;
        Ok(())
    }

    fn create_merge_rule(&self, _name: &str, branch: &str, check: &RequiredCheck) -> Result<String> {
        let path = format!("{}/branch_protections", self.encoded_repo());
        // Forgejo names a protection by the branch pattern it applies to; it has no separate display name.
        let payload = serde_json::json!({
            "branch_name": branch,
            "rule_name": branch,
            "enable_status_check": true,
            "status_check_contexts": [check.context],
            "enable_push": false,
            "apply_to_admins": false,
        });
        let _: ForgejoBranchProtection = self.rest_post(&path, &payload)?;
        Ok(branch.to_owned())
    }

    fn environment_secret_names(&self, _environment: &str) -> Result<Option<Vec<String>>> {
        let secrets: Vec<ForgejoSecret> = self.rest_pages(&format!("{}/actions/secrets", self.encoded_repo()))?;
        Ok(Some(secrets.into_iter().map(|secret| secret.name).collect()))
    }

    fn disable_auto_merge(&self, _pr_node_id: &str) -> Result<()> {
        Err(Error::Forge(AUTO_MERGE_UNSUPPORTED.to_owned()))
    }

    fn list_labels(&self) -> Result<Vec<RemoteLabel>> {
        let labels: Vec<ForgejoLabel> = self.rest_pages(&format!("{}/labels", self.encoded_repo()))?;
        Ok(labels
            .into_iter()
            .map(|label| RemoteLabel {
                name: label.name,
                color: label.color.unwrap_or_default().trim_start_matches('#').to_owned(),
                description: label.description,
            })
            .collect())
    }

    fn create_label(&self, spec: LabelSpec) -> Result<()> {
        let path = format!("{}/labels", self.encoded_repo());
        let payload = serde_json::json!({
            "name": spec.name,
            "color": format!("#{}", spec.color),
            "description": spec.description,
        });
        let _: ForgejoLabel = self.rest_post(&path, &payload)?;
        Ok(())
    }

    fn update_label(&self, spec: LabelSpec) -> Result<()> {
        let id =
            self.label_ids(&[spec.name.as_str()])?.into_iter().next().ok_or_else(|| {
                Error::Tracker(format!("Forgejo repository {} has no label `{}`", self.repo, spec.name))
            })?;
        let path = format!("{}/labels/{id}", self.encoded_repo());
        let payload = serde_json::json!({
            "color": format!("#{}", spec.color),
            "description": spec.description,
        });
        let _: ForgejoLabel = self.rest_patch(&path, &payload)?;
        Ok(())
    }
}

impl ForgejoAdapter {
    fn post(&self, path: &str, payload: &serde_json::Value) -> Result<crate::http::Response> {
        let url = format!("{}{path}", self.api_base_url);
        self.apply_headers(self.agent.post(&url)).send_json(payload).transport()
    }

    fn open_pull_requests(&self) -> Result<Vec<ForgejoPullRequest>> {
        self.rest_pages(&format!("{}/pulls?state=open", self.encoded_repo()))
    }

    fn pull_requests_for_branch(&self, branch: &str) -> Result<Vec<ForgejoPullRequest>> {
        let pulls: Vec<ForgejoPullRequest> = self.rest_pages(&format!("{}/pulls?state=all", self.encoded_repo()))?;
        Ok(pulls.into_iter().filter(|pull| pull.head.branch == branch).collect())
    }

    fn head_ci(&self, sha: &str) -> Result<HeadCi> {
        // Forgejo's `head_sha` filter does not match a pull request run's commit, so filter here.
        let runs = self.pull_request_runs()?;
        let on_head = ci_runs_on(&runs, sha);
        let newest_active = on_head.iter().filter(|run| run.is_active()).map(|run| run.creation_order()).max();
        let finished = newest_finished_per_workflow(&on_head);
        if let Some(run) = failed_run(&finished) {
            return Ok(HeadCi::Failed(CiFailure {
                workflow_name: CI_WORKFLOW.to_owned(),
                run_url: run.html_url.clone().unwrap_or_default(),
                run_id: None,
                failed_at_epoch_secs: run.created_epoch_secs(),
                has_newer_run: newest_active > Some(run.creation_order()),
            }));
        }
        if newest_active.is_some() {
            return Ok(HeadCi::Unfinished);
        }
        if !finished.is_empty() {
            return Ok(HeadCi::Passed);
        }
        if !on_head.is_empty() || self.has_ci_workflow()? { Ok(HeadCi::Unfinished) } else { Ok(HeadCi::Passed) }
    }

    /// Returns whether the maintainer's latest review approves `head_sha`.
    fn approval(&self, head_sha: &str, reviews: &[ForgejoReview]) -> Approval {
        let reviews: Vec<PrReview> = reviews.iter().cloned().map(ForgejoReview::into_pr_review).collect();
        match maintainer_sign_off(&self.maintainer, head_sha, &reviews) {
            Some(SignOff::ApprovedByMaintainer) => Approval::Maintainer,
            None => Approval::None,
        }
    }

    /// Returns whether a conversation in the `reviews` of pull request `number` is unresolved.
    fn reads_unresolved_threads(&self, number: u64, reviews: &[ForgejoReview]) -> Result<bool> {
        for review in reviews {
            if has_unresolved_conversation(&self.review_comments(number, review.id)?) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Returns the submitted reviews. Forgejo also lists a draft to its author and to administrators.
    fn reviews(&self, number: u64) -> Result<Vec<ForgejoReview>> {
        let reviews: Vec<ForgejoReview> =
            self.rest_pages(&format!("{}/pulls/{number}/reviews", self.encoded_repo()))?;
        Ok(reviews.into_iter().filter(|review| !review.is_draft()).collect())
    }

    /// Returns every inline comment of one review. Forgejo does not page this list, and has no list of a pull request's
    /// inline comments across reviews.
    fn review_comments(&self, number: u64, review_id: u64) -> Result<Vec<ForgejoReviewComment>> {
        self.rest_get(&format!("{}/pulls/{number}/reviews/{review_id}/comments", self.encoded_repo()))
    }

    fn pull_request_comments(&self, since: u64, number: u64) -> Result<Vec<(String, ForgejoCommentRow)>> {
        let mut comments = self.issue_thread_comments(since, CommentTarget::PullRequest(number))?;
        let web_page = self.web_page("pulls", number);
        for review in self.reviews(number)? {
            let submitted_at_epoch_secs = review.updated_at.as_deref().map_or(0, comment_epoch);
            for comment in self.review_comments(number, review.id)? {
                // Forgejo dates an inline comment from its draft, which nobody else sees before the review is submitted.
                let visible_at_epoch_secs = comment_epoch(&comment.created_at).max(submitted_at_epoch_secs);
                if visible_at_epoch_secs < since {
                    continue;
                }
                let mut view = comment.into_comment(CommentTarget::PullRequest(number), &web_page)?;
                view.comment.created_at_epoch_secs = visible_at_epoch_secs;
                comments.push((view.author, view.comment));
            }
            let Some(body) = review.body.as_deref().map(str::trim).filter(|body| !body.is_empty()) else {
                continue;
            };
            if submitted_at_epoch_secs < since {
                continue;
            }
            let row = ForgejoCommentRow {
                kind: CommentKind::Review,
                target: CommentTarget::PullRequest(number),
                id: review.id,
                body: body.to_owned(),
                url: web_page.clone(),
                created_at_epoch_secs: submitted_at_epoch_secs,
                location: None,
            };
            comments.push((review.user.map(|user| user.login).unwrap_or_default(), row));
        }
        Ok(comments)
    }

    fn issue_thread_comments(&self, since: u64, target: CommentTarget) -> Result<Vec<(String, ForgejoCommentRow)>> {
        let (number, web_page) = match target {
            CommentTarget::PullRequest(number) => (number, self.web_page("pulls", number)),
            CommentTarget::Issue(number) => (number, self.web_page("issues", number)),
        };
        let comments = self.raw_issue_comments(number)?;
        Ok(comments
            .into_iter()
            .filter(|comment| comment_epoch(&comment.created_at) >= since)
            .map(|comment| {
                let row = ForgejoCommentRow {
                    kind: CommentKind::Comment,
                    target,
                    id: comment.id,
                    body: comment.body.unwrap_or_default(),
                    url: comment.html_url.unwrap_or_else(|| web_page.clone()),
                    created_at_epoch_secs: comment_epoch(&comment.created_at),
                    location: None,
                };
                (comment.user.map(|user| user.login).unwrap_or_default(), row)
            })
            .collect())
    }
}

/// Returns the runs on commit `sha`, leaving out review triage, which judges the pull request rather than building it.
fn ci_runs_on<'a>(runs: &'a [ForgejoActionRun], sha: &str) -> Vec<&'a ForgejoActionRun> {
    runs.iter().filter(|run| run.commit_sha.as_deref() == Some(sha) && !run.is_triage_run()).collect()
}

/// Returns each workflow's newest run that passed, failed, or was cancelled, so a workflow that passed later cannot hide
/// another that did not.
fn newest_finished_per_workflow<'a>(runs: &[&'a ForgejoActionRun]) -> Vec<&'a ForgejoActionRun> {
    let mut newest: BTreeMap<Option<&str>, &ForgejoActionRun> = BTreeMap::new();
    for &run in runs.iter().filter(|run| run.conclusion().is_some()) {
        let seen = newest.entry(run.workflow_id.as_deref()).or_insert(run);
        if run.creation_order() > seen.creation_order() {
            *seen = run;
        }
    }
    newest.into_values().collect()
}

/// Returns the newest of the `finished` runs that failed, or else the newest that was cancelled, so a repair agent gets
/// the run whose jobs failed.
fn failed_run<'a>(finished: &[&'a ForgejoActionRun]) -> Option<&'a ForgejoActionRun> {
    let unsuccessful = finished.iter().copied().filter(|run| run.outcome() != Some(RunOutcome::Passed));
    unsuccessful.max_by_key(|run| (run.outcome() == Some(RunOutcome::Failed), run.creation_order()))
}

/// Returns a stable identifier for a branch protection, since Forgejo's protection carries no numeric ID.
pub(super) fn rule_id(rule: &str) -> u64 {
    rule.bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3))
}

fn merge_method(method: MergeMethod) -> &'static str {
    match method {
        MergeMethod::Merge => "merge",
        MergeMethod::Squash => "squash",
        MergeMethod::Rebase => "rebase",
    }
}

pub(super) fn mergeability(mergeable: Option<bool>) -> Mergeability {
    match mergeable {
        Some(true) => Mergeability::Clean,
        Some(false) => Mergeability::Conflicting,
        None => Mergeability::Unknown,
    }
}

/// Reports every check as one that anyone satisfies, since a Forgejo branch protection cannot name whose status it needs.
fn required_checks(protection: &ForgejoBranchProtection) -> Vec<RequiredCheck> {
    if !protection.enable_status_check {
        return Vec::new();
    }
    protection
        .status_check_contexts
        .iter()
        .map(|context| RequiredCheck { context: context.clone(), source: CheckSource::Anyone })
        .collect()
}

fn bypassers(protection: &ForgejoBranchProtection) -> Vec<Bypasser> {
    if protection.apply_to_admins == Some(true) { Vec::new() } else { vec![Bypasser::RepositoryAdmin] }
}

/// Returns whether a conversation in one review's `comments` is unresolved. Forgejo records the resolver on only one
/// comment of a conversation, so a reply without one can still belong to a resolved conversation.
fn has_unresolved_conversation(comments: &[ForgejoReviewComment]) -> bool {
    comments.iter().any(|comment| {
        !comments.iter().any(|other| other.resolver.is_some() && other.shares_conversation_with(comment))
    })
}

fn comment_epoch(created_at: &str) -> u64 {
    crate::http::parse_rfc3339_epoch_secs(created_at).unwrap_or(0)
}
