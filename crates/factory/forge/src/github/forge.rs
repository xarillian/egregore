use std::collections::BTreeMap;

use egregore_contracts::work::LinesChanged;
use egregore_factory_rules::config::MergeMethod;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::labels::LabelSpec;
use egregore_factory_rules::ports::{
    AuthenticatedActor, BranchPullRequest, BranchPullRequestState, BranchRuleset, CiRun, ClosedPullRequest, CodeForge,
    CommitStatus, CommitStatusRequest, CreatedPullRequest, FailedTriageRun, FinishedRun, ForgeComment, HeadGuarded,
    IssueEvent, JOB_LOG_TAIL_MAX_CHARS, JobLog, Mergeability, OpenPullRequest, PrReview, PullRequest, PullRequestDraft,
    RemoteLabel, RepoId, ReportComment, RequiredCheck, RunOutcome, WatchedTargets,
};

use super::types::*;
use super::*;
use crate::http::opened_at;

/// How every App installation token starts. A daemon hands one to the commands that run beside it, and GitHub refuses it
/// on `GET /user`.
const INSTALLATION_TOKEN_PREFIX: &str = "ghs_";

impl CodeForge for GitHubAdapter {
    fn repo_id(&self) -> &RepoId {
        &self.repo
    }

    fn authenticated_actor(&self) -> Result<AuthenticatedActor> {
        match &self.auth {
            GitHubAuth::App(provider) => Ok(AuthenticatedActor { login: provider.bot_login()?, is_bot: true }),
            GitHubAuth::Static(token) if token.starts_with(INSTALLATION_TOKEN_PREFIX) => {
                let data: GraphQlViewerData = self.graphql("query { viewer { login } }", &serde_json::json!({}))?;
                Ok(AuthenticatedActor { login: data.viewer.login, is_bot: true })
            }
            GitHubAuth::Static(_) => {
                let user: RestAuthenticatedUser = self.rest_get("/user")?;
                Ok(AuthenticatedActor { login: user.login, is_bot: user.kind.eq_ignore_ascii_case("Bot") })
            }
        }
    }

    fn comment_on_pull_request(&self, number: u64, body: &str) -> Result<()> {
        self.post_comment(number, body)
    }

    fn report_comments(&self, number: u64, opening: &str) -> Result<Vec<ReportComment>> {
        let comments: Vec<RestIssueComment> = self.rest_pages(&format!("{}/comments", self.issue_path(number)))?;
        Ok(comments
            .into_iter()
            .filter(|comment| comment.body.starts_with(opening))
            .filter_map(|comment| {
                comment.user.map(|user| ReportComment { id: comment.id, author: user.login, body: comment.body })
            })
            .collect())
    }

    fn edit_pull_request_comment(&self, _number: u64, comment_id: u64, body: &str) -> Result<()> {
        self.edit_comment(comment_id, body)
    }

    fn pull_request_url(&self, number: u64) -> String {
        let web = match self.rest_base_url.as_str() {
            DEFAULT_REST_URL => "https://github.com",
            enterprise => enterprise.strip_suffix("/api/v3").unwrap_or(enterprise),
        };
        format!("{web}/{}/pull/{number}", self.repo)
    }

    fn get_pull_request(&self, number: u64) -> Result<PullRequest> {
        let path = format!("{}/pulls/{number}", self.repo_path());
        let raw: RestPullRequest = self.rest_get(&path)?;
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

    fn pull_request_size(&self, number: u64) -> Result<Option<LinesChanged>> {
        let raw: RestPullRequestSize = self.rest_get(&format!("{}/pulls/{number}", self.repo_path()))?;
        Ok(Some(LinesChanged { added: raw.additions, removed: raw.deletions }))
    }

    fn find_open_pr_for_commit(&self, sha: &str) -> Result<Option<u64>> {
        let commit_path = format!("{}/commits/{sha}/pulls", self.repo_path());
        let associated: Result<Vec<RestPrSummary>> = self.rest_get(&commit_path);
        if let Ok(prs) = associated
            && let Some(found) = prs.into_iter().find(|pr| pr.state == "open" && pr.head.sha == sha)
        {
            return Ok(Some(found.number));
        }

        let open_path = format!("{}/pulls?state=open&per_page=100", self.repo_path());
        let open_prs: Vec<RestPrSummary> = self.rest_get(&open_path)?;
        Ok(open_prs.into_iter().find(|pr| pr.head.sha == sha).map(|pr| pr.number))
    }

    fn dispatch_review_triage(&self, _number: u64, _head_sha: &str, _default_branch: &str) -> Result<()> {
        Err(Error::Forge("GitHub starts review triage from its own workflow events".to_owned()))
    }

    fn list_pr_reviews(&self, number: u64) -> Result<Vec<PrReview>> {
        let path = format!("{}/pulls/{number}/reviews?per_page=100", self.repo_path());
        let raw: Vec<RestPrReview> = self.rest_get(&path)?;
        Ok(raw.into_iter().map(|r| PrReview { author: r.user.login, state: r.state, commit_id: r.commit_id }).collect())
    }

    fn approve_pull_request(&self, number: u64, head_sha: &str) -> Result<HeadGuarded> {
        let path = format!("{}/pulls/{number}/reviews", self.repo_path());
        let payload = serde_json::json!({ "commit_id": head_sha, "event": "APPROVE" });
        let _: serde_json::Value = self.rest_json("POST", &path, Some(&payload))?;
        Ok(HeadGuarded::Applied)
    }

    fn list_issue_events(&self, number: u64) -> Result<Vec<IssueEvent>> {
        let path = format!("{}/issues/{number}/events?per_page=100", self.repo_path());
        let raw: Vec<RestIssueEvent> = self.rest_get(&path)?;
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
        let runs = self.pull_request_runs(sha)?;
        Ok(runs
            .into_iter()
            .find(|run| run.name == "CI")
            .map(|run| CiRun { conclusion: run.conclusion, created_at: run.created_at }))
    }

    /// Reads the oldest run of any workflow, since the label itself can start a newer one.
    fn head_pushed_by(&self, sha: &str) -> Result<Option<String>> {
        Ok(self.pull_request_runs(sha)?.into_iter().map(|run| run.created_at).min())
    }

    /// Reads a hundred runs, because the page holds every workflow's runs and a failed `CI` run must not fall off it
    /// behind cancelled ones.
    fn default_branch_failure(&self, branch: &str) -> Result<Option<String>> {
        let encoded = crate::http::encode_path_segment(branch);
        let path = format!("{}/actions/runs?branch={encoded}&per_page=100", self.repo_path());
        let raw: RestWorkflowRuns = self.rest_get(&path)?;
        let ci_runs: Vec<_> = raw.workflow_runs.into_iter().filter(|run| run.name == "CI").collect();
        let judged = ci_runs.iter().position(|run| run.outcome().is_some());
        let (newer, judged_on) = ci_runs.split_at(judged.unwrap_or(ci_runs.len()));
        if let Some(timed_out) = self.newest_timed_out(newer)? {
            return Ok(Some(timed_out.html_url.clone()));
        }
        let failed = judged_on.first().filter(|run| run.outcome() == Some(RunOutcome::Failed));
        Ok(failed.map(|run| run.html_url.clone()))
    }

    /// Reads the runs on the head branch since the pull request opened, because a branch name can be reused after an
    /// earlier pull request closed.
    fn finished_workflow_runs(&self, pr: &OpenPullRequest, workflow_name: &str) -> Result<Vec<FinishedRun>> {
        let opened: RestCreatedAt = self.rest_get(&format!("{}/pulls/{}", self.repo_path(), pr.number))?;
        let branch = crate::http::encode_path_segment(&pr.head_ref);
        let since = crate::http::encode_path_segment(&format!(">={}", opened.created_at));
        let path = format!("{}/actions/runs?branch={branch}&created={since}&per_page=100", self.repo_path());
        let raw: RestBranchRuns = self.rest_get(&path)?;
        let own = raw.workflow_runs.into_iter();
        let own = own.filter(|run| run.name.as_deref() == Some(workflow_name) && run.is_from(&self.repo));
        let mut finished = Vec::new();
        for run in own {
            // A re-run replaces the result and times of the attempts before it, so read those on their own.
            for attempt in 1..run.run_attempt {
                let path = format!("{}/actions/runs/{}/attempts/{attempt}", self.repo_path(), run.id);
                finished.extend(self.rest_get::<RestBranchRun>(&path)?.finished_run()?);
            }
            finished.extend(run.finished_run()?);
        }
        Ok(finished)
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
        let jobs: RestRunJobs = self.rest_get(&jobs_path)?;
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
        let path = format!("{}/pulls/{number}", self.repo_path());
        let payload = serde_json::json!({ "base": base });
        let _: serde_json::Value = self.rest_json("PATCH", &path, Some(&payload))?;
        Ok(())
    }

    fn default_branch(&self) -> Result<String> {
        self.rest_get::<crate::http::Repository>(&self.repo_path())?.into_default_branch(&self.repo)
    }

    fn branch_head_sha(&self, branch: &str) -> Result<String> {
        let path = format!("{}/branches/{}", self.repo_path(), crate::http::encode_path_segment(branch));
        let branch: RestBranchHead = self.rest_get(&path)?;
        Ok(branch.commit.sha)
    }

    fn contains_commit(&self, descendant: &str, ancestor: &str) -> Result<bool> {
        let path = format!("{}/compare/{ancestor}...{descendant}", self.repo_path());
        let comparison: RestComparison = self.rest_get(&path)?;
        Ok(comparison.behind_by == 0)
    }

    fn merge_pull_request(&self, number: u64, head_sha: &str, method: MergeMethod) -> Result<HeadGuarded> {
        let path = format!("{}/pulls/{number}/merge", self.repo_path());
        let payload = serde_json::json!({ "sha": head_sha, "merge_method": rest_merge_method(method) });
        self.put_head_guarded(&path, &payload, Some(409))
    }

    fn update_pull_request_branch(&self, number: u64, expected_head_sha: &str) -> Result<HeadGuarded> {
        let path = format!("{}/pulls/{number}/update-branch", self.repo_path());
        let payload = serde_json::json!({ "expected_head_sha": expected_head_sha });
        self.put_head_guarded(&path, &payload, Some(422))
    }

    fn list_open_pull_requests(&self) -> Result<Vec<OpenPullRequest>> {
        let query = r"
            query($owner: String!, $name: String!, $after: String) {
              repository(owner: $owner, name: $name) {
                pullRequests(first: 25, states: OPEN, after: $after) {
                  pageInfo { hasNextPage endCursor }
                  nodes {
                    number
                    title
                    createdAt
                    body
                    headRefOid
                    headRefName
                    baseRefName
                    isDraft
                    isCrossRepository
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
                          status {
                            contexts { context state description targetUrl createdAt creator { __typename login } }
                          }
                          checkSuites(last: 20) {
                            nodes {
                              status
                              conclusion
                              createdAt
                              updatedAt
                              workflowRun { databaseId url workflow { name } }
                              checkRuns(first: 100, filterBy: { checkType: LATEST }) { nodes { conclusion } }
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
        let nodes = self.graphql_pages(query, variables, |data: GraphQlOpenPrsData| {
            data.repository.map(|repository| repository.pull_requests).ok_or_else(|| self.repository_not_found())
        })?;

        let mut out = Vec::with_capacity(nodes.len());
        for pr in nodes {
            let origin = pr.origin();
            let head_commit = pr.commits.nodes.into_iter().next().map(|n| n.commit);
            let ci = parse_graphql_head_ci(head_commit.as_ref())?;
            let review_triage = head_commit.as_ref().and_then(parse_graphql_review_triage);
            let lints = head_commit.as_ref().map(parse_graphql_lints).transpose()?.flatten();
            let unresolved_threads = pr.review_threads.has_unresolved();
            out.push(OpenPullRequest {
                number: pr.number,
                approval: egregore_factory_rules::ports::Approval::None,
                title: pr.title,
                opened_at: opened_at(pr.number, pr.created_at.as_deref())?,
                head_sha: pr.head_ref_oid,
                head_ref: pr.head_ref_name,
                base_ref: pr.base_ref_name,
                labels: pr.labels.nodes.into_iter().map(|l| l.name).collect(),
                ci,
                review_triage,
                lints,
                body: pr.body,
                label_actors: latest_label_actors(pr.labeled.nodes, pr.unlabeled.nodes)?,
                mergeable: if pr.is_draft { Mergeability::Blocked } else { parse_mergeable(pr.mergeable.as_deref()) },
                origin,
                unresolved_threads,
            });
        }
        Ok(out)
    }

    fn has_unresolved_threads(&self, pr: &OpenPullRequest) -> Result<bool> {
        Ok(pr.unresolved_threads)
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
        let path = format!("{}/commits/{sha}/statuses?per_page=100", self.repo_path());
        let statuses: Vec<RestCommitStatus> = self.rest_get(&path)?;
        statuses
            .into_iter()
            .find(|status| status.context == context)
            .map(RestCommitStatus::into_commit_status)
            .transpose()
    }

    fn list_closed_pull_requests(&self, since: u64) -> Result<Vec<ClosedPullRequest>> {
        let path = format!("{}/pulls?state=closed&sort=updated&direction=desc", self.repo_path());
        let updated_before = |pr: &RestClosedPr| {
            pr.updated_at.as_deref().and_then(crate::http::parse_rfc3339_epoch_secs).is_some_and(|at| at < since)
        };
        let page_size = crate::http::PAGE_SIZE;
        let read_page = |paged: &str| self.rest_get(paged);
        let closed = crate::http::read_pages_until(&path, "per_page", page_size, read_page, updated_before)?;
        Ok(closed
            .into_iter()
            .filter_map(|pr| {
                let closed_at = pr.closed_at.as_deref().and_then(crate::http::parse_rfc3339_epoch_secs)?;
                (closed_at >= since).then(|| ClosedPullRequest {
                    number: pr.number,
                    title: pr.title,
                    url: self.pull_request_url(pr.number),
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
        let path = format!("{}/pulls", self.repo_path());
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
        let path = format!("{}/statuses/{}", self.repo_path(), request.sha);
        let payload = serde_json::json!({
            "state": request.state.as_str(),
            "context": request.context,
            "target_url": Some(&request.target_url).filter(|url| !url.is_empty()),
            "description": request.description,
        });
        let _: serde_json::Value = self.rest_json("POST", &path, Some(&payload))?;
        Ok(())
    }

    fn branch_rulesets(&self, branch: &str) -> Result<Vec<BranchRuleset>> {
        let encoded = crate::http::encode_path_segment(branch);
        let path = format!("{}/rules/branches/{encoded}?per_page=100", self.repo_path());
        let rules: Vec<RestBranchRule> = self.rest_get(&path)?;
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
        let path = format!("{}/rulesets/{ruleset_id}", self.repo_path());
        let payload = serde_json::json!({ "rules": ruleset.rules, "bypass_actors": bypass_actors });
        let _: serde_json::Value = self.rest_json("PUT", &path, Some(&payload))?;
        Ok(())
    }

    fn create_merge_rule(&self, name: &str, branch: &str, check: &RequiredCheck) -> Result<String> {
        let mut rules = Vec::new();
        require_check(&mut rules, check)?;
        let path = format!("{}/rulesets", self.repo_path());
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
        let path = format!("{}/environments/{encoded}/secrets?per_page=100", self.repo_path());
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
        let path = format!("{}/labels?per_page=100", self.repo_path());
        self.rest_get(&path)
    }

    fn create_label(&self, spec: LabelSpec) -> Result<()> {
        let path = format!("{}/labels", self.repo_path());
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
        let path = format!("{}/labels/{encoded}", self.repo_path());
        let payload = serde_json::json!({
            "new_name": spec.name,
            "color": spec.color,
            "description": spec.description,
        });
        let _: serde_json::Value = self.rest_json("PATCH", &path, Some(&payload))?;
        Ok(())
    }
}
