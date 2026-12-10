//! Domain port traits and transfer types decoupling orchestration from trackers, forges, and classifiers.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::{ForgeKind, MergeMethod, TrackerKind, TriageOnFail};
use crate::daemon::QueuedIssue;
use crate::daemon::effect::{AppliedEffect, EffectKey, RecordedEffect};
use crate::daemon::world::{FINGERPRINT_LABEL, ISSUE_LABEL, PULL_REQUEST_LABEL, STAGE_LABEL};
use crate::daemon_log::DaemonEvent;
use crate::diff::ChangeDiff;
use crate::environment::AgentEnvironment;
use crate::error::{Error, Result};
use crate::fingerprint::Fingerprint;
use crate::labels::{EgregoreLabel, LabelSpec, Priority};
use crate::triage::issue_rules::IssueType;
use crate::triage::review_rules::{CheckConclusion, HoldReason, SignOff};

/// The login GitHub gives review triage, which posts its status with a workflow's `GITHUB_TOKEN`.
const REVIEW_TRIAGE_LOGIN: &str = "github-actions[bot]";

/// Validated `owner/repo` identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RepoId {
    pub owner: String,
    pub name: String,
}

impl RepoId {
    /// Parses a repository slug of the form `owner/repo` (or `group/subgroup/repo` on GitLab).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if any path segment is empty or contains whitespace.
    pub fn parse(slug: &str) -> Result<Self> {
        let Some((owner, name)) = slug.rsplit_once('/') else {
            return Err(Error::Validation(format!("repository must be `owner/repo`, got `{slug}`")));
        };
        if owner.is_empty()
            || name.is_empty()
            || name.chars().any(char::is_whitespace)
            || owner.split('/').any(|seg| seg.is_empty() || seg.chars().any(char::is_whitespace))
        {
            return Err(Error::Validation(format!("invalid repository slug `{slug}`")));
        }
        Ok(Self { owner: owner.to_owned(), name: name.to_owned() })
    }

    /// Parses the repository slug out of a git remote URL such as `https://host/owner/repo.git` or
    /// `git@host:group/repo.git`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if the URL has no repository path or the path is not a valid slug.
    pub fn from_remote_url(url: &str) -> Result<Self> {
        let trimmed = url.trim().trim_end_matches('/');
        let without_suffix = trimmed.strip_suffix(".git").unwrap_or(trimmed);
        let path = match without_suffix.split_once("://") {
            Some((_scheme, rest)) => rest.split_once('/').map(|(_host, path)| path),
            None => without_suffix.split_once(':').map(|(_host, path)| path),
        };
        path.ok_or_else(|| Error::Validation(format!("remote `{url}` names no repository path"))).and_then(Self::parse)
    }
}

impl fmt::Display for RepoId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

/// Issue identifier across supported trackers.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IssueId {
    GitHub(u64),
    GitLab(u64),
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
            TrackerKind::GitHub => parse_numeric_issue(trimmed, raw).map(Self::GitHub),
            TrackerKind::GitLab => parse_numeric_issue(trimmed, raw).map(Self::GitLab),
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
            Self::GitHub(n) | Self::GitLab(n) => *n,
            Self::Linear(ident) => {
                ident.split_once('-').and_then(|(_, digits)| digits.parse::<u64>().ok()).unwrap_or(0)
            }
        }
    }

    /// Returns a lowercase filesystem-safe slug for worktree directory naming.
    #[must_use]
    pub fn worktree_slug(&self) -> String {
        match self {
            Self::GitHub(n) | Self::GitLab(n) => format!("issue-{n}"),
            Self::Linear(ident) => ident.to_ascii_lowercase(),
        }
    }
}

fn parse_numeric_issue(trimmed: &str, raw: &str) -> Result<u64> {
    let digits = trimmed.strip_prefix('#').unwrap_or(trimmed);
    digits.parse::<u64>().map_err(|err| Error::Validation(format!("expected numeric issue number, got `{raw}`: {err}")))
}

impl fmt::Display for IssueId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::GitHub(n) | Self::GitLab(n) => write!(f, "#{n}"),
            Self::Linear(ident) => f.write_str(ident),
        }
    }
}

/// Lifecycle stage of an issue across every tracker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stage {
    Triage,
    UnderSpecified,
    Ready,
    InProgress,
    /// The issue's pull request waits for review. Only GitHub holds this stage, as its `In review` status.
    InReview,
    Closed,
}

impl Stage {
    /// Open lifecycle stages ordered from earliest to latest.
    pub const OPEN: [Self; 5] = [Self::Triage, Self::UnderSpecified, Self::Ready, Self::InProgress, Self::InReview];

    /// All lifecycle stages ordered from earliest to latest.
    pub const ALL: [Self; 6] =
        [Self::Triage, Self::UnderSpecified, Self::Ready, Self::InProgress, Self::InReview, Self::Closed];

    /// Returns the `egregore:*` label matching this stage on label-backed trackers, or `None` for a stage no label
    /// carries (`InReview` and `Closed`).
    #[must_use]
    pub const fn label(self) -> Option<EgregoreLabel> {
        match self {
            Self::Triage => Some(EgregoreLabel::Triage),
            Self::UnderSpecified => Some(EgregoreLabel::UnderSpecified),
            Self::Ready => Some(EgregoreLabel::Implementation),
            Self::InProgress => Some(EgregoreLabel::InProgress),
            Self::InReview | Self::Closed => None,
        }
    }

    /// Returns the canonical lowercase stage name for logs and comments.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Triage => "triage",
            Self::UnderSpecified => "under-specified",
            Self::Ready => "ready",
            Self::InProgress => "in-progress",
            Self::InReview => "in-review",
            Self::Closed => "closed",
        }
    }

    /// Returns whether an agent holds the issue: it is in progress, or its pull request waits for review.
    #[must_use]
    pub const fn is_claimed(self) -> bool {
        matches!(self, Self::InProgress | Self::InReview)
    }

    /// Returns the latest open stage named in `labels`, or `None` when none carries a stage label.
    pub fn from_labels<'a>(labels: impl IntoIterator<Item = &'a str>) -> Option<Self> {
        labels
            .into_iter()
            .filter_map(|label| {
                Self::OPEN.into_iter().find(|stage| stage.label().map(EgregoreLabel::name) == Some(label))
            })
            .max()
    }
}

/// Identity of the credentials a [`CodeForge`] adapter authenticates with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedActor {
    pub login: String,
    pub is_bot: bool,
}

/// Normalized triage readiness state reported by an [`IssueTracker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssueReadinessState {
    ReadyForTriage,
    /// The issue sits outside the stage triage reads from, and a verdict would move it out of a stage the maintainer
    /// chose. Triage refuses it without writing to the tracker.
    OutsideTriageStage(String),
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

/// Draft payload for creating a new issue through [`IssueTracker::create_issue`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueDraft {
    pub title: String,
    pub body: String,
    pub priority: Priority,
    pub issue_type: Option<IssueType>,
    pub labels: Vec<String>,
    pub ready_for_triage: bool,
}

/// Draft payload for creating a new pull request through [`CodeForge::create_pull_request`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestDraft {
    pub title: String,
    pub body: String,
    pub head_branch: String,
    pub base_branch: String,
}

/// Pull request reference returned by [`CodeForge::create_pull_request`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedPullRequest {
    pub number: u64,
    pub url: String,
}

/// Aggregate PR state for a worktree branch, used during worktree cleanup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullRequestBranchState {
    Open,
    Merged,
    Closed,
    None,
}

/// Newest pull request whose head is a branch, preferring an open one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchPullRequest {
    pub number: u64,
    pub base_ref: String,
    pub state: BranchPullRequestState,
}

/// Whether a [`BranchPullRequest`] is open, merged, or closed without merging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchPullRequestState {
    Open,
    Merged { merge_commit_sha: String },
    Closed,
}

/// Pull request the ledger recorded as stacked on another pull request's head branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackedBase {
    pub pr_number: u64,
    pub base_ref: String,
}

/// Message for an idle agent that waits because its harness has no slot to give.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldMessage {
    pub terminal: String,
    /// What the message is about, such as `CI repair for pull request #145`.
    pub about: String,
    pub reason: String,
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
    pub origin: PullRequestOrigin,
    pub labels: Vec<String>,
    pub auto_merge_enabled: bool,
}

/// Where a pull request's head branch lives.
///
/// Only a fork pull request needs the maintainer's `egregore:review` label, since only the maintainer and the agent
/// identity can push branches to the base repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullRequestOrigin {
    /// The head branch lives in the base repository.
    SameRepository,
    /// The head branch lives in a fork, or in a fork that was deleted.
    Fork,
}

/// Pull request review entry used for maintainer sign-off detection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrReview {
    pub author: String,
    pub state: String,
    pub commit_id: String,
}

/// Issue/PR timeline event used to check who added a label and when.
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

/// Payload for publishing a commit status on a pull request head commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitStatusRequest {
    pub context: String,
    pub sha: String,
    pub conclusion: CheckConclusion,
    /// Where the status links for details, or empty when it links nowhere.
    pub target_url: String,
    pub description: String,
}

/// A status check a branch ruleset requires before a pull request merges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequiredCheck {
    pub context: String,
    /// Whether only the forge's own CI can satisfy the check, so a status anyone else posts under the same context
    /// does not.
    pub ci_only: bool,
}

/// Who a branch ruleset lets merge past its rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bypasser {
    RepositoryAdmin,
    /// Any other actor, named as the forge names it, such as `Team 42`.
    Other(String),
}

/// A repository's branch ruleset, reduced to the parts that block a merge on a status check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchRuleset {
    pub id: u64,
    pub name: String,
    pub required_checks: Vec<RequiredCheck>,
    pub bypassers: Vec<Bypasser>,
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

/// Maintainer override recorded when a held head SHA is later approved.
#[derive(Debug, Clone)]
pub struct OverrideRecord {
    pub repo: String,
    pub pr_number: u64,
    pub head_sha: String,
    pub method: String,
    pub classifiers_json: String,
}

/// Per-classifier hold and override counts reported by `egregore tally`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassifierOverrideStat {
    pub repo: String,
    pub classifier: String,
    pub holds: u64,
    pub overrides: u64,
}

/// Git checkout of a branch: the main checkout or a linked worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkout {
    pub path: PathBuf,
    pub branch: String,
    pub head: String,
    /// The fingerprint the daemon wrote into the checkout's git directory, `None` for a checkout it did not make.
    pub fingerprint: Option<Fingerprint>,
}

/// Alias kept for mirror and reconciler call sites that refer to a branch checkout as a managed worktree.
pub type ManagedWorktree = Checkout;

/// Activity timing and status message reported for a live terminal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalActivity {
    pub started_at_epoch_secs: Option<u64>,
    pub status_since_epoch_secs: Option<u64>,
    pub status_message: Option<String>,
    /// Command line of the process in the terminal's foreground, in full.
    pub foreground: Option<String>,
    /// The usage-limit notice on the screen. Only resting agent terminals carry one.
    pub usage_limit: Option<UsageLimit>,
}

/// A harness usage-limit notice on a resting agent's screen, and when the harness resumes, if the screen says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageLimit {
    /// The notice line as the screen shows it, trimmed.
    pub notice: String,
    /// When the limit resets (Unix epoch seconds), or `None` when the screen shows no reset time.
    pub resets_at: Option<u64>,
}

/// What an agent terminal showed when the daemon last saw it change, and since when (Unix epoch seconds).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityMark {
    pub terminal: String,
    pub state: String,
    pub status_message: Option<String>,
    pub foreground: Option<String>,
    pub since: u64,
}

/// Terminal handle reported by [`HarnessLauncher`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalInfo {
    pub address: String,
    pub name: Option<String>,
    pub cwd: PathBuf,
    pub status_state: String,
    pub labels: BTreeMap<String, String>,
    pub activity: TerminalActivity,
}

/// Closed issue still carrying factory stage labels that need removal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedIssue {
    pub id: IssueId,
    pub closed_at: String,
    pub labels: Vec<String>,
}

/// Stage of the work an agent does, written to its terminal's `egregore.stage` label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentStage {
    Spec,
    Implement,
    Repair,
}

impl AgentStage {
    /// Returns the `egregore.stage` label value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Spec => "spec",
            Self::Implement => "implement",
            Self::Repair => "repair",
        }
    }

    /// Returns the stage an `egregore.stage` label value names.
    #[must_use]
    pub fn from_label(value: &str) -> Option<Self> {
        [Self::Spec, Self::Implement, Self::Repair].into_iter().find(|stage| stage.as_str() == value)
    }
}

/// The issue or pull request a launched agent works on, and at which stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentWork {
    /// Writes the spec for an issue.
    Spec(IssueId),
    /// Implements an issue.
    Implement(IssueId),
    /// Repairs failed CI on a pull request.
    Repair { pr_number: u64 },
}

impl AgentWork {
    /// Returns the stage of this work.
    #[must_use]
    pub const fn stage(&self) -> AgentStage {
        match self {
            Self::Spec(_) => AgentStage::Spec,
            Self::Implement(_) => AgentStage::Implement,
            Self::Repair { .. } => AgentStage::Repair,
        }
    }

    /// Returns the terminal labels naming the stage and the issue or pull request.
    #[must_use]
    pub fn labels(&self) -> [(&'static str, String); 2] {
        let subject = match self {
            Self::Spec(issue) | Self::Implement(issue) => (ISSUE_LABEL, issue.to_string()),
            Self::Repair { pr_number } => (PULL_REQUEST_LABEL, pr_number.to_string()),
        };
        [(STAGE_LABEL, self.stage().as_str().to_owned()), subject]
    }
}

/// Parameters required to spawn an agent in a worktree.
#[derive(Debug, Clone)]
pub struct AgentLaunchSpec {
    pub name: String,
    pub title: String,
    pub heading: String,
    pub repo: RepoId,
    pub harness: String,
    pub model: String,
    pub effort: String,
    pub work: AgentWork,
    pub worktree: PathBuf,
    pub branch: String,
    pub prompt: String,
    pub cargo_target_dir: Option<PathBuf>,
    /// What the agent receives on top of the baseline.
    pub environment: AgentEnvironment,
    /// The fingerprint of the work, shared with the agent's worktree and pull request.
    pub fingerprint: Fingerprint,
}

impl AgentLaunchSpec {
    /// Returns the terminal labels naming the agent's stage, its issue or pull request, and its fingerprint.
    #[must_use]
    pub fn work_labels(&self) -> [(&'static str, String); 3] {
        let [stage, subject] = self.work.labels();
        [stage, subject, (FINGERPRINT_LABEL, self.fingerprint.to_string())]
    }
}

/// Parameters required to spawn the long-lived demiurge terminal without a worktree or branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DemiurgeLaunchSpec {
    pub name: String,
    pub heading: String,
    pub harness: String,
    pub model: String,
    pub mode: Option<String>,
    pub effort: String,
    pub cwd: PathBuf,
    pub prompt: String,
    /// What the demiurge receives on top of the baseline.
    pub environment: AgentEnvironment,
}

/// Outcome recorded when the demiurge reviews a submitted spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecReviewOutcome {
    Approved,
    Revised,
}

impl SpecReviewOutcome {
    /// Returns the persisted string representation of this review outcome.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Revised => "revised",
        }
    }

    /// Parses a persisted spec review outcome.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] if `raw` is not a known outcome.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "approved" => Ok(Self::Approved),
            "revised" => Ok(Self::Revised),
            other => Err(Error::Database(format!("unknown spec review outcome `{other}`"))),
        }
    }
}

/// Notification sent to the maintainer when a new decision is recorded via `egregore ask`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionNotification {
    pub decision_id: u64,
    pub repo: RepoId,
    pub issue: IssueId,
    pub question: String,
    pub why: String,
    pub options: Vec<String>,
    pub recommendation: String,
    pub context: String,
    pub files: Vec<RequestedFile>,
}

/// External channel/message identifiers returned by a [`Notifier`], if any.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NotificationReceipt {
    pub external_channel_id: Option<String>,
    pub external_message_id: Option<String>,
}

/// Persisted mapping between a decision ID and the external notification message sent for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionNotificationRecord {
    pub decision_id: u64,
    pub channel: String,
    pub external_channel_id: String,
    pub external_message_id: String,
}

/// Reply read back from an external notification channel during read-only polling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundDecisionMessage {
    pub message_id: String,
    pub channel_id: String,
    pub author_id: String,
    pub content: String,
    pub reply_to_message_id: Option<String>,
}

/// Outcome of launching an agent via [`HarnessLauncher`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchOutcome {
    Launched { terminal_address: String, tab: TabNaming },
    RateLimited { reason: String },
}

/// How naming an agent's Herdr tab went at launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabNaming {
    Named,
    Pending { reason: String },
}

/// Herdr tab that [`HarnessLauncher::name_pending_tabs`] named after its agent terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedTab {
    pub address: String,
    pub name: String,
}

/// Failure snapshot for an open pull/merge request inspected by closed-loop CI repair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenPrCiStatus {
    pub pr_number: u64,
    pub title: String,
    pub head_sha: String,
    pub head_ref: String,
    pub workflow_name: String,
    pub run_url: String,
    pub failed_at_epoch_secs: u64,
    pub has_newer_run: bool,
    /// The fingerprint of the factory work the pull request belongs to.
    pub fingerprint: Fingerprint,
}

/// Latest completed CI state for an open pull request's head commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeadCi {
    Unfinished,
    Passed,
    Failed(CiFailure),
    Other(String),
}

impl HeadCi {
    /// Returns the state in words: `unfinished`, `passed`, `failed in <run url>`, or the run's own conclusion.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Unfinished => "unfinished".to_owned(),
            Self::Passed => "passed".to_owned(),
            Self::Failed(failure) => format!("failed in {}", failure.run_url),
            Self::Other(conclusion) => conclusion.clone(),
        }
    }

    /// Returns the state a [`Self::summary_key`] names, leaving out a failed run's URL.
    #[must_use]
    pub fn describe_key(key: &str) -> &str {
        match key.split_once(':') {
            Some(("other", conclusion)) => conclusion,
            Some((kind, _)) => kind,
            None => key,
        }
    }

    /// Returns a stable string key identifying the CI state across passes.
    #[must_use]
    pub fn summary_key(&self) -> String {
        match self {
            Self::Unfinished => "unfinished".to_owned(),
            Self::Passed => "passed".to_owned(),
            Self::Failed(failure) => format!("failed:{}", failure.run_url),
            Self::Other(conclusion) => format!("other:{conclusion}"),
        }
    }
}

/// Failed non-triage CI run on a pull request's head commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiFailure {
    pub workflow_name: String,
    pub run_url: String,
    pub failed_at_epoch_secs: u64,
    pub has_newer_run: bool,
}

/// Commit status posted for `Review triage` on a pull request's head commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusVerdict {
    /// The forge's own word for the state, such as `success` or `failure`.
    pub state: String,
    pub description: String,
    /// Login of whoever created the status, as REST names it (`github-actions[bot]` for GitHub Actions).
    pub creator: Option<String>,
}

impl StatusVerdict {
    /// Returns whether the verdict lets the pull request merge.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.state == "success"
    }

    /// Returns whether the `Review triage` status was created by a trusted CI actor for `forge`.
    ///
    /// On GitHub, only `github-actions[bot]` is trusted so a status posted by any other token is ignored.
    #[must_use]
    pub fn is_trusted_review_triage(&self, forge: ForgeKind) -> bool {
        match forge {
            ForgeKind::GitHub => self.creator.as_deref() == Some(REVIEW_TRIAGE_LOGIN),
            ForgeKind::GitLab => true,
        }
    }

    /// Returns whether this passing status came from a maintainer pull request approval.
    #[must_use]
    pub fn is_maintainer_approval(&self) -> bool {
        self.passed() && self.description == SignOff::ApprovedByMaintainer.verdict()
    }

    /// Returns the state followed by the description, such as `success: Approved by the maintainer`.
    #[must_use]
    pub fn describe(&self) -> String {
        if self.description.is_empty() { self.state.clone() } else { format!("{}: {}", self.state, self.description) }
    }
}

/// Commit status read back from the forge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitStatus {
    pub verdict: StatusVerdict,
    /// Where the status links for details, or empty when it links nowhere.
    pub target_url: String,
    /// When the forge recorded this status.
    pub created_at_epoch_secs: u64,
}

/// Open pull or merge request observed by a pass's pull request mirror.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenPullRequest {
    pub number: u64,
    pub title: String,
    pub head_sha: String,
    pub head_ref: String,
    pub base_ref: String,
    pub labels: Vec<String>,
    pub ci: HeadCi,
    pub review_triage: Option<StatusVerdict>,
    /// Description, empty when the pull request has none.
    pub body: String,
    pub label_actors: Vec<LabelActor>,
    pub mergeable: Mergeability,
    /// Whether a review thread on the pull request is unresolved. GitLab reads threads only on a merge request whose
    /// `Review triage` passed, since no other can merge, and reports `false` for the rest.
    pub unresolved_threads: bool,
}

/// Whether a label was applied to or taken off an issue or pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LabelChangeKind {
    Added,
    Removed,
}

/// Who last applied, or last removed, one label, and when, as the forge reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelActor {
    pub label: String,
    pub change: LabelChangeKind,
    /// Login as GitHub's REST API writes it (`github-actions[bot]` for a bot).
    pub actor: String,
    /// When the change happened.
    pub at_epoch_secs: u64,
}

/// Whether the forge can merge a pull request into its base without conflicts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mergeability {
    Clean,
    Conflicting,
    /// The forge would refuse the merge for a reason the maintainer settles, such as a draft or a missing approval.
    Blocked,
    /// The forge has not finished computing it, as GitHub often reports on the first read after a push.
    Unknown,
}

/// Outcome of a forge write that names the head SHA it expects, so it applies only to the branch the daemon saw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadGuarded {
    Applied,
    /// The branch moved after the daemon read it, and the forge refused the write.
    HeadMoved,
}

/// Pull request head the daemon asked the forge to bring the default branch into, recorded so its agent hears of the
/// update once the new head shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchUpdate {
    pub pr_number: u64,
    pub old_head_sha: String,
    /// Default branch tip the update brought in.
    pub default_tip_sha: String,
    pub updated_at: u64,
    /// Whether `old_head_sha` was signed off by maintainer approval, which the new head invalidates.
    pub was_approved: bool,
}

/// Pull or merge request closed or merged since the previous mirror cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedPullRequest {
    pub number: u64,
    pub head_ref: String,
    pub base_ref: String,
    pub labels: Vec<String>,
    pub merged: bool,
    pub closed_at_epoch_secs: u64,
    /// Description, empty when the pull request has none.
    pub body: String,
}

/// Compact summary of one open pull request stored across passes to detect transitions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedPr {
    pub number: u64,
    pub head_sha: String,
    pub head_ref: String,
    pub base_ref: String,
    pub ci_key: String,
    pub review_triage: Option<StatusVerdict>,
}

/// Run of the Egregore workflow that finished as failed, as the forge lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedTriageRun {
    pub id: u64,
    pub url: String,
    pub head_sha: String,
    /// Event that started the run, such as `workflow_run` or `pull_request_review`.
    pub event: String,
    /// Run title.
    pub display_title: String,
    /// Pull requests the forge links to the run. GitHub links them only to `pull_request_review` runs.
    pub pull_requests: Vec<u64>,
    /// When the forge created the run. A re-run attempt keeps the original creation time.
    pub created_at_epoch_secs: u64,
}

impl FailedTriageRun {
    /// Returns whether the run carried review triage. Workflows generated before the daemon triaged issues itself also
    /// ran issue triage, on `issues` events.
    #[must_use]
    pub fn is_review_run(&self) -> bool {
        self.event != "issues"
    }
}

/// Kind of forge comment. GitHub numbers each kind in its own ID space, so a comment's kind is part of its identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CommentKind {
    /// A conversation comment on a pull request or issue, or a single GitLab note.
    Comment,
    /// The body of a pull request review.
    Review,
    /// An inline review comment or reply on a line of the diff.
    Inline,
    /// A threaded GitLab note that sits on no line of the diff.
    Discussion,
}

impl CommentKind {
    /// Returns the name the ledger keys a handed-over comment by.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Comment => "comment",
            Self::Review => "review",
            Self::Inline => "inline",
            Self::Discussion => "discussion",
        }
    }

    /// Returns the words an agent reads for this kind of comment.
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            Self::Comment => "comment",
            Self::Review => "review",
            Self::Inline => "inline review comment",
            Self::Discussion => "discussion note",
        }
    }
}

/// Pull request or issue a comment was left on, by number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CommentTarget {
    PullRequest(u64),
    Issue(u64),
}

impl fmt::Display for CommentTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PullRequest(number) => write!(f, "pull request #{number}"),
            Self::Issue(number) => write!(f, "issue #{number}"),
        }
    }
}

/// File, and line when the forge reports one, that an inline review comment sits on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeLocation {
    pub path: String,
    pub line: Option<u64>,
}

/// Comment on a pull request or issue, with its author's write access already resolved by the forge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgeComment {
    pub id: u64,
    pub kind: CommentKind,
    pub target: CommentTarget,
    pub author: String,
    /// Whether the author may write to the repository: a GitHub collaborator with `write` or higher, or a GitLab member
    /// at Developer or higher.
    pub author_can_write: bool,
    pub body: String,
    pub url: String,
    pub created_at_epoch_secs: u64,
    pub location: Option<CodeLocation>,
}

/// Pull requests and issues whose comments the daemon reads, by number.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WatchedTargets {
    pub pull_requests: Vec<u64>,
    pub issues: Vec<u64>,
}

impl WatchedTargets {
    /// Returns whether no pull request or issue is watched.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.pull_requests.is_empty() && self.issues.is_empty()
    }
}

/// Persisted per-project mirror cursors and last-observed PR states.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectMirrorState {
    pub comments_cursor: Option<u64>,
    pub closed_prs_cursor: Option<u64>,
    pub observed_prs: Vec<ObservedPr>,
    /// `None` until a pass saves a baseline to compare the next pass against.
    pub watched: Option<WatchedState>,
}

/// Labels and agent states one pass saw, kept so the next pass can report what changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WatchedState {
    /// Labels of each listed issue, keyed by the issue's display form (`#12`, `OPS-7`), which the ledger can store
    /// without knowing the tracker.
    pub issue_labels: BTreeMap<String, Vec<String>>,
    pub pr_labels: BTreeMap<u64, Vec<String>>,
    /// Status state of each of the project's agent terminals, keyed by terminal address.
    pub agent_states: BTreeMap<String, String>,
}

/// Classification of an agent-reported friction event for self-repair vs self-improvement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnagKind {
    Repair,
    Improvement,
}

impl SnagKind {
    /// Returns the lowercase wire label used in SQLite, CLI, and GitHub labels.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Repair => "repair",
            Self::Improvement => "improvement",
        }
    }
}

/// Input submitted by `egregore report`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnagInput {
    pub kind: SnagKind,
    pub repo: String,
    pub model: String,
    pub summary: String,
    pub hypothesis: Option<String>,
}

/// Persisted snag row deduplicated by fingerprint in SQLite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnagRecord {
    pub fingerprint: String,
    pub kind: SnagKind,
    pub repo: String,
    pub model: String,
    pub summary: String,
    pub hypothesis: Option<String>,
    pub occurrences: u64,
    pub github_issue_number: Option<u64>,
    pub updated_at: String,
}

/// Aggregate operational metrics included in a morning digest email.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DigestSnapshot {
    pub since: Option<String>,
    pub runs_started: u64,
    pub issue_triages: u64,
    pub review_triages: u64,
    pub ci_repairs: u64,
    pub override_stats: Vec<ClassifierOverrideStat>,
    pub recent_snags: Vec<SnagRecord>,
}

/// Rendered morning digest email payload sent by [`EmailSender`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigestEmail {
    pub to: String,
    pub from: String,
    pub subject: String,
    pub text_body: String,
    pub html_body: String,
}

/// Email delivery port (implemented via Resend API).
pub trait EmailSender {
    /// Sends `email`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] or [`Error::Config`] on delivery failure.
    fn send(&self, email: &DigestEmail) -> Result<()>;
}

/// Whether a decision answer reached the asking agent's terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryStatus {
    Delivered,
    Undelivered,
}

impl DeliveryStatus {
    /// Returns the canonical lowercase delivery status string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::Undelivered => "undelivered",
        }
    }

    /// Parses a stored delivery status string.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "delivered" => Some(Self::Delivered),
            "undelivered" => Some(Self::Undelivered),
            _ => None,
        }
    }
}

/// Filter selecting which recorded decisions to list from the ledger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionFilter {
    PendingOnly,
    All,
}

/// Maintainer's answer to a recorded agent decision and whether it reached the terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionAnswer {
    pub text: String,
    pub answered_at_epoch_secs: u64,
    pub delivery: DeliveryStatus,
}

/// File an agent asks the maintainer's approval to change, with the agent's reason for that file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestedFile {
    pub path: String,
    pub reason: String,
}

/// Web links to a decision's repository and issue, and the issue's title, worked out when the decision is asked so
/// a card names the issue without asking the tracker again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DecisionLinks {
    /// Forge hosting the repository, which decides the form of a pull or merge request link.
    pub forge: Option<ForgeKind>,
    pub repo_web_url: Option<String>,
    pub issue_url: Option<String>,
    pub issue_title: Option<String>,
}

/// Input recorded when an agent asks the maintainer for a decision, or for approval to change files, through
/// `egregore ask`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDecision {
    pub repo: RepoId,
    pub issue: IssueId,
    pub terminal: String,
    pub question: String,
    /// What forced the question now. Empty for approval requests and decisions recorded in conversation.
    pub why: String,
    pub options: Vec<String>,
    pub recommendation: String,
    pub context: String,
    /// Files an approval request names. Empty for a decision.
    pub files: Vec<RequestedFile>,
    pub links: DecisionLinks,
    pub asked_at_epoch_secs: u64,
}

/// Stored agent decision row from the SQLite ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionRecord {
    pub id: u64,
    pub repo: RepoId,
    pub issue: IssueId,
    pub terminal: String,
    pub question: String,
    pub why: String,
    pub options: Vec<String>,
    pub recommendation: String,
    pub context: String,
    pub files: Vec<RequestedFile>,
    pub links: DecisionLinks,
    pub asked_at_epoch_secs: u64,
    pub answer: Option<DecisionAnswer>,
}

impl DecisionRecord {
    /// Returns whether this decision still waits for an answer.
    #[must_use]
    pub const fn is_pending(&self) -> bool {
        self.answer.is_none()
    }

    /// Returns whether this record asks for approval to change files rather than for a decision.
    #[must_use]
    pub const fn is_approval(&self) -> bool {
        !self.files.is_empty()
    }
}

/// Dispatched coding run recorded in SQLite.
#[derive(Debug, Clone)]
pub struct RunRecord {
    pub repo: String,
    pub issue_number: u64,
    pub harness: String,
    pub model: String,
    pub effort: String,
    pub worktree: String,
    pub branch: String,
    pub started_at: String,
}

/// Spec submitted by a spec agent, recorded against the claim episode it was written in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecSubmission {
    pub repo: RepoId,
    pub issue: IssueId,
    pub episode: u64,
    /// Default-branch commit the spec was written against.
    pub commit: String,
}

/// Issue an implementing agent closed as already solved, recorded against the claim episode and branch it ran on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution {
    pub repo: RepoId,
    pub issue: IssueId,
    pub episode: u64,
    /// Branch of the worktree the agent resolved the issue from.
    pub branch: String,
}

/// Factory step that sends an issue back to under-specified, named in the comment the tracker leaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SentBackBy {
    IssueTriage,
    SpecAgent,
}

impl SentBackBy {
    /// Returns the step's name as the subject of a sentence.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::IssueTriage => "Issue triage",
            Self::SpecAgent => "The spec agent",
        }
    }
}

/// Change an [`IssueTracker`] made to an issue's labels or workflow state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssueTransition {
    Labels { removed: Vec<String>, added: Vec<String> },
    State { to: String },
}

/// Issue tracker port implemented for GitHub Issues, GitLab Issues, and Linear.
pub trait IssueTracker: Sync {
    /// Fetches a normalized issue snapshot by ID.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Tracker`] or [`Error::Http`] if the issue cannot be retrieved.
    fn get_issue(&self, id: &IssueId) -> Result<TrackerIssue>;

    /// Lists the open issues at a stage the daemon tracks.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Tracker`] or [`Error::Http`] on query failure.
    fn list_open_issues(&self) -> Result<Vec<QueuedIssue>>;

    /// Lists closed issues that still carry a factory stage marker the tracker does not clear on close.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Tracker`], [`Error::Forge`], or [`Error::Http`] on query failure.
    fn list_closed_unreleased_issues(&self) -> Result<Vec<ClosedIssue>>;

    /// Removes `labels` from issue `id`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Tracker`], [`Error::Forge`], or [`Error::Http`] on failure.
    fn release_issue(&self, id: &IssueId, labels: &[String]) -> Result<()>;

    /// Moves an issue to the claimed stage and returns the change.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Tracker`] or [`Error::Http`] on transition failure.
    fn claim_issue(&self, id: &IssueId) -> Result<IssueTransition>;

    /// Records that `id` passed triage, and posts or updates `note` as its triage feedback when there is one. A tracker
    /// that stores a ready stage moves the issue there; GitHub leaves it in Todo for the daemon to claim.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Tracker`] or [`Error::Http`] on transition or comment failure.
    fn mark_ready(&self, id: &IssueId, note: Option<&str>) -> Result<()>;

    /// Takes `id` out of the claimed stage, back to where the maintainer refines it, then posts `note` as a new comment.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Tracker`], [`Error::Forge`], or [`Error::Http`] on transition or comment failure.
    fn drop_claim(&self, id: &IssueId, note: &str) -> Result<()>;

    /// Applies a failing verdict to `id` as `on_fail` says: moves it back to human refinement, dropping any claim, and
    /// posts or updates `reasons` in `by`'s name. An action that only comments leaves the issue's status where it is;
    /// GitHub then marks it `egregore:under-specified` so the daemon does not judge it again until the maintainer lifts
    /// the label.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Tracker`] or [`Error::Http`] if state update or commenting fails.
    fn mark_not_ready(&self, id: &IssueId, by: SentBackBy, reasons: &[String], on_fail: TriageOnFail) -> Result<()>;

    /// Posts `body` on `id` as a new comment and changes nothing else.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Tracker`] or [`Error::Http`] if commenting fails.
    fn comment_on_issue(&self, id: &IssueId, body: &str) -> Result<()>;

    /// Posts `comment` on `id`, adds `egregore:duplicate`, and closes it as completed. Posts the comment first and
    /// closes last, so a failure partway leaves the issue open for the maintainer to see.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Tracker`], [`Error::Forge`], or [`Error::Http`] if commenting, labelling, or closing fails.
    fn close_as_solved(&self, id: &IssueId, comment: &str) -> Result<()>;

    /// Writes `spec` into the collapsed spec section at the bottom of `id`'s description, replacing the section when
    /// one exists. Reads the description just before writing it back, so an edit made meanwhile survives.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Tracker`], [`Error::Forge`], or [`Error::Http`] if the description cannot be read or written.
    fn write_spec(&self, id: &IssueId, spec: &str) -> Result<()>;

    /// Moves `id` to `stage`, replacing any mutually exclusive stage label, status, or workflow state, and returns the
    /// change.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Tracker`], [`Error::Forge`], or [`Error::Http`] on transition failure, or [`Error::Tracker`]
    /// when the tracker holds no such stage.
    fn set_stage(&self, id: &IssueId, stage: Stage) -> Result<IssueTransition>;

    /// Reverts `id` to stage `to` and posts `note` explaining why, returning the transition applied.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Tracker`], [`Error::Forge`], or [`Error::Http`] on transition or comment failure.
    fn revert_stage(&self, id: &IssueId, to: Stage, note: &str) -> Result<IssueTransition>;

    /// Creates a new issue from `draft` and returns its assigned identifier.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Tracker`] or [`Error::Http`] on creation failure.
    fn create_issue(&self, draft: &IssueDraft) -> Result<IssueId>;
}

/// Code forge port for pull requests and their merges, CI runs, commit statuses, branch rulesets, auto-merge, and labels.
pub trait CodeForge: Sync {
    /// Returns the `owner/repo` target of this forge adapter.
    fn repo_id(&self) -> &RepoId;

    /// Returns the identity of the credentials this forge adapter authenticates with.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn authenticated_actor(&self) -> Result<AuthenticatedActor>;

    /// Posts a conversation comment on pull request `number`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn comment_on_pull_request(&self, number: u64, body: &str) -> Result<()>;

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

    /// Returns the URL of the latest completed CI run on `branch` when it failed, or `None` when it passed or no CI
    /// workflow exists.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn default_branch_failure(&self, branch: &str) -> Result<Option<String>>;

    /// Lists the Egregore workflow runs that finished as failed, newest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn list_failed_triage_runs(&self) -> Result<Vec<FailedTriageRun>>;

    /// Returns the first `Error:` line of run `run_id`'s failed job log, or `None` when the forge holds no such log or
    /// the log has no error line.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn first_error_line(&self, run_id: u64) -> Result<Option<String>>;

    /// Returns the state of pull requests for `branch`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn pr_state_for_branch(&self, branch: &str) -> Result<PullRequestBranchState>;

    /// Returns the open pull request whose head is `branch`, or else the newest one, or `None` when there is none.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure, or [`Error::Forge`] when a merged pull request carries
    /// no commit SHA.
    fn pull_request_for_branch(&self, branch: &str) -> Result<Option<BranchPullRequest>>;

    /// Returns the SHA of the commit at the tip of `branch`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn branch_head_sha(&self, branch: &str) -> Result<String>;

    /// Returns whether `ancestor` is `descendant` or one of its ancestors.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn contains_commit(&self, descendant: &str, ancestor: &str) -> Result<bool>;

    /// Merges pull request `number` by `method` while its head is still `head_sha`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] when the forge refuses the merge for any reason but a moved head.
    fn merge_pull_request(&self, number: u64, head_sha: &str, method: MergeMethod) -> Result<HeadGuarded>;

    /// Asks the forge to bring the base branch into pull request `number`'s branch, which it does asynchronously.
    /// GitHub merges the base in while the head is still `expected_head_sha`. GitLab rebases the branch and takes no
    /// expected SHA.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] when the forge refuses the update for any reason but a moved head.
    fn update_pull_request_branch(&self, number: u64, expected_head_sha: &str) -> Result<HeadGuarded>;

    /// Changes the base branch of pull request `number` to `base`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn change_pull_request_base(&self, number: u64, base: &str) -> Result<()>;

    /// Lists open pull/merge requests with head CI, `Review triage` verdict, and labels.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn list_open_pull_requests(&self) -> Result<Vec<OpenPullRequest>>;

    /// Lists every comment created at or after `since` (Unix epoch seconds) on the `watched` pull requests and issues,
    /// with each author's write access already resolved.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn list_comments_since(&self, since: u64, watched: &WatchedTargets) -> Result<Vec<ForgeComment>>;

    /// Lists pull/merge requests closed or merged at or after `since` (Unix epoch seconds).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn list_closed_pull_requests(&self, since: u64) -> Result<Vec<ClosedPullRequest>>;

    /// Reads the latest commit status named `context` on commit `sha`, or `None` when the commit has none.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn commit_status(&self, sha: &str, context: &str) -> Result<Option<CommitStatus>>;

    /// Opens a pull request and returns its number and URL.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn create_pull_request(&self, draft: &PullRequestDraft) -> Result<CreatedPullRequest>;

    /// Publishes a commit status.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn create_commit_status(&self, request: &CommitStatusRequest) -> Result<()>;

    /// Lists the repository's own active rulesets that apply to `branch`, leaving out rulesets it inherits.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] when the forge cannot be read or does not support rulesets.
    fn branch_rulesets(&self, branch: &str) -> Result<Vec<BranchRuleset>>;

    /// Makes ruleset `ruleset_id` require `check`, replacing any check with the same context, and lets the repository
    /// admin role bypass it. Keeps the ruleset's other rules and bypass actors.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn add_merge_rule(&self, ruleset_id: u64, check: &RequiredCheck) -> Result<()>;

    /// Creates a ruleset named `name` on `branch` that requires `check` and that only the repository admin role can
    /// bypass.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn create_merge_rule(&self, name: &str, branch: &str, check: &RequiredCheck) -> Result<()>;

    /// Lists the secret names in deployment environment `environment`, or `None` when the environment does not exist.
    /// Never returns secret values.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] when the forge cannot be read.
    fn environment_secret_names(&self, environment: &str) -> Result<Option<Vec<String>>>;

    /// Turns off auto-merge on a pull request node ID.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Forge`] or [`Error::Http`] on failure.
    fn disable_auto_merge(&self, pr_node_id: &str) -> Result<()>;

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

/// Classifier evaluation port implemented by Jev, local CLI harness voting, and local decision models.
pub trait ClassifierBackend {
    /// Returns the name triage feedback gives this classifier, such as `Jev`.
    fn label(&self) -> &str;

    /// Evaluates `request.questions` against `request.state`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Classifier`] or [`Error::Http`] on evaluation failure.
    fn evaluate(&self, request: &ClassificationRequest) -> Result<ClassificationResponse>;
}

/// A commit's abbreviated SHA and full message, as review triage reads them from a change's history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitMessage {
    pub sha: String,
    pub message: String,
}

/// Local git repository inspection port used by review triage and lints.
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

    /// Lists the commits reachable from `head` but not from `base`, newest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if `git log` fails.
    fn commit_messages(&self, repo_path: &Path, base: &str, head: &str) -> Result<Vec<CommitMessage>>;

    /// Computes the diff between `base` and `head`, setting aside the files `.gitattributes` at `base` marks generated,
    /// so a change cannot mark its own files generated.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if `git diff` fails.
    fn diff(&self, repo_path: &Path, base: &str, head: &str) -> Result<ChangeDiff>;

    /// Computes the diff from `base` to the working tree's tracked files, staged or not, setting aside the files
    /// `.gitattributes` at `base` marks generated.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if `git diff` fails.
    fn working_tree_diff(&self, repo_path: &Path, base: &str) -> Result<ChangeDiff>;

    /// Returns a commit holding the working tree's tracked files, staged or not, without moving any ref, or `HEAD` itself
    /// when nothing differs from it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if git cannot record the snapshot.
    fn snapshot_working_tree(&self, repo_path: &Path) -> Result<String>;
}

/// Git worktree lifecycle manager port.
pub trait WorktreeManager: Sync {
    /// Lists worktrees currently checked out under `<repo_path>/.agents/worktrees/`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] on git worktree inspection failure.
    fn list_managed(&self, repo_path: &Path) -> Result<Vec<Checkout>>;

    /// Lists every checkout of `repo_path` that has a branch, the main checkout included.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] on git worktree inspection failure.
    fn list_checkouts(&self, repo_path: &Path) -> Result<Vec<Checkout>>;

    /// Opens or reuses a worktree at `<repo_path>/.agents/worktrees/<slug>` off `origin/<default_branch>`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if git worktree creation fails.
    fn open_or_reuse(&self, repo_path: &Path, default_branch: &str, slug: &str, branch: &str) -> Result<PathBuf>;

    /// Opens or reuses a worktree at `<repo_path>/.agents/worktrees/<slug>` holding the head of `origin/<head_ref>`, the
    /// head branch of an existing pull request.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if the fetch or worktree creation fails, or if a local `head_ref` has diverged from the
    /// pull request's head.
    fn open_for_pull_request(&self, repo_path: &Path, slug: &str, head_ref: &str) -> Result<PathBuf>;

    /// Writes `fingerprint` into the git directory of `worktree`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if the git directory cannot be found or written.
    fn write_fingerprint(&self, worktree: &Path, fingerprint: &Fingerprint) -> Result<()>;

    /// Reads the fingerprint in the git directory of `worktree`, `None` when there is none or it does not parse.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if the git directory cannot be found or the file cannot be read.
    fn read_fingerprint(&self, worktree: &Path) -> Result<Option<Fingerprint>>;

    /// Returns whether `worktree` has uncommitted modifications.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if git status fails.
    fn is_dirty(&self, worktree: &Path) -> Result<bool>;

    /// Lists commits checked out in `worktree` that no remote-tracking branch holds, newest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if `git log` fails.
    fn unpushed_commits(&self, worktree: &Path) -> Result<Vec<CommitMessage>>;

    /// Returns whether `worktree`'s `HEAD` has commits that `base` does not, pushed or not.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if `git rev-list` fails.
    fn has_commits_beyond(&self, worktree: &Path, base: &str) -> Result<bool>;

    /// Removes `worktree` and deletes its local `branch`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Git`] if removal fails.
    fn remove_worktree(&self, repo_path: &Path, worktree: &Path, branch: &str) -> Result<()>;

    /// Returns the shared Cargo target directory path for `repo_path`.
    fn shared_target_dir(&self, repo_path: &Path) -> PathBuf;
}

/// Terminal launcher and process orchestrator port (implemented via Herdr `hc`).
pub trait HarnessLauncher: Sync {
    /// Lists live terminals currently managed by the factory.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] or [`Error::Io`] on query failure.
    fn list_terminals(&self) -> Result<Vec<TerminalInfo>>;

    /// Spawns a coding agent inside `spec.worktree` and waits until it starts working.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] or [`Error::Validation`] if launching fails unexpectedly.
    fn launch(&self, spec: &AgentLaunchSpec) -> Result<LaunchOutcome>;

    /// Spawns the long-lived demiurge terminal in `spec.cwd` without `egregore.harness`, returning `RateLimited` only
    /// on a real rate-limit or usage-limit refusal.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`], [`Error::Validation`], or [`Error::Config`] if launching fails or times out.
    fn launch_demiurge(&self, spec: &DemiurgeLaunchSpec) -> Result<LaunchOutcome>;

    /// Submits `text` to the terminal at `address` as if typed.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] or [`Error::Config`] if the terminal does not take the text.
    fn send(&self, address: &str, text: &str) -> Result<()>;

    /// Terminates and removes terminal `address`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] on failure.
    fn kill_and_remove(&self, address: &str) -> Result<()>;

    /// Names the Herdr tab of each agent terminal in `terminals` whose tab still has Herdr's positional name, returning
    /// the tabs it named. Returns none when the Herdr app does not answer.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] or [`Error::Config`] when the Herdr app answers with something unreadable.
    fn name_pending_tabs(&self, terminals: &[TerminalInfo]) -> Result<Vec<NamedTab>>;
}

/// Port for notifying the maintainer when an agent records a new decision.
pub trait Notifier: Sync {
    /// Returns the adapter channel name (for example `"discord"` or `"herdr"`).
    fn name(&self) -> &'static str;

    /// Sends one notification for `notification`, returning external channel/message IDs when applicable.
    ///
    /// # Errors
    ///
    /// Returns an error if delivery fails.
    fn notify(&self, notification: &DecisionNotification) -> Result<NotificationReceipt>;
}

/// Read-only port for polling maintainer replies from an external notification channel.
pub trait DecisionReplyReader: Sync {
    /// Returns the channel name matching [`Notifier::name`] (for example `"discord"`).
    fn channel_name(&self) -> &'static str;

    /// Returns the maintainer's external author ID expected on valid replies.
    fn expected_author_id(&self) -> &str;

    /// Reads messages from `external_channel_id` strictly newer than `after_message_id`, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] if polling the external channel fails.
    fn read_replies(
        &self,
        external_channel_id: &str,
        after_message_id: Option<&str>,
    ) -> Result<Vec<InboundDecisionMessage>>;
}

/// OS power-management inhibitor preventing idle/lid-close sleep while coding agents are active.
pub trait SleepInhibitor {
    /// Acquires (or keeps holding) the sleep inhibitor with human-readable `reason`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] if the platform inhibitor command fails to spawn.
    fn acquire(&mut self, reason: &str) -> Result<()>;

    /// Releases the sleep inhibitor if currently held.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] if releasing or reaping the inhibitor fails.
    fn release(&mut self) -> Result<()>;

    /// Returns whether the sleep inhibitor is currently active.
    fn is_active(&self) -> bool;
}

/// Log the daemon writes as it acts and observes: one timestamped line per event in `daemon.log`.
pub trait DaemonLog {
    /// Writes `event` to `daemon.log` as one line that starts with the current local time.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] if the line cannot be written.
    fn record(&self, event: &DaemonEvent<'_>) -> Result<()>;

    /// Formats `epoch_secs` in the local time form that starts each `daemon.log` line.
    fn local_time(&self, epoch_secs: u64) -> String;

    /// Returns the path of `daemon.log`, or `None` when this log writes to the console alone.
    fn path(&self) -> Option<&Path>;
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

    /// Records the start of a dispatched agent run.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on insertion failure.
    fn record_run_start(&self, record: &RunRecord) -> Result<()>;

    /// Stores `fingerprint` for `issue` in `repo` unless one is stored already, and returns the stored one.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on storage failure.
    fn record_fingerprint(&self, repo: &RepoId, issue: &IssueId, fingerprint: &Fingerprint) -> Result<Fingerprint>;

    /// Returns every issue fingerprint stored for `repo`, reading each issue as one of `tracker`'s.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure, or an error for a stored issue or fingerprint that does not parse.
    fn fingerprints(&self, repo: &RepoId, tracker: TrackerKind) -> Result<Vec<(IssueId, Fingerprint)>>;

    /// Returns whether `harness` is currently under an active rate-limit cooldown at `now_epoch_secs`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    fn is_harness_in_cooldown(&self, harness: &str, now_epoch_secs: u64) -> Result<bool>;

    /// Records a cooldown deadline (Unix epoch seconds) and error summary for `harness`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on write failure.
    fn set_harness_cooldown(&self, harness: &str, until_epoch_secs: u64, reason: &str) -> Result<()>;

    /// Returns prior CI repair attempts recorded for `(repo, pr_number, head_sha)`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    fn ci_repair_attempts(&self, repo: &str, pr_number: u64, head_sha: &str) -> Result<u32>;

    /// Records a CI repair dispatch attempt and returns the updated attempt count.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on write failure.
    fn record_ci_repair_attempt(
        &self,
        repo: &str,
        pr_number: u64,
        head_sha: &str,
        workflow_name: &str,
        failed_at: &str,
    ) -> Result<u32>;

    /// Returns the commit status verdict last handed to the implementing agent for `(repo, pr_number, head_sha)`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    fn handed_over_verdict(&self, repo: &str, pr_number: u64, head_sha: &str) -> Result<Option<StatusVerdict>>;

    /// Records `verdict` as handed to the implementing agent for `(repo, pr_number, head_sha)`, replacing the last one.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on write failure.
    fn record_handed_over_verdict(
        &self,
        repo: &str,
        pr_number: u64,
        head_sha: &str,
        verdict: &StatusVerdict,
    ) -> Result<()>;

    /// Records `submission`, replacing an earlier submission for the same issue and claim episode.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on write failure.
    fn record_spec_submission(&self, submission: &SpecSubmission) -> Result<()>;

    /// Returns whether a spec was submitted for `issue` in `repo` during claim `episode`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    fn spec_submitted(&self, repo: &RepoId, issue: &IssueId, episode: u64) -> Result<bool>;

    /// Records `resolution`, replacing an earlier resolution for the same issue and claim episode.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on write failure.
    fn record_resolution(&self, resolution: &Resolution) -> Result<()>;

    /// Returns the latest resolution recorded on `branch` in `repo`, if any, reading its issue as one of `tracker`'s.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure, or an error for a stored issue that does not parse for `tracker`.
    fn resolution_on_branch(&self, repo: &RepoId, branch: &str, tracker: TrackerKind) -> Result<Option<Resolution>>;

    /// Returns whether the daemon has applied the effect named by `key`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    fn is_effect_applied(&self, key: &EffectKey) -> Result<bool>;

    /// Records that the daemon applied the effect named by `key` at `applied_at` (Unix epoch seconds).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on write failure.
    fn record_effect(&self, key: &EffectKey, applied_at: u64) -> Result<()>;

    /// Returns every applied effect of `kind` on `subject`, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    fn applied_effects(&self, kind: &str, subject: &str) -> Result<Vec<AppliedEffect>>;

    /// Returns the activity marks saved by the last pass.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    fn load_agent_activity(&self) -> Result<Vec<ActivityMark>>;

    /// Replaces every saved activity mark with `marks`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on write failure.
    fn save_agent_activity(&self, marks: &[ActivityMark]) -> Result<()>;

    /// Counts the applied effects of `kind` on `subject` across every event.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    fn count_effects(&self, kind: &str, subject: &str) -> Result<u64>;

    /// Loads the persisted mirror cursors and observed pull requests for `repo`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    fn load_project_mirror(&self, repo: &RepoId) -> Result<ProjectMirrorState>;

    /// Replaces the persisted mirror cursors and observed pull requests for `repo`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on write failure.
    fn save_project_mirror(&self, repo: &RepoId, state: &ProjectMirrorState) -> Result<()>;

    /// Records that the daemon asked the forge to bring the default branch into a pull request in `repo`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on write failure.
    fn record_branch_update(&self, repo: &RepoId, update: &BranchUpdate) -> Result<()>;

    /// Returns the latest branch update recorded for each pull request in `repo`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    fn latest_branch_updates(&self, repo: &RepoId) -> Result<Vec<BranchUpdate>>;

    /// Records that pull request `pr_number` in `repo` is stacked on `base_ref`, keeping the bases it was recorded on
    /// before.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on write failure.
    fn record_stacked_base(&self, repo: &RepoId, pr_number: u64, base_ref: &str, recorded_at: u64) -> Result<()>;

    /// Returns every base each pull request in `repo` was recorded as stacked on, oldest first per pull request.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    fn stacked_bases(&self, repo: &RepoId) -> Result<Vec<StackedBase>>;

    /// Replaces `repo`'s held messages with `held`. A message still held keeps the time it was first held, and a new
    /// one is held from `at_epoch_secs`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on write failure.
    fn replace_held_messages(&self, repo: &str, held: &[HeldMessage], at_epoch_secs: u64) -> Result<()>;

    /// Returns `repo`'s held messages, each with the time it was first held.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    fn held_messages(&self, repo: &str) -> Result<Vec<(HeldMessage, u64)>>;

    /// Inserts or increments a deduplicated snag by `fingerprint`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on storage failure.
    fn upsert_snag(&self, fingerprint: &str, input: &SnagInput) -> Result<SnagRecord>;

    /// Stores the filed GitHub issue number for a deduplicated snag.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on update failure.
    fn link_snag_issue(&self, fingerprint: &str, issue_number: u64) -> Result<()>;

    /// Lists the most recently updated snags.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    fn list_recent_snags(&self, limit: usize) -> Result<Vec<SnagRecord>>;

    /// Returns the timestamp cursor from the last delivered digest, if any.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    fn last_digest_cursor(&self) -> Result<Option<String>>;

    /// Records delivery of a digest covering events up to `cursor_at`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on write failure.
    fn record_digest_sent(&self, sent_at: &str, cursor_at: &str) -> Result<()>;

    /// Aggregates runs, triages, repairs, classifier overrides, and recent snags since `since_iso`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    fn digest_snapshot(&self, since_iso: Option<&str>) -> Result<DigestSnapshot>;

    /// Records a new pending decision from an agent and returns its assigned ID.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on storage failure.
    fn record_decision(&self, decision: &NewDecision) -> Result<u64>;

    /// Returns the decision with `id`, or `None` when no row exists.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query or decode failure.
    fn get_decision(&self, id: u64) -> Result<Option<DecisionRecord>>;

    /// Lists recorded decisions matching `filter`, ordered oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query or decode failure.
    fn list_decisions(&self, filter: DecisionFilter) -> Result<Vec<DecisionRecord>>;

    /// Counts pending decisions for `issue` in `repo`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    fn pending_decisions_count(&self, repo: &RepoId, issue: &IssueId) -> Result<u64>;

    /// Records an answer on a pending decision.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] if the row is missing, already answered, or cannot be updated.
    fn record_decision_answer(
        &self,
        id: u64,
        answer: &str,
        answered_at_epoch_secs: u64,
        delivery: DeliveryStatus,
    ) -> Result<()>;

    /// Updates the delivery status of an answered decision.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] if the row is missing, unanswered, or cannot be updated.
    fn set_decision_delivery(&self, id: u64, delivery: DeliveryStatus) -> Result<()>;

    /// Returns the number of the open pull request the last mirror pass saw on `branch` in `repo`, if any.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    fn open_pull_request_on_branch(&self, repo: &RepoId, branch: &str) -> Result<Option<u64>>;

    /// Lists every effect of `kind` the daemon applied, with its subject, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    fn effects_of_kind(&self, kind: &str) -> Result<Vec<RecordedEffect>>;

    /// Returns whether `(harness, model)` is currently under an active rate-limit cooldown at `now_epoch_secs`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    fn is_model_in_cooldown(&self, harness: &str, model: &str, now_epoch_secs: u64) -> Result<bool>;

    /// Records a per-model cooldown deadline (Unix epoch seconds) and error summary.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on write failure.
    fn set_model_cooldown(&self, harness: &str, model: &str, until_epoch_secs: u64, reason: &str) -> Result<()>;

    /// Records that the demiurge reviewed the spec for `(repo, issue, episode)`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on write failure.
    fn record_spec_review(
        &self,
        repo: &RepoId,
        issue: &IssueId,
        episode: u64,
        outcome: SpecReviewOutcome,
        reviewed_at_epoch_secs: u64,
    ) -> Result<()>;

    /// Returns whether the spec for `(repo, issue, episode)` has been reviewed.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    fn spec_reviewed(&self, repo: &RepoId, issue: &IssueId, episode: u64) -> Result<bool>;

    /// Records external notification metadata for a decision so replies can be matched back to it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on write failure.
    fn record_decision_notification(&self, record: &DecisionNotificationRecord) -> Result<()>;

    /// Lists recorded notifications for `channel`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    fn list_decision_notifications(&self, channel: &str) -> Result<Vec<DecisionNotificationRecord>>;

    /// Returns the last processed message cursor for `(channel, external_channel_id)`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    fn notification_cursor(&self, channel: &str, external_channel_id: &str) -> Result<Option<String>>;

    /// Persists the last processed message cursor for `(channel, external_channel_id)`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on write failure.
    fn set_notification_cursor(&self, channel: &str, external_channel_id: &str, cursor: &str) -> Result<()>;
}

/// A secret found by a [`SecretScanner`]. It carries only the rule that matched, so the secret never leaves the
/// scanner's adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretFinding {
    pub rule_id: String,
}

/// Why a [`SecretScanner`] produced no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanFailure {
    /// The scanner is not installed, so nothing can be checked.
    NotInstalled,
    /// The scanner ran and failed, so its answer cannot be trusted.
    Failed(String),
}

/// Finds secrets in text, such as a command an agent is about to run or a file it is about to send.
pub trait SecretScanner {
    /// Returns every secret in `text`.
    ///
    /// # Errors
    ///
    /// Returns [`ScanFailure::NotInstalled`] when the scanner is missing and [`ScanFailure::Failed`] when it fails.
    fn scan(&self, text: &str) -> std::result::Result<Vec<SecretFinding>, ScanFailure>;
}

#[cfg(test)]
mod tests {
    use super::{CiFailure, HeadCi, IssueId, RepoId, StatusVerdict};
    use crate::config::TrackerKind;

    #[test]
    fn a_ci_state_reads_as_words_and_its_summary_key_drops_a_failed_runs_url() {
        let failed = HeadCi::Failed(CiFailure {
            workflow_name: "CI".to_owned(),
            run_url: "https://ci.example/runs/2".to_owned(),
            failed_at_epoch_secs: 0,
            has_newer_run: false,
        });
        let states = [HeadCi::Unfinished, HeadCi::Passed, failed, HeadCi::Other("cancelled".to_owned())];

        let described: Vec<String> = states.iter().map(HeadCi::describe).collect();
        let keyed: Vec<String> = states.iter().map(|ci| HeadCi::describe_key(&ci.summary_key()).to_owned()).collect();

        assert_eq!(described, ["unfinished", "passed", "failed in https://ci.example/runs/2", "cancelled"]);
        assert_eq!(keyed, ["unfinished", "passed", "failed", "cancelled"]);
    }

    #[test]
    fn a_verdict_reads_as_its_state_and_its_description_when_it_has_one() {
        let verdict = |description: &str| StatusVerdict {
            state: "success".to_owned(),
            description: description.to_owned(),
            creator: Some("github-actions[bot]".to_owned()),
        };

        assert_eq!(verdict("Approved by the maintainer").describe(), "success: Approved by the maintainer");
        assert_eq!(verdict("").describe(), "success");
    }

    #[test]
    fn repo_id_parses_valid_slug_and_rejects_malformed_ones() {
        let parsed = RepoId::parse("xarillian/egregore").expect("valid slug");
        assert_eq!(parsed.owner, "xarillian");
        assert_eq!(parsed.name, "egregore");
        assert_eq!(parsed.to_string(), "xarillian/egregore");

        let nested = RepoId::parse("acme/platform/payments").expect("nested gitlab subgroup");
        assert_eq!(nested.owner, "acme/platform");
        assert_eq!(nested.name, "payments");
        assert_eq!(nested.to_string(), "acme/platform/payments");

        assert!(RepoId::parse("xarillian").is_err());
        assert!(RepoId::parse("/egregore").is_err());
        assert!(RepoId::parse("xarillian/").is_err());
        assert!(RepoId::parse("acme//payments").is_err());
        assert!(RepoId::parse("a/b c").is_err());
    }

    #[test]
    fn repo_id_reads_the_slug_from_https_ssh_and_scp_remotes() {
        let slug = |url: &str| RepoId::from_remote_url(url).map(|repo| repo.to_string()).expect("remote slug");
        assert_eq!(slug("https://github.com/acme/widgets.git"), "acme/widgets");
        assert_eq!(slug("https://gitlab.example.com/platform/billing-service/"), "platform/billing-service");
        assert_eq!(slug("ssh://git@gitlab.example.com:2222/group/sub/repo.git"), "group/sub/repo");
        assert_eq!(slug("git@github.com:acme/widgets.git"), "acme/widgets");
        assert!(RepoId::from_remote_url("/srv/git/widgets").is_err());
        assert!(RepoId::from_remote_url("https://github.com/widgets").is_err());
    }

    #[test]
    fn issue_id_parses_for_github_gitlab_and_linear() {
        assert_eq!(IssueId::parse_for_tracker("42", TrackerKind::GitHub).expect("gh"), IssueId::GitHub(42));
        assert_eq!(IssueId::parse_for_tracker("#42", TrackerKind::GitHub).expect("gh hash"), IssueId::GitHub(42));
        assert!(IssueId::parse_for_tracker("CHR-42", TrackerKind::GitHub).is_err());

        assert_eq!(IssueId::parse_for_tracker("42", TrackerKind::GitLab).expect("gl"), IssueId::GitLab(42));
        assert_eq!(IssueId::parse_for_tracker("#42", TrackerKind::GitLab).expect("gl hash"), IssueId::GitLab(42));
        assert!(IssueId::parse_for_tracker("CHR-42", TrackerKind::GitLab).is_err());

        assert_eq!(
            IssueId::parse_for_tracker("chr-197", TrackerKind::Linear).expect("linear"),
            IssueId::Linear("CHR-197".to_owned())
        );
        assert!(IssueId::parse_for_tracker("197", TrackerKind::Linear).is_err());
    }
}
