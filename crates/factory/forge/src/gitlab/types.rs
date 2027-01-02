use serde::Deserialize;

use egregore_factory_rules::daemon::Stage;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::labels::EgregoreLabel;

use super::relations::is_closed;
use crate::http::encode_path_segment;
use crate::offered_issue::OfferedIssue;
use egregore_factory_rules::ports::{
    CodeLocation, CommentKind, CommentTarget, CommitStatus, FinishedRun, Mergeability, PrReview, PullRequestOrigin,
    RunOutcome, StatusSource, StatusVerdict,
};
use egregore_factory_rules::triage::issue_rules::IssueType;
use egregore_factory_rules::triage::review_rules::REVIEW_TRIAGE;

/// Merge request or issue that GitLab notes sit on, by IID.
#[derive(Debug, Clone, Copy)]
pub(super) enum Noteable {
    MergeRequest(u64),
    Issue(u64),
}

impl Noteable {
    pub(super) fn path(self) -> String {
        match self {
            Self::MergeRequest(iid) => format!("merge_requests/{iid}"),
            Self::Issue(iid) => format!("issues/{iid}"),
        }
    }

    pub(super) const fn target(self) -> CommentTarget {
        match self {
            Self::MergeRequest(iid) => CommentTarget::PullRequest(iid),
            Self::Issue(iid) => CommentTarget::Issue(iid),
        }
    }
}

pub(super) fn map_pipeline_conclusion(status: &str) -> Option<String> {
    match status {
        "success" => Some("success".to_owned()),
        "failed" | "canceled" => Some("failure".to_owned()),
        _ => None,
    }
}

pub(super) fn infer_issue_type(labels: &[String], api_type: Option<&str>) -> Option<IssueType> {
    for label in labels {
        let stripped = label.strip_prefix("type::").or_else(|| label.strip_prefix("type:")).unwrap_or(label);
        let parsed = IssueType::from_name(stripped);
        if !matches!(parsed, IssueType::Other(_)) {
            return Some(parsed);
        }
    }
    api_type.filter(|t| !t.eq_ignore_ascii_case("issue")).map(IssueType::from_name)
}

pub(super) fn stage_from_label_name(label: &str) -> Option<Stage> {
    Stage::OPEN.into_iter().find(|stage| stage.label().map(EgregoreLabel::name) == Some(label))
}

pub(super) fn gitlab_stage_actor(stage: Stage, events: &[GitLabLabelEvent]) -> Option<String> {
    let target = stage.label()?.name();
    events
        .iter()
        .rev()
        .find(|event| event.action == "add" && event.label.as_ref().map(|l| l.name.as_str()) == Some(target))
        .and_then(|event| event.user.as_ref().map(|user| user.username.clone()))
}

pub(super) fn gitlab_previous_stage(current: Stage, labels: &[String], events: &[GitLabLabelEvent]) -> Option<Stage> {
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

pub(super) fn resolve_approval_reviews(
    head_sha: &str,
    approved_by: Vec<GitLabApprovalEntry>,
    versions: &[GitLabMrVersion],
    notes: &[GitLabNote],
) -> Vec<PrReview> {
    let latest_version_at = versions.first().and_then(|v| crate::http::parse_rfc3339_epoch_secs(&v.created_at));
    approved_by
        .into_iter()
        .map(|entry| {
            let username = entry.user.username;
            let commit_id = approval_commit_id(head_sha, &username, versions, latest_version_at, notes);
            PrReview { author: username, state: "APPROVED".to_owned(), commit_id }
        })
        .collect()
}

pub(super) fn approval_commit_id(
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
        .filter_map(|note| crate::http::parse_rfc3339_epoch_secs(&note.created_at))
        .max();
    match latest_approval_at {
        Some(approval_at) if approval_at >= latest_at => head_sha.to_owned(),
        Some(approval_at) => versions
            .iter()
            .find(|v| {
                v.head_commit_sha != head_sha
                    && crate::http::parse_rfc3339_epoch_secs(&v.created_at).is_some_and(|at| at <= approval_at)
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
pub(super) struct GitLabIssue {
    pub(super) iid: u64,
    pub(super) title: String,
    pub(super) description: Option<String>,
    pub(super) labels: Vec<String>,
    pub(super) issue_type: Option<String>,
    pub(super) state: Option<String>,
    pub(super) created_at: String,
}

impl GitLabIssue {
    pub(super) fn is_closed(&self) -> bool {
        self.state.as_deref().is_some_and(is_closed)
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabClosedIssue {
    pub(super) iid: u64,
    pub(super) closed_at: String,
    pub(super) labels: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabNote {
    pub(super) id: u64,
    pub(super) body: String,
    pub(super) created_at: String,
    #[serde(default)]
    pub(super) updated_at: Option<String>,
    pub(super) system: bool,
    pub(super) author: GitLabUser,
}

/// One file of a merge request's diff. GitLab leaves `diff` empty for a file that is too large to show.
#[derive(Debug, Deserialize)]
pub(super) struct GitLabFileDiff {
    pub(super) diff: String,
    #[serde(default)]
    collapsed: Option<bool>,
    #[serde(default)]
    too_large: Option<bool>,
}

impl GitLabFileDiff {
    pub(super) fn is_left_out(&self) -> bool {
        self.collapsed == Some(true) || self.too_large == Some(true)
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabDiscussion {
    pub(super) individual_note: bool,
    pub(super) notes: Vec<GitLabDiscussionNote>,
}

impl GitLabDiscussion {
    /// Returns the kind of a note in this discussion that sits on no diff line: a lone note is a plain comment.
    pub(super) const fn kind(&self) -> CommentKind {
        if self.individual_note { CommentKind::Comment } else { CommentKind::Discussion }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabDiscussionNote {
    pub(super) id: u64,
    #[serde(rename = "type")]
    pub(super) kind: Option<String>,
    pub(super) body: String,
    pub(super) created_at: String,
    pub(super) system: bool,
    pub(super) author: GitLabNoteAuthor,
    pub(super) position: Option<GitLabPosition>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabNoteAuthor {
    pub(super) id: u64,
    pub(super) username: String,
}

/// Where a `DiffNote` sits. A note on a removed line has only the old side.
#[derive(Debug, Deserialize)]
pub(super) struct GitLabPosition {
    pub(super) new_path: Option<String>,
    pub(super) new_line: Option<u64>,
    pub(super) old_path: Option<String>,
    pub(super) old_line: Option<u64>,
}

impl GitLabPosition {
    pub(super) fn into_location(self) -> Option<CodeLocation> {
        let path = self.new_path.or(self.old_path)?;
        Some(CodeLocation { path, line: self.new_line.or(self.old_line) })
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabMember {
    pub(super) access_level: u64,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabUser {
    pub(super) username: String,
    pub(super) bot: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabIssueLink {
    pub(super) iid: u64,
    pub(super) state: String,
    pub(super) link_type: String,
    #[serde(default)]
    pub(super) title: String,
    #[serde(default)]
    pub(super) labels: Vec<String>,
    pub(super) web_url: Option<String>,
    pub(super) references: Option<GitLabReferences>,
}

/// Ways GitLab writes an issue's reference; `full` is `group/project#12`.
#[derive(Debug, Deserialize)]
pub(super) struct GitLabReferences {
    pub(super) full: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabIssueIid {
    pub(super) iid: u64,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabOfferedIssue {
    labels: Vec<String>,
    author: Option<GitLabUser>,
}

impl GitLabOfferedIssue {
    /// Returns what the issue offers a filter, without the label of its stage: egregore moves that label, so a filter on it
    /// passes no issue at another stage.
    pub(super) fn offered(self) -> OfferedIssue {
        let is_stage = |label: &String| EgregoreLabel::STAGE_LABELS.iter().any(|stage| stage.name() == label);
        OfferedIssue {
            labels: self.labels.into_iter().filter(|label| !is_stage(label)).collect(),
            creator: self.author.map(|author| author.username),
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabIssueState {
    pub(super) iid: u64,
    pub(super) state: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabDiffRefs {
    pub(super) base_sha: Option<String>,
    pub(super) head_sha: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabMergeRequest {
    pub(super) iid: u64,
    pub(super) title: String,
    pub(super) description: Option<String>,
    pub(super) sha: String,
    pub(super) source_branch: String,
    pub(super) target_branch: String,
    pub(super) author: GitLabUser,
    #[serde(default)]
    pub(super) labels: Vec<String>,
    pub(super) diff_refs: Option<GitLabDiffRefs>,
    #[serde(default)]
    pub(super) merge_when_pipeline_succeeds: bool,
    pub(super) source_project_id: Option<u64>,
    pub(super) target_project_id: Option<u64>,
}

impl GitLabMergeRequest {
    pub(super) fn origin(&self) -> PullRequestOrigin {
        PullRequestOrigin::of_repositories(self.source_project_id, self.target_project_id)
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabMrSummary {
    pub(super) iid: u64,
    pub(super) state: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabBranchMr {
    pub(super) iid: u64,
    pub(super) state: String,
    pub(super) target_branch: String,
    pub(super) merge_commit_sha: Option<String>,
    pub(super) squash_commit_sha: Option<String>,
    pub(super) sha: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabOpenMr {
    pub(super) iid: u64,
    pub(super) title: String,
    #[serde(default)]
    pub(super) created_at: Option<String>,
    pub(super) sha: String,
    pub(super) source_branch: String,
    #[serde(default)]
    pub(super) target_branch: String,
    #[serde(default)]
    pub(super) labels: Vec<String>,
    pub(super) description: Option<String>,
    #[serde(default)]
    pub(super) has_conflicts: bool,
    #[serde(default)]
    pub(super) merge_status: Option<String>,
    #[serde(default)]
    pub(super) detailed_merge_status: Option<String>,
    pub(super) source_project_id: Option<u64>,
    pub(super) target_project_id: Option<u64>,
}

impl GitLabOpenMr {
    pub(super) fn mergeability(&self) -> Mergeability {
        match self.merge_status.as_deref() {
            None | Some("unchecked" | "checking" | "cannot_be_merged_recheck") => Mergeability::Unknown,
            Some(_) if self.has_conflicts => Mergeability::Conflicting,
            Some(_) if self.refused_for_the_maintainer() => Mergeability::Blocked,
            Some(_) => Mergeability::Clean,
        }
    }

    /// Returns whether GitLab would refuse the merge for a reason the daemon does not settle itself. A branch behind
    /// its target, CI, and unresolved threads are left out, since the daemon handles each of them on its own.
    pub(super) fn refused_for_the_maintainer(&self) -> bool {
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
pub(super) struct GitLabThread {
    pub(super) notes: Vec<GitLabThreadNote>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabThreadNote {
    #[serde(default)]
    pub(super) resolvable: bool,
    /// GitLab sends this only on a resolvable note.
    pub(super) resolved: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabBranch {
    pub(super) commit: GitLabCommitId,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabCommitId {
    pub(super) id: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabUpdatedMr {
    pub(super) iid: u64,
    pub(super) title: String,
    pub(super) state: String,
    pub(super) source_branch: String,
    #[serde(default)]
    pub(super) target_branch: String,
    #[serde(default)]
    pub(super) labels: Vec<String>,
    pub(super) merged_at: Option<String>,
    pub(super) closed_at: Option<String>,
    pub(super) description: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabCommitStatus {
    pub(super) id: u64,
    #[serde(default)]
    pub(super) name: String,
    pub(super) status: String,
    #[serde(default)]
    pub(super) allow_failure: bool,
    pub(super) description: Option<String>,
    pub(super) target_url: Option<String>,
    pub(super) created_at: String,
}

impl GitLabCommitStatus {
    pub(super) fn fails_its_pipeline(&self) -> bool {
        !self.allow_failure && matches!(self.status.as_str(), "failed" | "canceled")
    }

    pub(super) fn into_commit_status(self) -> Result<CommitStatus> {
        let created_at_epoch_secs =
            crate::http::forge_epoch_secs(&format_args!("status {}", self.id), &self.created_at)?;
        Ok(CommitStatus {
            verdict: StatusVerdict {
                state: self.status,
                description: self.description.unwrap_or_default(),
                source: StatusSource::Forge(None),
            },
            target_url: self.target_url.unwrap_or_default(),
            created_at_epoch_secs,
        })
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabCreatedMr {
    pub(super) iid: u64,
    pub(super) web_url: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabApprovals {
    #[serde(default)]
    pub(super) approved_by: Vec<GitLabApprovalEntry>,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabApprovalEntry {
    pub(super) user: GitLabUser,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabMrVersion {
    pub(super) head_commit_sha: String,
    pub(super) created_at: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabLabelName {
    pub(super) name: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabLabelEvent {
    pub(super) action: String,
    pub(super) label: Option<GitLabLabelName>,
    pub(super) user: Option<GitLabUser>,
    pub(super) created_at: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabPipeline {
    pub(super) id: u64,
    pub(super) sha: Option<String>,
    pub(super) status: String,
    pub(super) web_url: String,
    pub(super) created_at: String,
    pub(super) updated_at: Option<String>,
}

impl GitLabPipeline {
    /// Returns whether the pipeline passed or failed, and `None` when it ended another way or still runs.
    pub(super) fn outcome(&self) -> Option<RunOutcome> {
        match self.status.as_str() {
            "success" => Some(RunOutcome::Passed),
            "failed" => Some(RunOutcome::Failed),
            _ => None,
        }
    }

    /// Returns the pipeline's [`Self::outcome`], counting it as passed when a `Review triage` status is all that failed
    /// it. `jobs` are the pipeline's own, among which GitLab lists the statuses posted on the pipeline.
    pub(super) fn outcome_without_hold(&self, jobs: &[GitLabCommitStatus]) -> Option<RunOutcome> {
        let mut failed = jobs.iter().filter(|job| job.fails_its_pipeline()).peekable();
        let only_the_hold_failed = failed.peek().is_some() && failed.all(|job| job.name == REVIEW_TRIAGE);
        if only_the_hold_failed { self.outcome().map(|_| RunOutcome::Passed) } else { self.outcome() }
    }

    /// Returns whether the pipeline passed, failed, or was cancelled. One in `canceling` counts, since it can only end
    /// cancelled.
    pub(super) fn has_ended(&self) -> bool {
        matches!(self.status.as_str(), "success" | "failed" | "canceled" | "canceling")
    }

    /// Returns whether the pipeline can still end on its own. One that waits for a person, such as in `manual`, does not
    /// count.
    pub(super) fn is_active(&self) -> bool {
        matches!(
            self.status.as_str(),
            "created" | "waiting_for_resource" | "preparing" | "waiting_for_callback" | "pending" | "running"
        )
    }

    /// Returns when the pipeline last changed, which is when it ended for one that ended.
    pub(super) fn finished_at_epoch_secs(&self) -> Result<u64> {
        self.epoch_secs(self.updated_at.as_deref().unwrap_or(&self.created_at))
    }

    pub(super) fn commit(&self) -> Result<&str> {
        self.sha.as_deref().ok_or_else(|| Error::Forge(format!("pipeline {} names no commit", self.web_url)))
    }

    pub(super) fn finished_run(&self, sha: &str, outcome: RunOutcome) -> Result<FinishedRun> {
        Ok(FinishedRun {
            outcome,
            head_sha: sha.to_owned(),
            started_at_epoch_secs: self.epoch_secs(&self.created_at)?,
            finished_at_epoch_secs: self.finished_at_epoch_secs()?,
        })
    }

    fn epoch_secs(&self, at: &str) -> Result<u64> {
        crate::http::forge_epoch_secs(&format_args!("pipeline {}", self.web_url), at)
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct GitLabLabel {
    pub(super) name: String,
    pub(super) color: String,
    pub(super) description: Option<String>,
}

/// Returns the query for issues carrying `label`.
pub(super) fn label_query(label: &str) -> String {
    format!("labels={}", encode_path_segment(label))
}
