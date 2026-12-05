//! Domain port traits and transfer types decoupling orchestration from trackers, forges, and classifiers.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{AutoMergeMode, TrackerKind};
use crate::error::{Error, Result};
use crate::labels::LabelSpec;
use crate::triage::issue_rules::IssueType;
use crate::triage::review_rules::HoldReason;

/// Validated `owner/repo` identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RepoId {
    pub owner: String,
    pub name: String,
}

impl RepoId {
    /// Parses a repository slug of the form `owner/repo`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if the slug is not two non-empty segments without whitespace.
    pub fn parse(slug: &str) -> Result<Self> {
        let Some((owner, name)) = slug.split_once('/') else {
            return Err(Error::Validation(format!("repository must be `owner/repo`, got `{slug}`")));
        };
        if owner.is_empty()
            || name.is_empty()
            || name.contains('/')
            || owner.chars().any(char::is_whitespace)
            || name.chars().any(char::is_whitespace)
        {
            return Err(Error::Validation(format!("invalid repository slug `{slug}`")));
        }
        Ok(Self { owner: owner.to_owned(), name: name.to_owned() })
    }
}

impl fmt::Display for RepoId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

/// Issue identifier across supported trackers.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum IssueId {
    GitHub(u64),
    Linear(String),
}

impl IssueId {
    /// Parses an issue identifier according to `tracker_kind`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `raw` does not match the tracker's format.
    pub fn parse_for_tracker(raw: &str, tracker_kind: TrackerKind) -> Result<Self> {
        let trimmed = raw.trim();
        match tracker_kind {
            TrackerKind::GitHub => {
                let digits = trimmed.strip_prefix('#').unwrap_or(trimmed);
                let number = digits.parse::<u64>().map_err(|err| {
                    Error::Validation(format!("expected numeric GitHub issue number, got `{raw}`: {err}"))
                })?;
                Ok(Self::GitHub(number))
            }
            TrackerKind::Linear => {
                let Some((team, num)) = trimmed.split_once('-') else {
                    return Err(Error::Validation(format!("expected Linear identifier like `ENG-123`, got `{raw}`")));
                };
                if team.is_empty()
                    || !team.bytes().all(|b| b.is_ascii_alphanumeric())
                    || num.is_empty()
                    || !num.bytes().all(|b| b.is_ascii_digit())
                {
                    return Err(Error::Validation(format!("invalid Linear issue identifier `{raw}`")));
                }
                Ok(Self::Linear(format!("{}-{}", team.to_ascii_uppercase(), num)))
            }
        }
    }

    /// Returns a numeric identifier for SQLite telemetry (`0` for non-numeric identifiers).
    #[must_use]
    pub fn telemetry_number(&self) -> u64 {
        match self {
            Self::GitHub(n) => *n,
            Self::Linear(ident) => {
                ident.split_once('-').and_then(|(_, digits)| digits.parse::<u64>().ok()).unwrap_or(0)
            }
        }
    }
}

impl fmt::Display for IssueId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::GitHub(n) => write!(f, "#{n}"),
            Self::Linear(ident) => f.write_str(ident),
        }
    }
}

/// Normalized triage readiness state reported by an [`IssueTracker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssueReadinessState {
    ReadyForTriage,
    Other(String),
}

/// Author classification used to exclude automated triage comments from classifier input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommentAuthorKind {
    Human,
    Bot,
}

/// Comment attached to an issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueComment {
    pub author: String,
    pub body: String,
    pub created_at: String,
    pub author_kind: CommentAuthorKind,
}

/// Normalized issue snapshot consumed by readiness triage and review triage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackerIssue {
    pub id: IssueId,
    pub title: String,
    pub body: Option<String>,
    pub readiness_state: IssueReadinessState,
    pub labels: Vec<String>,
    pub issue_type: Option<IssueType>,
    pub comments: Vec<IssueComment>,
    pub open_blockers: Vec<String>,
}

/// Pull request metadata retrieved from a [`CodeForge`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequest {
    pub node_id: String,
    pub number: u64,
    pub title: String,
    pub body: String,
    pub head_sha: String,
    pub head_ref: String,
    pub base_ref: String,
    pub base_sha: String,
    pub author: String,
    pub labels: Vec<String>,
    pub additions: usize,
    pub deletions: usize,
}

/// Pull request review entry used for maintainer sign-off detection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrReview {
    pub author: String,
    pub state: String,
    pub commit_id: String,
}

/// Issue/PR timeline event used to verify post-push label timing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueEvent {
    pub event: String,
    pub label: Option<String>,
    pub actor: Option<String>,
    pub created_at: String,
}

/// Latest CI workflow run for a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiRun {
    pub conclusion: Option<String>,
    pub created_at: String,
}

/// Label currently configured on a code forge repository.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RemoteLabel {
    pub name: String,
    pub color: String,
    pub description: Option<String>,
}

/// Payload for publishing a check run on a pull request head commit.
#[derive(Debug, Clone, Serialize)]
pub struct CheckRunRequest {
    pub name: String,
    pub head_sha: String,
    pub conclusion: String,
    pub details_url: String,
    pub output: CheckRunOutput,
}

/// Title and Markdown summary attached to a check run.
#[derive(Debug, Clone, Serialize)]
pub struct CheckRunOutput {
    pub title: String,
    pub summary: String,
}

/// Question rubric sent to a [`ClassifierBackend`].
#[derive(Debug, Clone, Serialize)]
pub struct ClassifierQuestion {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub instructions: String,
    pub criteria: BTreeMap<String, String>,
}

/// Request sent to a [`ClassifierBackend`].
#[derive(Debug, Clone, Serialize)]
pub struct ClassificationRequest {
    pub model: String,
    pub state: serde_json::Value,
    pub questions: BTreeMap<String, ClassifierQuestion>,
}

/// Per-question probabilities and top choice returned by a [`ClassifierBackend`].
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ClassifierAnswer {
    pub choice: String,
    pub probabilities: BTreeMap<String, f64>,
}

/// Token accounting returned by a classifier backend (0 when unavailable).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ClassifierUsage {
    #[serde(default)]
    pub input_tokens: u64,
}

/// Complete response returned by a [`ClassifierBackend`].
#[derive(Debug, Clone, Deserialize)]
pub struct ClassificationResponse {
    pub model: String,
    #[serde(default)]
    pub usage: ClassifierUsage,
    pub answers: BTreeMap<String, ClassifierAnswer>,
}

/// Triage verdict persisted for analytics and override tracking.
#[derive(Debug, Clone)]
pub struct TriageVerdictRecord {
    pub kind: String,
    pub repo: String,
    pub target_number: u64,
    pub head_sha: Option<String>,
    pub verdict: String,
    pub reasons_json: String,
    pub classifiers_json: String,
}

/// Maintainer override recorded when a held head SHA is later approved or given `egregore:bypass`.
#[derive(Debug, Clone)]
pub struct OverrideRecord {
    pub repo: String,
    pub pr_number: u64,
    pub head_sha: String,
    pub method: String,
    pub classifiers_json: String,
}

/// Per-classifier hold and override counts reported by `egregore stats`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassifierOverrideStat {
    pub repo: String,
    pub classifier: String,
    pub holds: u64,
    pub overrides: u64,
}

/// Issue tracker port implemented for GitHub Issues and Linear.
pub trait IssueTracker {
    /// Fetches a normalized issue snapshot by ID.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Tracker`] or [`Error::Http`] if the issue cannot be retrieved.
    fn get_issue(&self, id: &IssueId) -> Result<TrackerIssue>;

    /// Moves `id` into the ready-for-implementation state after passing triage.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Tracker`] or [`Error::Http`] on transition failure.
    fn mark_ready(&self, id: &IssueId) -> Result<()>;

    /// Moves `id` back to human refinement and posts or updates `reasons`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Tracker`] or [`Error::Http`] if state update or commenting fails.
    fn mark_not_ready(&self, id: &IssueId, reasons: &[String]) -> Result<()>;
}

/// Code forge port for pull requests, CI runs, check runs, auto-merge, and labels.
pub trait CodeForge {
    /// Returns the `owner/repo` target of this forge adapter.
    fn repo_id(&self) -> &RepoId;

    /// Fetches pull request `number`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn get_pull_request(&self, number: u64) -> Result<PullRequest>;

    /// Finds the open pull request whose head commit matches `sha`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn find_open_pr_for_commit(&self, sha: &str) -> Result<Option<u64>>;

    /// Lists reviews on pull request `number`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn list_pr_reviews(&self, number: u64) -> Result<Vec<PrReview>>;

    /// Lists timeline label events on pull request `number`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn list_issue_events(&self, number: u64) -> Result<Vec<IssueEvent>>;

    /// Fetches the latest `CI` workflow run for `sha`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn latest_ci_run(&self, sha: &str) -> Result<Option<CiRun>>;

    /// Publishes a completed check run.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn create_check_run(&self, request: &CheckRunRequest) -> Result<()>;

    /// Enables auto-merge on a pull request node ID.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn enable_auto_merge(&self, pr_node_id: &str, mode: AutoMergeMode) -> Result<()>;

    /// Lists repository labels.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn list_labels(&self) -> Result<Vec<RemoteLabel>>;

    /// Creates a repository label.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn create_label(&self, spec: LabelSpec) -> Result<()>;

    /// Updates a repository label.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn update_label(&self, spec: LabelSpec) -> Result<()>;
}

/// Classifier evaluation port implemented by Jev and local CLI harness voting.
pub trait ClassifierBackend {
    /// Evaluates `request.questions` against `request.state`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Classifier`] or [`Error::Http`] on evaluation failure.
    fn evaluate(&self, request: &ClassificationRequest) -> Result<ClassificationResponse>;
}

/// Local git repository inspection port used by review triage.
pub trait GitInspector {
    /// Fetches `base_ref` and `refs/pull/<pr_number>/head` from `origin` without storing credentials.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if `git fetch` fails.
    fn fetch_pr_refs(&self, repo_path: &Path, base_ref: &str, pr_number: u64) -> Result<()>;

    /// Computes `git merge-base <base_sha> <head_sha>`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if `git merge-base` fails.
    fn merge_base(&self, repo_path: &Path, base_sha: &str, head_sha: &str) -> Result<String>;

    /// Lists files touched between `base` and `head` (including rename sources).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if `git diff` fails.
    fn changed_paths(&self, repo_path: &Path, base: &str, head: &str) -> Result<Vec<PathBuf>>;

    /// Computes unified diff text between `base` and `head`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if `git diff` fails.
    fn diff(&self, repo_path: &Path, base: &str, head: &str) -> Result<String>;
}

/// Project-specific deterministic rule runner port.
pub trait RuleRunner {
    /// Executes `cmd` with `base` and `head` arguments in `repo_path` and parses JSON hold lines.
    ///
    /// # Errors
    ///
    /// Returns [`Error::RuleCommand`] if execution fails or stdout is invalid JSON lines.
    fn run_review_rules(&self, repo_path: &Path, cmd: &[String], base: &str, head: &str) -> Result<Vec<HoldReason>>;
}

/// Persistence port for operational telemetry and override statistics.
pub trait LedgerStore {
    /// Records an issue or review triage verdict.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on storage failure.
    fn record_triage_verdict(&self, record: &TriageVerdictRecord) -> Result<()>;

    /// Records a maintainer override on a previously held commit SHA.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on storage failure.
    fn record_override(&self, record: &OverrideRecord) -> Result<()>;

    /// Returns stored failed classifier names for the latest `action_required` verdict on `head_sha`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    fn held_classifiers_for_sha(&self, repo: &str, pr_number: u64, head_sha: &str) -> Result<Option<String>>;

    /// Aggregates hold and override counts per `(repo, classifier)`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query or JSON parse failure.
    fn classifier_override_stats(&self) -> Result<Vec<ClassifierOverrideStat>>;
}

#[cfg(test)]
mod tests {
    use super::{IssueId, RepoId};
    use crate::config::TrackerKind;

    #[test]
    fn repo_id_parses_valid_slug_and_rejects_malformed_ones() {
        let parsed = RepoId::parse("xarillian/egregore").expect("valid slug");
        assert_eq!(parsed.owner, "xarillian");
        assert_eq!(parsed.name, "egregore");
        assert_eq!(parsed.to_string(), "xarillian/egregore");

        assert!(RepoId::parse("xarillian").is_err());
        assert!(RepoId::parse("/egregore").is_err());
        assert!(RepoId::parse("xarillian/").is_err());
        assert!(RepoId::parse("a/b/c").is_err());
        assert!(RepoId::parse("a/b c").is_err());
    }

    #[test]
    fn issue_id_parses_for_github_and_linear() {
        assert_eq!(IssueId::parse_for_tracker("42", TrackerKind::GitHub).expect("gh"), IssueId::GitHub(42));
        assert_eq!(IssueId::parse_for_tracker("#42", TrackerKind::GitHub).expect("gh hash"), IssueId::GitHub(42));
        assert!(IssueId::parse_for_tracker("CHR-42", TrackerKind::GitHub).is_err());

        assert_eq!(
            IssueId::parse_for_tracker("chr-197", TrackerKind::Linear).expect("linear"),
            IssueId::Linear("CHR-197".to_owned())
        );
        assert!(IssueId::parse_for_tracker("197", TrackerKind::Linear).is_err());
    }
}
