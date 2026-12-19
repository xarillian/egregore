use std::collections::BTreeMap;

use egregore_factory_rules::config::MergeMethod;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::labels::LabelSpec;
use egregore_factory_rules::ports::{
    AuthenticatedActor, BranchPullRequest, BranchPullRequestState, BranchRuleset, CiRun, ClosedPullRequest, CodeForge,
    CommitStatus, CommitStatusRequest, CreatedPullRequest, FailedTriageRun, ForgeComment, HeadGuarded, IssueEvent,
    JOB_LOG_TAIL_MAX_CHARS, JobLog, Mergeability, OpenPullRequest, PrReview, PullRequest, PullRequestBranchState,
    PullRequestDraft, RemoteLabel, RepoId, RequiredCheck, WatchedTargets,
};
use egregore_factory_rules::triage::review_rules::CheckConclusion;

use super::types::*;
use super::*;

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
        let encoded = crate::http::encode_path_segment(branch);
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

    fn failed_job_logs(&self, run_id: u64) -> Result<Vec<JobLog>> {
        let jobs_path = format!("{}/actions/runs/{run_id}/jobs?per_page=100", self.repo_path());
        let jobs: RestRunJobs = self.rest_json("GET", &jobs_path, Option::<&()>::None)?;
        let mut logs = Vec::new();
        for job in jobs.jobs {
            if !matches!(job.conclusion.as_deref(), Some("failure" | "timed_out")) {
                continue;
            }
            let log_path = format!("{}/actions/jobs/{}/logs", self.repo_path(), job.id);
            let raw = self
                .rest_get_text_optional(&log_path)?
                .ok_or_else(|| Error::Forge(format!("job {} has no log", job.name)))?;
            logs.push(JobLog { job_name: job.name, tail: job_log::tail(&raw, JOB_LOG_TAIL_MAX_CHARS) });
        }
        Ok(logs)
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
        let Some(pr) = crate::http::open_or_newest(prs, |pr| pr.state == "open") else {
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
        let path = format!("{}/branches/{}", self.repo_path(), crate::http::encode_path_segment(branch));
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
                              workflowRun { databaseId url workflow { name } }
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
                approval: egregore_factory_rules::ports::Approval::None,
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
            comment.author_can_write =
                crate::http::cached(&mut access, &comment.author, |login| self.can_write(login))?;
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
                let closed_at = pr.closed_at.as_deref().and_then(crate::http::parse_rfc3339_epoch_secs)?;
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
        let encoded = crate::http::encode_path_segment(branch);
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

    fn create_merge_rule(&self, name: &str, branch: &str, check: &RequiredCheck) -> Result<String> {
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
        Ok(name.to_owned())
    }

    fn environment_secret_names(&self, environment: &str) -> Result<Option<Vec<String>>> {
        let encoded = crate::http::encode_path_segment(environment);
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
        let encoded = crate::http::encode_path_segment(&spec.name);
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
