use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::offered_issue::OfferedIssue;
use crate::updated_issue::UpdatedIssue;
use egregore_factory_rules::config::MergeMethod;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::issue_status::IssueStatus;
use egregore_factory_rules::labels::EgregoreLabel;
use egregore_factory_rules::ports::{
    BranchRuleset, Bypasser, CheckSource, CiFailure, CodeLocation, CommentKind, CommentTarget, CommitStatus,
    FailedTriageRun, FinishedRun, ForgeComment, HeadCi, LabelActor, LabelChangeKind, Mergeability, PullRequestOrigin,
    RepoId, RequiredCheck, RunOutcome, StatusSource, StatusVerdict,
};
use egregore_factory_rules::stage::Stage;
use egregore_factory_rules::triage::lints::LINTS;
use egregore_factory_rules::triage::review_rules::{REVIEW_TRIAGE, TRIAGE_WORKFLOW_NAME};

/// GitHub's conclusion for a cancelled run or job, in the case that REST uses.
pub(super) const CANCELLED: &str = "cancelled";
/// Part of the annotation GitHub puts on a job that it cancelled for running past its `timeout-minutes`.
const TIMEOUT_ANNOTATION: &str = "exceeded the maximum execution time";

/// Comment fields every kind of GitHub comment shares.
pub(super) struct Posted {
    pub(super) id: u64,
    pub(super) user: Option<RestLogin>,
    pub(super) body: String,
    pub(super) url: String,
}

impl Posted {
    /// Returns the comment when it was created at or after `since` by a user GitHub still knows, its write access not
    /// yet resolved.
    pub(super) fn into_comment(
        self,
        kind: CommentKind,
        target: CommentTarget,
        created_at: &str,
        since: u64,
        location: Option<CodeLocation>,
    ) -> Result<Option<ForgeComment>> {
        let created_at_epoch_secs = crate::http::forge_epoch_secs(&format_args!("comment {}", self.url), created_at)?;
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

pub(super) fn parse_graphql_head_ci(commit: Option<&GraphQlPrHeadCommit>) -> Result<HeadCi> {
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
            run_id: failed.run_id,
            failed_at_epoch_secs,
            has_newer_run,
        }));
    }
    if has_newer_run || latest.is_empty() {
        return Ok(HeadCi::Unfinished);
    }
    let unsuccessful = latest.iter().filter(|run| !run.concluded("success")).max_by_key(|run| run.finished_at);
    match unsuccessful.and_then(|run| run.conclusion()) {
        Some(conclusion) => Ok(HeadCi::Other(conclusion.to_ascii_lowercase())),
        None => Ok(HeadCi::Passed),
    }
}

/// Workflow run on a pull request's head, read from its check suite.
pub(super) struct WorkflowSuite<'a> {
    pub(super) suite: &'a GraphQlCheckSuite,
    pub(super) workflow_name: &'a str,
    pub(super) url: &'a str,
    pub(super) run_id: Option<u64>,
    /// When the suite last changed, or `None` when the forge wrote an unreadable time.
    pub(super) finished_at: Option<u64>,
}

impl WorkflowSuite<'_> {
    pub(super) fn is_completed(&self) -> bool {
        self.suite.conclusion.is_some() && self.suite.status.eq_ignore_ascii_case("COMPLETED")
    }

    /// Returns the run's conclusion, or `cancelled` when the run succeeded although one of its jobs was cancelled.
    pub(super) fn conclusion(&self) -> Option<&str> {
        let conclusion = self.suite.conclusion.as_deref()?;
        let hides_a_cancelled_job = conclusion.eq_ignore_ascii_case("success") && self.suite.has_cancelled_job();
        Some(if hides_a_cancelled_job { CANCELLED } else { conclusion })
    }

    pub(super) fn concluded(&self, conclusion: &str) -> bool {
        self.conclusion().is_some_and(|seen| seen.eq_ignore_ascii_case(conclusion))
    }
}

/// Returns the head's workflow runs, leaving out `Review triage`, which judges the pull request rather than building it.
pub(super) fn workflow_suites(commit: &GraphQlPrHeadCommit) -> Vec<WorkflowSuite<'_>> {
    commit
        .check_suites
        .nodes
        .iter()
        .filter_map(|suite| {
            let run = suite.workflow_run.as_ref()?;
            let workflow_name = run.workflow.as_ref().map_or("CI", |wf| wf.name.as_str());
            let finished_at =
                crate::http::parse_rfc3339_epoch_secs(suite.updated_at.as_deref().unwrap_or(&suite.created_at));
            let judges_the_pull_request =
                [REVIEW_TRIAGE, TRIAGE_WORKFLOW_NAME].iter().any(|triage| workflow_name.eq_ignore_ascii_case(triage));
            (!judges_the_pull_request).then_some(WorkflowSuite {
                suite,
                workflow_name,
                url: run.url.as_str(),
                run_id: run.database_id,
                finished_at,
            })
        })
        .collect()
}

/// Returns each workflow's latest completed run, so a workflow that passed later cannot hide another that failed.
pub(super) fn latest_completed_per_workflow<'a>(suites: &'a [WorkflowSuite<'a>]) -> Vec<&'a WorkflowSuite<'a>> {
    let mut latest: BTreeMap<&str, &WorkflowSuite<'_>> = BTreeMap::new();
    for run in suites.iter().filter(|run| run.is_completed()) {
        let newer = latest.get(run.workflow_name).is_none_or(|seen| run.finished_at >= seen.finished_at);
        if newer {
            latest.insert(run.workflow_name, run);
        }
    }
    latest.into_values().collect()
}

pub(super) const fn rest_merge_method(method: MergeMethod) -> &'static str {
    match method {
        MergeMethod::Merge => "merge",
        MergeMethod::Squash => "squash",
        MergeMethod::Rebase => "rebase",
    }
}

pub(super) fn parse_mergeable(mergeable: Option<&str>) -> Mergeability {
    match mergeable {
        Some("MERGEABLE") => Mergeability::Clean,
        Some("CONFLICTING") => Mergeability::Conflicting,
        Some(_) | None => Mergeability::Unknown,
    }
}

pub(super) fn parse_graphql_review_triage(commit: &GraphQlPrHeadCommit) -> Option<StatusVerdict> {
    status_context(commit, REVIEW_TRIAGE).map(GraphQlStatusContext::verdict)
}

pub(super) fn parse_graphql_lints(commit: &GraphQlPrHeadCommit) -> Result<Option<CommitStatus>> {
    let Some(context) = status_context(commit, LINTS) else {
        return Ok(None);
    };
    let created_at = context.created_at.as_deref().unwrap_or("");
    let created_at_epoch_secs = crate::http::forge_epoch_secs(&format_args!("status {LINTS}"), created_at)?;
    Ok(Some(CommitStatus {
        verdict: context.verdict(),
        target_url: context.target_url.clone().unwrap_or_default(),
        created_at_epoch_secs,
    }))
}

fn status_context<'a>(commit: &'a GraphQlPrHeadCommit, name: &str) -> Option<&'a GraphQlStatusContext> {
    commit.status.as_ref()?.contexts.iter().find(|context| context.context == name)
}

impl GraphQlStatusContext {
    fn verdict(&self) -> StatusVerdict {
        StatusVerdict {
            state: self.state.to_ascii_lowercase(),
            description: self.description.clone().unwrap_or_default(),
            source: StatusSource::Forge(self.creator.clone().map(|actor| rest_login(Some(actor)))),
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlIssueData {
    pub(super) repository: Option<GraphQlRepository>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlRepository {
    pub(super) issue: Option<GraphQlIssue>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GraphQlIssue {
    pub(super) number: u64,
    pub(super) title: String,
    pub(super) body: Option<String>,
    pub(super) issue_type: Option<NamedNode>,
    pub(super) status: Option<NamedNode>,
    pub(super) labels: Nodes<NamedNode>,
    pub(super) blocked_by: Nodes<BlockerNode>,
    pub(super) comments: Nodes<GraphQlComment>,
}

#[derive(Debug, Deserialize)]
pub(super) struct Nodes<T> {
    pub(super) nodes: Vec<T>,
}

impl<T> Default for Nodes<T> {
    fn default() -> Self {
        Self { nodes: Vec::new() }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlViewerData {
    pub(super) viewer: GraphQlViewer,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlViewer {
    pub(super) login: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct NamedNode {
    pub(super) name: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct BlockerNode {
    pub(super) number: u64,
    pub(super) state: String,
    #[serde(default)]
    pub(super) repository: Option<BlockerRepository>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BlockerRepository {
    pub(super) name_with_owner: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GraphQlComment {
    pub(super) body: String,
    pub(super) created_at: String,
    pub(super) author: Option<GraphQlActor>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct GraphQlActor {
    #[serde(rename = "__typename")]
    pub(super) typename: Option<String>,
    pub(super) login: String,
}

impl GraphQlActor {
    /// Returns the actor as the `author:` qualifier of a search names it, which is `app/<login>` for a GitHub App.
    fn searched_author(self) -> String {
        if self.typename.as_deref() == Some("Bot") { format!("app/{}", self.login) } else { self.login }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct RestEnvironmentSecrets {
    pub(super) secrets: Vec<RestSecretName>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestSecretName {
    pub(super) name: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestIssueState {
    pub(super) number: u64,
    pub(super) state: String,
    /// Set when the number names a pull request, which GitHub serves under the same path.
    #[serde(default)]
    pub(super) pull_request: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestIssueComment {
    pub(super) id: u64,
    pub(super) body: String,
    #[serde(default)]
    pub(super) user: Option<RestLogin>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestPullRequest {
    pub(super) node_id: String,
    pub(super) number: u64,
    pub(super) title: String,
    pub(super) body: Option<String>,
    pub(super) head: RestGitRef,
    pub(super) base: RestGitRef,
    pub(super) user: RestLogin,
    pub(super) labels: Vec<NamedNode>,
    #[serde(default)]
    pub(super) auto_merge: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestPullRequestSize {
    pub(super) additions: u64,
    pub(super) deletions: u64,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestPrSummary {
    pub(super) number: u64,
    pub(super) state: String,
    pub(super) head: RestHeadSha,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestBranchName {
    #[serde(rename = "ref")]
    pub(super) ref_name: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestClosedPr {
    pub(super) number: u64,
    pub(super) title: String,
    pub(super) head: RestBranchName,
    pub(super) base: RestBranchName,
    #[serde(default)]
    pub(super) labels: Vec<NamedNode>,
    pub(super) merged_at: Option<String>,
    pub(super) closed_at: Option<String>,
    pub(super) updated_at: Option<String>,
    pub(super) body: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestConversationComment {
    pub(super) id: u64,
    pub(super) issue_url: String,
    pub(super) html_url: String,
    pub(super) body: String,
    pub(super) created_at: String,
    pub(super) user: Option<RestLogin>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestReviewComment {
    pub(super) id: u64,
    pub(super) pull_request_url: String,
    pub(super) html_url: String,
    pub(super) body: String,
    pub(super) created_at: String,
    pub(super) user: Option<RestLogin>,
    pub(super) path: String,
    pub(super) line: Option<u64>,
    pub(super) original_line: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestReviewBody {
    pub(super) id: u64,
    pub(super) html_url: String,
    pub(super) body: Option<String>,
    /// Absent on a pending review, which only its author sees.
    pub(super) submitted_at: Option<String>,
    pub(super) user: Option<RestLogin>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestPermission {
    pub(super) permission: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestCommitStatus {
    pub(super) context: String,
    pub(super) state: String,
    pub(super) description: Option<String>,
    pub(super) target_url: Option<String>,
    #[serde(default)]
    pub(super) creator: Option<RestLogin>,
    pub(super) created_at: String,
}

impl RestCommitStatus {
    pub(super) fn into_commit_status(self) -> Result<CommitStatus> {
        let created_at_epoch_secs =
            crate::http::forge_epoch_secs(&format_args!("status {}", self.context), &self.created_at)?;
        Ok(CommitStatus {
            verdict: StatusVerdict {
                state: self.state,
                description: self.description.unwrap_or_default(),
                source: StatusSource::Forge(self.creator.map(|actor| actor.login)),
            },
            target_url: self.target_url.unwrap_or_default(),
            created_at_epoch_secs,
        })
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct RestAuthenticatedUser {
    pub(super) login: String,
    #[serde(rename = "type", default)]
    pub(super) kind: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestHeadSha {
    pub(super) sha: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestGitRef {
    pub(super) sha: String,
    #[serde(rename = "ref")]
    pub(super) ref_name: String,
    /// `null` when the fork behind a pull request was deleted.
    #[serde(default)]
    pub(super) repo: Option<RestRepoId>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestRepoId {
    pub(super) id: u64,
}

impl RestPullRequest {
    pub(super) fn origin(&self) -> PullRequestOrigin {
        let id = |repo: &Option<RestRepoId>| repo.as_ref().map(|repo| repo.id);
        PullRequestOrigin::of_repositories(id(&self.head.repo), id(&self.base.repo))
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct RestLogin {
    pub(super) login: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestPrReview {
    pub(super) user: RestLogin,
    pub(super) state: String,
    pub(super) commit_id: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestIssueEvent {
    pub(super) event: String,
    pub(super) label: Option<NamedNode>,
    pub(super) actor: Option<RestLogin>,
    pub(super) created_at: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestTriageRuns {
    pub(super) workflow_runs: Vec<RestTriageRun>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestTriageRun {
    pub(super) id: u64,
    pub(super) html_url: String,
    pub(super) head_sha: String,
    pub(super) event: String,
    pub(super) display_title: String,
    pub(super) conclusion: Option<String>,
    pub(super) pull_requests: Vec<RestRunPullRequest>,
    pub(super) created_at: String,
}

impl RestTriageRun {
    pub(super) fn into_failed_run(self) -> Result<FailedTriageRun> {
        let created_at_epoch_secs =
            crate::http::forge_epoch_secs(&format_args!("triage run {}", self.html_url), &self.created_at)?;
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
pub(super) struct RestRunPullRequest {
    pub(super) number: u64,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestRunJobs {
    pub(super) jobs: Vec<RestRunJob>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestRunJob {
    pub(super) id: u64,
    #[serde(default)]
    pub(super) name: String,
    pub(super) conclusion: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestWorkflowRuns {
    pub(super) workflow_runs: Vec<RestWorkflowRun>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestWorkflowRun {
    pub(super) name: String,
    pub(super) html_url: String,
    pub(super) conclusion: Option<String>,
    pub(super) created_at: String,
    #[serde(default)]
    pub(super) check_suite_node_id: Option<String>,
}

impl RestWorkflowRun {
    /// Returns whether the run passed or failed, and `None` when it ended another way or still runs. A run that timed
    /// out or whose workflow file could not start counts as failed. GitHub can also conclude a run that timed out as
    /// `cancelled`, which only its jobs' annotations show.
    pub(super) fn outcome(&self) -> Option<RunOutcome> {
        match self.conclusion.as_deref()? {
            "success" => Some(RunOutcome::Passed),
            "failure" | "timed_out" | "startup_failure" => Some(RunOutcome::Failed),
            _ => None,
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct RestCreatedAt {
    pub(super) created_at: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestBranchRuns {
    pub(super) workflow_runs: Vec<RestBranchRun>,
}

/// Newest attempt of a workflow run, or an earlier one when read on its own.
#[derive(Debug, Deserialize)]
pub(super) struct RestBranchRun {
    pub(super) id: u64,
    pub(super) name: Option<String>,
    pub(super) html_url: String,
    pub(super) conclusion: Option<String>,
    pub(super) head_sha: String,
    pub(super) run_attempt: u64,
    pub(super) run_started_at: String,
    pub(super) updated_at: String,
    /// `null` when the fork behind the run was deleted.
    pub(super) head_repository: Option<RestRepoName>,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestRepoName {
    pub(super) full_name: String,
}

impl RestBranchRun {
    /// Returns whether the run's branch lives in `repo`, since a fork can use the same branch name.
    pub(super) fn is_from(&self, repo: &RepoId) -> bool {
        self.head_repository.as_ref().is_some_and(|head| head.full_name.eq_ignore_ascii_case(&repo.to_string()))
    }

    /// Returns the run when it passed or failed, and `None` when it ended another way or still runs.
    pub(super) fn finished_run(&self) -> Result<Option<FinishedRun>> {
        let outcome = match self.conclusion.as_deref() {
            Some("success") => RunOutcome::Passed,
            Some("failure") => RunOutcome::Failed,
            Some(_) | None => return Ok(None),
        };
        let run = format!("workflow run {}", self.html_url);
        Ok(Some(FinishedRun {
            outcome,
            head_sha: self.head_sha.clone(),
            started_at_epoch_secs: crate::http::forge_epoch_secs(&run, &self.run_started_at)?,
            finished_at_epoch_secs: crate::http::forge_epoch_secs(&run, &self.updated_at)?,
        }))
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct RestBranchRule {
    pub(super) ruleset_source_type: String,
    pub(super) ruleset_id: u64,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestRuleset {
    pub(super) id: u64,
    pub(super) name: String,
    pub(super) rules: Vec<RestRule>,
    /// Missing when the token cannot administer the repository.
    pub(super) bypass_actors: Option<Vec<RestBypassActor>>,
}

impl RestRuleset {
    pub(super) fn into_branch_ruleset(self) -> Result<BranchRuleset> {
        let bypass_actors = self.bypass_actors.ok_or_else(|| {
            Error::Forge(format!("ruleset `{}` hides its bypass actors; reading them needs admin access", self.name))
        })?;
        let mut required_checks = Vec::new();
        for rule in self.rules.iter().filter(|rule| rule.kind == super::REQUIRED_STATUS_CHECKS) {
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
pub(super) struct RestRule {
    #[serde(rename = "type")]
    pub(super) kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) parameters: Option<serde_json::Value>,
}

impl RestRule {
    pub(super) fn required_checks(&self) -> Result<Vec<RestRequiredCheck>> {
        let Some(checks) = self.parameters.as_ref().and_then(|p| p.get(super::REQUIRED_STATUS_CHECKS)) else {
            return Ok(Vec::new());
        };
        serde_json::from_value(checks.clone())
            .map_err(|err| Error::Forge(format!("invalid required status checks in a ruleset: {err}")))
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct RestRequiredCheck {
    pub(super) context: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) integration_id: Option<u64>,
}

impl From<&RequiredCheck> for RestRequiredCheck {
    fn from(check: &RequiredCheck) -> Self {
        let integration_id = match check.source {
            CheckSource::Anyone => None,
            CheckSource::ForgeCi => Some(super::GITHUB_ACTIONS_APP_ID),
            CheckSource::App(id) => Some(id),
        };
        Self { context: check.context.clone(), integration_id }
    }
}

impl From<RestRequiredCheck> for RequiredCheck {
    fn from(check: RestRequiredCheck) -> Self {
        let source = match check.integration_id {
            None => CheckSource::Anyone,
            Some(super::GITHUB_ACTIONS_APP_ID) => CheckSource::ForgeCi,
            Some(id) => CheckSource::App(id),
        };
        Self { context: check.context, source }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct RestBypassActor {
    pub(super) actor_id: Option<u64>,
    pub(super) actor_type: String,
    pub(super) bypass_mode: String,
}

impl RestBypassActor {
    /// Lets the admin role merge a pull request past the ruleset, without opening direct pushes to the branch.
    pub(super) fn repository_admin() -> Self {
        Self {
            actor_id: Some(super::REPOSITORY_ADMIN_ROLE_ID),
            actor_type: "RepositoryRole".to_owned(),
            bypass_mode: "pull_request".to_owned(),
        }
    }

    pub(super) fn is_repository_admin(&self) -> bool {
        self.actor_type == "RepositoryRole" && self.actor_id == Some(super::REPOSITORY_ADMIN_ROLE_ID)
    }

    pub(super) fn bypasser(&self) -> Bypasser {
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
pub(super) struct RestCreatedIssue {
    pub(super) number: u64,
    pub(super) node_id: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestBranchPullRequest {
    pub(super) number: u64,
    pub(super) state: String,
    pub(super) merged_at: Option<String>,
    pub(super) merge_commit_sha: Option<String>,
    pub(super) base: RestBranchName,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestCreatedPullRequest {
    pub(super) number: u64,
    pub(super) html_url: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlOpenIssuesData {
    pub(super) search: Page<GraphQlOpenIssue>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlIssueNumbersData {
    pub(super) search: Page<GraphQlIssueNumber>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Page<T> {
    pub(super) page_info: PageInfo,
    pub(super) nodes: Vec<T>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlIssueNumber {
    pub(super) number: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PageInfo {
    pub(super) has_next_page: bool,
    pub(super) end_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GraphQlOpenIssue {
    pub(super) number: u64,
    pub(super) title: String,
    pub(super) created_at: String,
    pub(super) issue_type: Option<NamedNode>,
    pub(super) status: Option<NamedNode>,
    pub(super) labels: Nodes<NamedNode>,
    pub(super) blocked_by: Nodes<BlockerNode>,
    #[serde(default)]
    pub(super) labeled: Nodes<GraphQlLabelEvent>,
    #[serde(default)]
    pub(super) unlabeled: Nodes<GraphQlLabelEvent>,
}

impl GraphQlOpenIssue {
    /// Returns the stage that the issue's status holds, or `None` when the daemon tracks no such status.
    pub(super) fn status_stage(&self) -> Option<Stage> {
        self.status.as_ref().and_then(|status| IssueStatus::from_name(&status.name)).and_then(IssueStatus::stage)
    }

    /// Returns the stage the issue is at. Triage leaves its label on an issue that it moves to Backlog.
    pub(super) fn stage(&self) -> Option<Stage> {
        let mut labels = self.labels.nodes.iter();
        let is_sent_back = labels.any(|label| label.name == EgregoreLabel::UnderSpecified.name());
        self.status_stage().or(is_sent_back.then_some(Stage::UnderSpecified))
    }
}

/// The issue one number names.
#[derive(Debug, Deserialize)]
pub(super) struct GraphQlNumberedIssueData {
    pub(super) repository: Option<GraphQlNumberedIssue>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlNumberedIssue {
    pub(super) issue: Option<GraphQlOpenIssue>,
}

/// Timeline `LabeledEvent` or `UnlabeledEvent`. Each kind comes in its own list, so removals never push the
/// application that marked an issue ready out of its window.
#[derive(Debug, Deserialize)]
pub(super) struct GraphQlLabelEvent {
    pub(super) label: Option<NamedNode>,
    pub(super) actor: Option<GraphQlActor>,
    #[serde(rename = "createdAt")]
    pub(super) created_at: String,
}

/// Returns who last applied and who last removed each label, and when, from `labeled` and `unlabeled` events each
/// listed oldest first, as the REST API names them.
///
/// # Errors
///
/// Returns an error if an event's time is unreadable.
pub(super) fn latest_label_actors(
    labeled: Vec<GraphQlLabelEvent>,
    unlabeled: Vec<GraphQlLabelEvent>,
) -> Result<Vec<LabelActor>> {
    let mut actors = latest_per_label(labeled, LabelChangeKind::Added)?;
    actors.extend(latest_per_label(unlabeled, LabelChangeKind::Removed)?);
    Ok(actors)
}

pub(super) fn latest_per_label(events: Vec<GraphQlLabelEvent>, change: LabelChangeKind) -> Result<Vec<LabelActor>> {
    let mut latest: Vec<LabelActor> = Vec::new();
    for event in events.into_iter().rev() {
        let Some(label) = event.label else {
            continue;
        };
        if latest.iter().any(|seen| seen.label == label.name) {
            continue;
        }
        let at_epoch_secs =
            crate::http::forge_epoch_secs(&format_args!("label event for {}", label.name), &event.created_at)?;
        latest.push(LabelActor { label: label.name, change, actor: rest_login(event.actor), at_epoch_secs });
    }
    Ok(latest)
}

/// Names `actor` as REST and workflow events do: GraphQL drops a bot's `[bot]` suffix, and a deleted account is
/// `ghost`.
pub(super) fn rest_login(actor: Option<GraphQlActor>) -> String {
    match actor {
        Some(GraphQlActor { typename, login }) if typename.as_deref() == Some("Bot") => format!("{login}[bot]"),
        Some(GraphQlActor { login, .. }) => login,
        None => "ghost".to_owned(),
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlUpdatedIssuesData {
    pub(super) repository: Option<GraphQlUpdatedIssuesRepository>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlUpdatedIssuesRepository {
    pub(super) issues: Page<UpdatedIssue>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlOfferedIssuesData {
    pub(super) repository: Option<GraphQlOfferedIssuesRepository>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlOfferedIssuesRepository {
    pub(super) issues: Page<GraphQlOfferedIssue>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlOfferedIssue {
    labels: Nodes<NamedNode>,
    author: Option<GraphQlActor>,
}

impl GraphQlOfferedIssue {
    pub(super) fn offered(self) -> OfferedIssue {
        OfferedIssue {
            labels: self.labels.nodes.into_iter().map(|label| label.name).collect(),
            creator: self.author.map(GraphQlActor::searched_author),
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlOpenPrsData {
    pub(super) repository: Option<GraphQlOpenPrsRepository>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GraphQlOpenPrsRepository {
    pub(super) pull_requests: Page<GraphQlOpenPr>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GraphQlOpenPr {
    pub(super) number: u64,
    pub(super) title: String,
    #[serde(default)]
    pub(super) created_at: Option<String>,
    #[serde(default)]
    pub(super) body: String,
    pub(super) head_ref_oid: String,
    pub(super) head_ref_name: String,
    pub(super) base_ref_name: String,
    #[serde(default)]
    pub(super) is_draft: bool,
    /// `MERGEABLE`, `CONFLICTING`, or `UNKNOWN`. Optional so that a response without it reads as unknown.
    #[serde(default)]
    pub(super) mergeable: Option<String>,
    #[serde(default)]
    pub(super) review_threads: GraphQlReviewThreads,
    pub(super) labels: Nodes<NamedNode>,
    #[serde(default)]
    pub(super) labeled: Nodes<GraphQlLabelEvent>,
    #[serde(default)]
    pub(super) unlabeled: Nodes<GraphQlLabelEvent>,
    pub(super) commits: Nodes<GraphQlCommitNode>,
    /// Optional so that a response without it reads as a fork, which gets no agent.
    #[serde(default)]
    pub(super) is_cross_repository: Option<bool>,
}

impl GraphQlOpenPr {
    pub(super) fn origin(&self) -> PullRequestOrigin {
        if self.is_cross_repository == Some(false) {
            PullRequestOrigin::SameRepository
        } else {
            PullRequestOrigin::Fork
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GraphQlReviewThreads {
    pub(super) total_count: usize,
    pub(super) nodes: Vec<GraphQlReviewThread>,
}

impl GraphQlReviewThreads {
    /// Counts a thread beyond the first page as unresolved, since nothing read says otherwise.
    pub(super) fn has_unresolved(&self) -> bool {
        self.total_count > self.nodes.len() || self.nodes.iter().any(|thread| !thread.is_resolved)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GraphQlReviewThread {
    pub(super) is_resolved: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestBranchHead {
    pub(super) commit: RestCommitSha,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestCommitSha {
    pub(super) sha: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct RestComparison {
    pub(super) behind_by: u64,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlCommitNode {
    pub(super) commit: GraphQlPrHeadCommit,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GraphQlPrHeadCommit {
    pub(super) status: Option<GraphQlCommitStatus>,
    #[serde(default)]
    pub(super) check_suites: Nodes<GraphQlCheckSuite>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlCommitStatus {
    pub(super) contexts: Vec<GraphQlStatusContext>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GraphQlStatusContext {
    pub(super) context: String,
    pub(super) state: String,
    pub(super) description: Option<String>,
    #[serde(default)]
    pub(super) target_url: Option<String>,
    #[serde(default)]
    pub(super) created_at: Option<String>,
    #[serde(default)]
    pub(super) creator: Option<GraphQlActor>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GraphQlCheckSuite {
    #[serde(default)]
    pub(super) status: String,
    pub(super) conclusion: Option<String>,
    pub(super) created_at: String,
    pub(super) updated_at: Option<String>,
    pub(super) workflow_run: Option<GraphQlWorkflowRun>,
    /// Jobs of the run's newest attempt. The schema allows `null` here.
    #[serde(default)]
    pub(super) check_runs: Option<Nodes<GraphQlCheckRun>>,
}

impl GraphQlCheckSuite {
    fn has_cancelled_job(&self) -> bool {
        self.check_runs.iter().flat_map(|jobs| &jobs.nodes).any(GraphQlCheckRun::is_cancelled)
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlCheckRun {
    pub(super) conclusion: Option<String>,
    /// Read only for the runs of the default branch.
    #[serde(default)]
    pub(super) annotations: Option<Nodes<GraphQlAnnotation>>,
}

impl GraphQlCheckRun {
    fn is_cancelled(&self) -> bool {
        self.conclusion.as_deref().is_some_and(|conclusion| conclusion.eq_ignore_ascii_case(CANCELLED))
    }

    fn timed_out(&self) -> bool {
        let mut messages = self.annotations.iter().flat_map(|annotations| &annotations.nodes).map(|note| &note.message);
        self.is_cancelled() && messages.any(|message| message.contains(TIMEOUT_ANNOTATION))
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlAnnotation {
    #[serde(default)]
    pub(super) message: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlCheckSuitesData {
    /// `null` for a suite that GitHub no longer has.
    pub(super) nodes: Vec<Option<GraphQlSuiteJobs>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GraphQlSuiteJobs {
    pub(super) id: String,
    pub(super) check_runs: Option<Nodes<GraphQlCheckRun>>,
}

impl GraphQlSuiteJobs {
    pub(super) fn has_timed_out_job(&self) -> bool {
        self.check_runs.iter().flat_map(|jobs| &jobs.nodes).any(GraphQlCheckRun::timed_out)
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct GraphQlWorkflowRun {
    #[serde(rename = "databaseId", default)]
    pub(super) database_id: Option<u64>,
    pub(super) url: String,
    pub(super) workflow: Option<NamedNode>,
}
