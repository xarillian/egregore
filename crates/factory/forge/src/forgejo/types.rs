//! Forgejo REST payloads, reduced to the fields the adapter reads.

use serde::Deserialize;

use egregore_factory_rules::ports::{
    CodeLocation, CommentKind, CommentTarget, CommitStatus, FinishedRun, PrReview, PullRequestOrigin, RunOutcome,
    StatusSource, StatusVerdict,
};
use egregore_factory_rules::triage::review_rules::TRIAGE_WORKFLOW_NAME;

use crate::http::forge_epoch_secs;

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ForgejoUser {
    pub(super) login: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ForgejoLabel {
    pub(super) id: u64,
    pub(super) name: String,
    #[serde(default)]
    pub(super) color: Option<String>,
    #[serde(default)]
    pub(super) description: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ForgejoRepository {
    #[serde(default)]
    pub(super) full_name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ForgejoIssue {
    pub(super) number: u64,
    pub(super) title: String,
    #[serde(default)]
    pub(super) body: Option<String>,
    pub(super) state: String,
    #[serde(default)]
    pub(super) labels: Vec<ForgejoLabel>,
    #[serde(default)]
    pub(super) assignees: Option<Vec<ForgejoUser>>,
    #[serde(default)]
    pub(super) user: Option<ForgejoUser>,
    pub(super) created_at: String,
    #[serde(default)]
    pub(super) closed_at: Option<String>,
    #[serde(default)]
    pub(super) html_url: Option<String>,
    #[serde(default)]
    pub(super) repository: Option<ForgejoRepository>,
    /// Set when the issue is a pull request, which Forgejo lists alongside issues.
    #[serde(default)]
    pub(super) pull_request: Option<serde_json::Value>,
}

impl ForgejoIssue {
    pub(super) fn label_names(&self) -> Vec<String> {
        self.labels.iter().map(|label| label.name.clone()).collect()
    }

    pub(super) fn assignee_logins(&self) -> Vec<String> {
        self.assignees.as_deref().unwrap_or_default().iter().map(|user| user.login.clone()).collect()
    }

    pub(super) fn is_closed(&self) -> bool {
        self.state.as_bytes() == b"closed"
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ForgejoPrBranch {
    #[serde(rename = "ref")]
    pub(super) branch: String,
    pub(super) sha: String,
    #[serde(default)]
    pub(super) repo_id: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub(super) struct ForgejoChangedFile {
    pub(super) additions: u64,
    pub(super) deletions: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ForgejoPullRequest {
    pub(super) number: u64,
    pub(super) title: String,
    #[serde(default)]
    pub(super) created_at: Option<String>,
    #[serde(default)]
    pub(super) body: Option<String>,
    pub(super) state: String,
    #[serde(default)]
    pub(super) merged: Option<bool>,
    #[serde(default)]
    pub(super) mergeable: Option<bool>,
    #[serde(default)]
    pub(super) merge_commit_sha: Option<String>,
    pub(super) head: ForgejoPrBranch,
    pub(super) base: ForgejoPrBranch,
    #[serde(default)]
    pub(super) labels: Vec<ForgejoLabel>,
    #[serde(default)]
    pub(super) user: Option<ForgejoUser>,
    #[serde(default)]
    pub(super) closed_at: Option<String>,
    #[serde(default)]
    pub(super) merged_at: Option<String>,
}

impl ForgejoPullRequest {
    pub(super) fn origin(&self) -> PullRequestOrigin {
        PullRequestOrigin::of_repositories(self.head.repo_id, self.base.repo_id)
    }

    pub(super) fn label_names(&self) -> Vec<String> {
        self.labels.iter().map(|label| label.name.clone()).collect()
    }

    pub(super) const fn is_merged(&self) -> bool {
        matches!(self.merged, Some(true))
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ForgejoReview {
    pub(super) id: u64,
    #[serde(default)]
    pub(super) user: Option<ForgejoUser>,
    #[serde(default)]
    pub(super) body: Option<String>,
    pub(super) state: String,
    #[serde(default)]
    pub(super) commit_id: Option<String>,
    /// When the review was submitted or last changed. Forgejo's `submitted_at` is when its author began the draft.
    #[serde(default)]
    pub(super) updated_at: Option<String>,
    #[serde(default)]
    pub(super) stale: Option<bool>,
    #[serde(default)]
    pub(super) dismissed: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ForgejoComment {
    pub(super) id: u64,
    #[serde(default)]
    pub(super) body: Option<String>,
    pub(super) created_at: String,
    #[serde(default)]
    pub(super) user: Option<ForgejoUser>,
    #[serde(default)]
    pub(super) html_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ForgejoReviewComment {
    pub(super) id: u64,
    #[serde(default)]
    pub(super) body: Option<String>,
    pub(super) created_at: String,
    #[serde(default)]
    pub(super) user: Option<ForgejoUser>,
    #[serde(default)]
    pub(super) path: Option<String>,
    #[serde(default)]
    pub(super) position: Option<i64>,
    /// Line on the old side of the diff, for a comment on a removed line.
    #[serde(default)]
    pub(super) original_position: Option<i64>,
    #[serde(default)]
    pub(super) resolver: Option<ForgejoUser>,
}

impl ForgejoReviewComment {
    /// Returns whether both comments sit on the same line, given that they belong to the same review. Forgejo groups a
    /// review's comments into conversations by line.
    pub(super) fn shares_conversation_with(&self, other: &Self) -> bool {
        self.path == other.path && self.position == other.position && self.original_position == other.original_position
    }

    pub(super) fn into_comment(
        self,
        target: CommentTarget,
        web_page: &str,
    ) -> Result<ForgejoCommentView, egregore_factory_rules::error::Error> {
        let created_at_epoch_secs = forge_epoch_secs(&format_args!("comment {}", self.id), &self.created_at)?;
        let line = self.position.and_then(|position| u64::try_from(position).ok());
        let location = self.path.map(|path| CodeLocation { path, line });
        Ok(ForgejoCommentView {
            author: self.user.map(|user| user.login).unwrap_or_default(),
            comment: ForgejoCommentRow {
                kind: CommentKind::Inline,
                target,
                id: self.id,
                body: self.body.unwrap_or_default(),
                url: format!("{web_page}#issuecomment-{}", self.id),
                created_at_epoch_secs,
                location,
            },
        })
    }
}

/// Author and normalized comment, before the forge resolves the author's write access.
#[derive(Debug, Clone)]
pub(super) struct ForgejoCommentView {
    pub(super) author: String,
    pub(super) comment: ForgejoCommentRow,
}

/// Normalized comment fields the adapter turns into a [`egregore_factory_rules::ports::ForgeComment`] once it knows whether the
/// author may write.
#[derive(Debug, Clone)]
pub(super) struct ForgejoCommentRow {
    pub(super) kind: CommentKind,
    pub(super) target: CommentTarget,
    pub(super) id: u64,
    pub(super) body: String,
    pub(super) url: String,
    pub(super) created_at_epoch_secs: u64,
    pub(super) location: Option<CodeLocation>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ForgejoTimeline {
    #[serde(rename = "type")]
    pub(super) kind: Option<String>,
    #[serde(default)]
    pub(super) user: Option<ForgejoUser>,
    #[serde(default)]
    pub(super) label: Option<ForgejoLabel>,
    #[serde(default)]
    pub(super) created_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ForgejoCombinedStatus {
    /// Null when the commit has no status.
    #[serde(default)]
    pub(super) statuses: Option<Vec<ForgejoCommitStatus>>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ForgejoCommitStatus {
    pub(super) id: u64,
    pub(super) status: String,
    #[serde(default)]
    pub(super) description: Option<String>,
    #[serde(default)]
    pub(super) target_url: Option<String>,
    #[serde(default)]
    pub(super) context: Option<String>,
    #[serde(default)]
    pub(super) creator: Option<ForgejoUser>,
    pub(super) created_at: String,
}

impl ForgejoCommitStatus {
    pub(super) fn context_matches(&self, context: &str) -> bool {
        self.context.as_deref() == Some(context)
    }

    pub(super) fn into_verdict(self) -> StatusVerdict {
        StatusVerdict {
            state: self.status,
            description: self.description.unwrap_or_default(),
            source: StatusSource::Forge(self.creator.map(|user| user.login)),
        }
    }

    pub(super) fn into_commit_status(mut self) -> Result<CommitStatus, egregore_factory_rules::error::Error> {
        let created_at_epoch_secs = forge_epoch_secs(&format_args!("status {}", self.id), &self.created_at)?;
        let target_url = self.target_url.take().unwrap_or_default();
        Ok(CommitStatus { verdict: self.into_verdict(), target_url, created_at_epoch_secs })
    }
}

impl ForgejoReview {
    /// Returns whether the author has yet to submit the review.
    pub(super) fn is_draft(&self) -> bool {
        self.state.eq_ignore_ascii_case("PENDING")
    }

    pub(super) fn into_pr_review(self) -> PrReview {
        // Name a comment and a review request first, because a push marks every review as stale, and neither of the two
        // replaces an approval.
        let state = match self.state.to_ascii_uppercase().as_str() {
            "COMMENT" => "COMMENTED".to_owned(),
            "REQUEST_REVIEW" => "PENDING".to_owned(),
            _ if self.dismissed == Some(true) => "DISMISSED".to_owned(),
            _ if self.stale == Some(true) => "STALE".to_owned(),
            state => state.to_owned(),
        };
        PrReview {
            author: self.user.map(|user| user.login).unwrap_or_default(),
            state,
            commit_id: self.commit_id.unwrap_or_default(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct ForgejoActionRuns {
    #[serde(default)]
    pub(super) workflow_runs: Vec<ForgejoActionRun>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ForgejoActionRun {
    pub(super) id: u64,
    #[serde(default)]
    pub(super) workflow_id: Option<String>,
    #[serde(default)]
    pub(super) title: Option<String>,
    #[serde(default)]
    pub(super) event: Option<String>,
    #[serde(default)]
    pub(super) commit_sha: Option<String>,
    pub(super) status: String,
    #[serde(default)]
    pub(super) created: Option<String>,
    #[serde(default)]
    pub(super) html_url: Option<String>,
    #[serde(default)]
    pub(super) event_payload: Option<String>,
}

impl ForgejoActionRun {
    pub(super) fn conclusion(&self) -> Option<&'static str> {
        match self.status.as_str() {
            "success" => Some("success"),
            "failure" => Some("failure"),
            "cancelled" | "canceled" => Some("cancelled"),
            _ => None,
        }
    }

    /// Returns whether the run passed or failed, and `None` when it ended another way or still runs.
    pub(super) fn outcome(&self) -> Option<RunOutcome> {
        match self.conclusion()? {
            "success" => Some(RunOutcome::Passed),
            "failure" => Some(RunOutcome::Failed),
            _ => None,
        }
    }

    /// Returns whether the run has yet to end. A skipped run has no [`Self::conclusion`] and is not active either.
    pub(super) fn is_active(&self) -> bool {
        matches!(self.status.as_str(), "waiting" | "running" | "blocked")
    }

    /// Returns the key that orders runs from oldest to newest. The ID orders runs created in the same second.
    pub(super) fn creation_order(&self) -> (u64, u64) {
        (self.created_epoch_secs(), self.id)
    }

    pub(super) fn created_epoch_secs(&self) -> u64 {
        self.created.as_deref().and_then(crate::http::parse_rfc3339_epoch_secs).unwrap_or(0)
    }

    /// Returns the run when it passed or failed, and `None` when it was cancelled or still runs. The run carries no start
    /// or end time, so its creation time stands for both.
    pub(super) fn finished_run(&self) -> Result<Option<FinishedRun>, egregore_factory_rules::error::Error> {
        let Some(outcome) = self.outcome() else {
            return Ok(None);
        };
        let Some(head_sha) = self.commit_sha.clone() else {
            return Err(egregore_factory_rules::error::Error::Forge(format!(
                "workflow run {} names no commit",
                self.id
            )));
        };
        let created = self.created.as_deref().unwrap_or_default();
        let created_at_epoch_secs = forge_epoch_secs(&format_args!("workflow run {}", self.id), created)?;
        Ok(Some(FinishedRun {
            outcome,
            head_sha,
            started_at_epoch_secs: created_at_epoch_secs,
            finished_at_epoch_secs: created_at_epoch_secs,
        }))
    }

    pub(super) fn is_triage_run(&self) -> bool {
        self.workflow_id.as_deref() == Some("egregore.yml") || self.title.as_deref() == Some(TRIAGE_WORKFLOW_NAME)
    }

    /// Returns the pull request number the run carries, when its payload names one.
    pub(super) fn pull_request_number(&self) -> Option<u64> {
        let payload: serde_json::Value = serde_json::from_str(self.event_payload.as_deref()?).ok()?;
        ["pull_request", "issue", "pull_request_review"]
            .into_iter()
            .find_map(|key| payload.get(key)?.get("number")?.as_u64())
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ForgejoSecret {
    pub(super) name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ForgejoBranchProtection {
    #[serde(default)]
    pub(super) branch_name: Option<String>,
    #[serde(default)]
    pub(super) rule_name: Option<String>,
    #[serde(default)]
    pub(super) enable_status_check: bool,
    #[serde(default)]
    pub(super) status_check_contexts: Vec<String>,
    #[serde(default)]
    pub(super) apply_to_admins: Option<bool>,
}

impl ForgejoBranchProtection {
    pub(super) fn matches_branch(&self, branch: &str) -> bool {
        self.branch_name.as_deref() == Some(branch) || self.rule_name.as_deref() == Some(branch)
    }

    /// Returns the name the branch protection API addresses this protection by.
    pub(super) fn rule(&self) -> Option<&str> {
        self.rule_name.as_deref().or(self.branch_name.as_deref())
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ForgejoCollaboratorPermission {
    pub(super) permission: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ForgejoCompare {
    #[serde(default)]
    pub(super) total_commits: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ForgejoBranch {
    pub(super) commit: ForgejoCommitId,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ForgejoCommitId {
    pub(super) id: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ForgejoCreatedPullRequest {
    pub(super) number: u64,
    pub(super) html_url: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ForgejoCreatedIssue {
    pub(super) number: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ForgejoContentEntry {
    pub(super) name: String,
}
