//! Code forge port and pull request, CI, commit status, ruleset, and comment types.

use std::fmt;

use egregore_contracts::work::LinesChanged;
use serde::Deserialize;

use crate::config::{ForgeKind, MergeMethod};
use crate::error::Result;
use crate::labels::LabelSpec;
use crate::triage::review_rules::{CheckConclusion, SignOff};

use super::{AuthenticatedActor, RepoId};

/// The login GitHub gives review triage, which posts its status with a workflow's `GITHUB_TOKEN`.
const REVIEW_TRIAGE_LOGIN: &str = "github-actions[bot]";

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

impl PullRequestBranchState {
    /// Returns the state of a branch whose open, or else newest, pull request is `pull_request`.
    #[must_use]
    pub const fn of(pull_request: Option<&BranchPullRequest>) -> Self {
        match pull_request {
            None => Self::None,
            Some(BranchPullRequest { state: BranchPullRequestState::Open, .. }) => Self::Open,
            Some(BranchPullRequest { state: BranchPullRequestState::Merged { .. }, .. }) => Self::Merged,
            Some(BranchPullRequest { state: BranchPullRequestState::Closed, .. }) => Self::Closed,
        }
    }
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

impl PullRequestOrigin {
    /// Compares the IDs of the repositories the head and base branches live in. A missing ID reads as a fork, so a pull
    /// request from a deleted fork is never taken for the repository's own.
    #[must_use]
    pub fn of_repositories(head: Option<u64>, base: Option<u64>) -> Self {
        match (head, base) {
            (Some(head), Some(base)) if head == base => Self::SameRepository,
            _ => Self::Fork,
        }
    }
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

/// State of a commit status. A pending status neither passes nor fails its commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusState {
    Success,
    Failure,
    Pending,
}

impl StatusState {
    /// Returns the state as GitHub's and Forgejo's status APIs spell it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Pending => "pending",
        }
    }
}

impl From<CheckConclusion> for StatusState {
    fn from(conclusion: CheckConclusion) -> Self {
        match conclusion {
            CheckConclusion::Success => Self::Success,
            CheckConclusion::ActionRequired => Self::Failure,
        }
    }
}

/// Payload for publishing a commit status on a pull request head commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitStatusRequest {
    pub context: String,
    pub sha: String,
    pub state: StatusState,
    /// Where the status links for details, or empty when it links nowhere.
    pub target_url: String,
    pub description: String,
}

/// A status check a branch ruleset requires before a pull request merges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequiredCheck {
    pub context: String,
    pub source: CheckSource,
}

/// Whose status satisfies a required check. A status anyone else posts under the same context does not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckSource {
    Anyone,
    /// The forge's own CI, which is GitHub Actions on GitHub.
    ForgeCi,
    /// The GitHub App with this id.
    App(u64),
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

/// Maximum character length of a cleaned job log tail included in a CI repair prompt (strictly under 4,000).
pub const JOB_LOG_TAIL_MAX_CHARS: usize = 3_999;

/// Tail of a failed CI job's log, cleaned of timestamps and ANSI escape sequences and kept within
/// [`JOB_LOG_TAIL_MAX_CHARS`] characters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobLog {
    pub job_name: String,
    pub tail: String,
}

/// Latest completed CI state for an open pull request's head commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeadCi {
    Unfinished,
    /// Every workflow's latest run on the head passed, no job of those runs was cancelled, and no run is active.
    /// GitLab passes over an active pipeline older than the one that passed.
    Passed,
    /// A workflow's latest run failed. On GitLab and Forgejo, a cancelled run counts as failed.
    Failed(CiFailure),
    /// CI ended another way, such as `cancelled` for a run that passed although one of its jobs was cancelled.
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

    /// Returns the state as the mirror keeps it between passes.
    #[must_use]
    pub fn summary(&self) -> CiSummary {
        match self {
            Self::Unfinished => CiSummary::Unfinished,
            Self::Passed => CiSummary::Passed,
            Self::Failed(failure) => CiSummary::Failed { run_url: failure.run_url.clone() },
            Self::Other(conclusion) => CiSummary::Other(conclusion.clone()),
        }
    }
}

/// A head's CI state as the mirror keeps it between passes. A failure keeps only its run's URL, so a newer failed run
/// reads as a change and the failure's other details do not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CiSummary {
    Unfinished,
    Passed,
    Failed { run_url: String },
    Other(String),
}

impl CiSummary {
    /// Returns the state in words, leaving out a failed run's URL.
    #[must_use]
    pub fn describe(&self) -> &str {
        match self {
            Self::Unfinished => "unfinished",
            Self::Passed => "passed",
            Self::Failed { .. } => "failed",
            Self::Other(conclusion) => conclusion,
        }
    }
}

/// Failed non-triage CI run on a pull request's head commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiFailure {
    pub workflow_name: String,
    pub run_url: String,
    /// Forge ID for the failed run, or `None` on forges whose logs the daemon does not read.
    pub run_id: Option<u64>,
    pub failed_at_epoch_secs: u64,
    pub has_newer_run: bool,
}

/// How a workflow run that judged a pull request's code ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunOutcome {
    Passed,
    Failed,
}

/// Workflow run on any head of a pull request that passed or failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishedRun {
    pub outcome: RunOutcome,
    pub head_sha: String,
    /// When the run started, or when it was created on forges that serve no start time.
    pub started_at_epoch_secs: u64,
    /// When the run ended, or when it was created on forges that serve no end time.
    pub finished_at_epoch_secs: u64,
}

/// Commit status that the triage workflow posts on a pull request's head commit, such as `Review triage` or `Lints`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusVerdict {
    /// The forge's own word for the state, such as `success` or `failure`.
    pub state: String,
    pub description: String,
    pub source: StatusSource,
}

/// Where a verdict was read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusSource {
    /// A commit status, with the login of whoever created it as REST names it (`github-actions[bot]` for GitHub
    /// Actions), or `None` where the forge does not name one.
    Forge(Option<String>),
    /// The verdict the daemon reached and stored in its ledger, which nobody else can write.
    Ledger,
}

impl StatusVerdict {
    /// Returns the verdict that the ledger stores as `conclusion`, in the words of a commit status.
    #[must_use]
    pub fn stored(conclusion: CheckConclusion, description: String) -> Self {
        Self { state: StatusState::from(conclusion).as_str().to_owned(), description, source: StatusSource::Ledger }
    }

    /// Returns whether the verdict lets the pull request merge.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.state == "success"
    }

    /// Returns whether the verdict is a failure, under any forge's name for one.
    #[must_use]
    pub fn failed(&self) -> bool {
        // GitLab names the state `failed` where GitHub and Forgejo name it `failure`.
        matches!(self.state.as_str(), "failure" | "failed")
    }

    /// Returns whether the daemon stored the verdict, or a trusted CI actor for `forge` created the status.
    ///
    /// On GitHub, only `github-actions[bot]` is trusted so a status posted by any other token is ignored.
    #[must_use]
    pub fn is_trusted_triage_status(&self, forge: ForgeKind, maintainer: &str) -> bool {
        match &self.source {
            StatusSource::Ledger => true,
            StatusSource::Forge(login) => is_triage_login(login.as_deref(), forge, maintainer),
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

/// Returns whether `login` is the one the triage workflow writes as on `forge`. GitLab names no one login.
fn is_triage_login(login: Option<&str>, forge: ForgeKind, maintainer: &str) -> bool {
    match forge {
        ForgeKind::GitHub => login == Some(REVIEW_TRIAGE_LOGIN),
        ForgeKind::GitLab => true,
        // The daemon writes with the maintainer's token, so any other login is untrusted.
        ForgeKind::Forgejo => login == Some(maintainer),
    }
}

/// Longest commit status description GitHub accepts.
pub const STATUS_DESCRIPTION_MAX_CHARS: usize = 140;

/// Comment that may carry a report a triage job keeps on a pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportComment {
    pub id: u64,
    pub author: String,
    pub body: String,
}

impl ReportComment {
    /// Returns whether the comment's author may post a report on `forge`: the login whose statuses are trusted. On
    /// GitLab every author [`CodeForge::report_comments`] returns has write access.
    #[must_use]
    pub fn is_from_triage(&self, forge: ForgeKind, maintainer: &str) -> bool {
        is_triage_login(Some(&self.author), forge, maintainer)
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
    /// Unix epoch seconds, or `None` when the forge gave no time.
    pub opened_at: Option<u64>,
    pub head_sha: String,
    pub head_ref: String,
    pub base_ref: String,
    pub labels: Vec<String>,
    pub ci: HeadCi,
    pub review_triage: Option<StatusVerdict>,
    /// The head commit's `Lints` status.
    pub lints: Option<CommitStatus>,
    /// Description, empty when the pull request has none.
    pub body: String,
    pub label_actors: Vec<LabelActor>,
    pub mergeable: Mergeability,
    /// Whether the maintainer approved the head commit.
    pub approval: Approval,
    pub origin: PullRequestOrigin,
    /// Whether a review thread on the pull request is unresolved. GitLab and Forgejo read threads only on a pull request
    /// that could merge, and report `false` for the rest. On GitLab that takes a passed `Review triage`, and on Forgejo
    /// either that or the maintainer's approval.
    pub unresolved_threads: bool,
}

/// Whether the maintainer signed off on a pull request head, apart from any review triage verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Approval {
    #[default]
    None,
    /// The maintainer approved the head commit, which lets it merge without a triage verdict.
    Maintainer,
}

impl Approval {
    /// Returns whether the maintainer approved the head.
    #[must_use]
    pub const fn is_maintainer(self) -> bool {
        matches!(self, Self::Maintainer)
    }
}

/// Why a pull request may merge: a passing triage verdict, or the maintainer's own approval of the head.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeBasis {
    ReviewTriage,
    MaintainerApproval,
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
    /// Maintainer sign-off on `old_head_sha`, which the new head invalidates.
    pub prior_approval: Approval,
}

impl BranchUpdate {
    /// Returns whether `pr` is the updated pull request and its head has moved since the update was asked for.
    #[must_use]
    pub fn has_landed_on(&self, pr: &OpenPullRequest) -> bool {
        self.pr_number == pr.number && self.old_head_sha != pr.head_sha
    }
}

/// Pull or merge request closed or merged since the previous mirror cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedPullRequest {
    pub number: u64,
    pub title: String,
    /// The address of its web page.
    pub url: String,
    pub head_ref: String,
    pub base_ref: String,
    pub labels: Vec<String>,
    pub merged: bool,
    pub closed_at_epoch_secs: u64,
    /// Description, empty when the pull request has none.
    pub body: String,
}

/// Open pull request the last pass saw, kept to find the pull request of a branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedPr {
    pub number: u64,
    pub head_ref: String,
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

/// Code forge port for pull requests and their merges, CI runs, commit statuses, branch rulesets, auto-merge, and labels.
pub trait CodeForge: Sync {
    /// Returns the `owner/repo` target of this forge adapter.
    fn repo_id(&self) -> &RepoId;

    /// Returns the identity of the credentials this forge adapter authenticates with.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn authenticated_actor(&self) -> Result<AuthenticatedActor>;

    /// Posts a conversation comment on pull request `number`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn comment_on_pull_request(&self, number: u64, body: &str) -> Result<()>;

    /// Lists the conversation comments on pull request `number` that open with `opening`, oldest first, reading every
    /// page. GitLab leaves out comments whose author has no write access.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn report_comments(&self, number: u64, opening: &str) -> Result<Vec<ReportComment>>;

    /// Returns the web address of pull request `number`.
    fn pull_request_url(&self, number: u64) -> String;

    /// Replaces the body of conversation comment `comment_id` on pull request `number`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn edit_pull_request_comment(&self, number: u64, comment_id: u64, body: &str) -> Result<()>;

    /// Fetches pull request `number`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn get_pull_request(&self, number: u64) -> Result<PullRequest>;

    /// Returns how many lines pull request `number` adds and removes, or `None` when the forge leaves a file out of the
    /// diff that it serves, as GitLab does for a large one.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn pull_request_size(&self, number: u64) -> Result<Option<LinesChanged>>;

    /// Finds the open pull request whose head commit matches `sha`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn find_open_pr_for_commit(&self, sha: &str) -> Result<Option<u64>>;

    /// Asks the forge to run review triage for pull request `number` at `head_sha`, from `default_branch`.
    ///
    /// Forges that start review triage from their own events refuse this.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn dispatch_review_triage(&self, number: u64, head_sha: &str, default_branch: &str) -> Result<()>;

    /// Lists reviews on pull request `number`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn list_pr_reviews(&self, number: u64) -> Result<Vec<PrReview>>;

    /// Posts an approving review of `head_sha` on pull request `number`, in the name of the account that the adapter
    /// authenticates as.
    ///
    /// GitHub and Forgejo record the review on `head_sha` even when the head has moved, where it approves nothing. Only
    /// GitLab answers [`HeadGuarded::HeadMoved`].
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure, such as a refused review.
    fn approve_pull_request(&self, number: u64, head_sha: &str) -> Result<HeadGuarded>;

    /// Lists timeline label events on pull request `number`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn list_issue_events(&self, number: u64) -> Result<Vec<IssueEvent>>;

    /// Fetches the latest `CI` workflow run for `sha`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn latest_ci_run(&self, sha: &str) -> Result<Option<CiRun>>;

    /// Returns a time by which `sha` had been pushed, in the forge's own format, or `None` when no CI run shows one.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn head_pushed_by(&self, sha: &str) -> Result<Option<String>>;

    /// Returns the URL of the newest CI run on `branch` that passed, failed, or timed out, when it did not pass.
    ///
    /// Passes over cancelled, skipped, and unfinished runs. Returns `None` when that run passed, and when the newest
    /// page of runs has no such run.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn default_branch_failure(&self, branch: &str) -> Result<Option<String>>;

    /// Lists the runs of `workflow_name` that passed or failed on any head of `pr`, in no set order.
    ///
    /// Leaves out cancelled, skipped, and unfinished runs. Reads one page of the newest runs, so older runs can be
    /// missing. Each attempt of a re-run counts as a run on forges that keep them apart.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn finished_workflow_runs(&self, pr: &OpenPullRequest, workflow_name: &str) -> Result<Vec<FinishedRun>>;

    /// Lists the Egregore workflow runs that finished as failed, newest first.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn list_failed_triage_runs(&self) -> Result<Vec<FailedTriageRun>>;

    /// Returns the first `Error:` line of run `run_id`'s failed job log, or `None` when the forge holds no such log or
    /// the log has no error line.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn first_error_line(&self, run_id: u64) -> Result<Option<String>>;

    /// Returns the tail of each failed job's log for run `run_id`, in the forge's job order.
    ///
    /// Forges whose logs the daemon does not read return an empty list.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] when the run's jobs or a failed job's
    /// log cannot be read.
    fn failed_job_logs(&self, run_id: u64) -> Result<Vec<JobLog>>;

    /// Returns the open pull request whose head is `branch`, or else the newest one, or `None` when there is none.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure, or [`crate::error::Error::Forge`] when a merged pull request carries
    /// no commit SHA.
    fn pull_request_for_branch(&self, branch: &str) -> Result<Option<BranchPullRequest>>;

    /// Returns the name of the repository's default branch.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure, or for a repository without
    /// a branch.
    fn default_branch(&self) -> Result<String>;

    /// Returns the SHA of the commit at the tip of `branch`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn branch_head_sha(&self, branch: &str) -> Result<String>;

    /// Returns whether `ancestor` is `descendant` or one of its ancestors.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn contains_commit(&self, descendant: &str, ancestor: &str) -> Result<bool>;

    /// Merges pull request `number` by `method` while its head is still `head_sha`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] when the forge refuses the merge for any reason but a moved head.
    fn merge_pull_request(&self, number: u64, head_sha: &str, method: MergeMethod) -> Result<HeadGuarded>;

    /// Asks the forge to bring the base branch into pull request `number`'s branch, which it does asynchronously.
    /// GitHub merges the base in while the head is still `expected_head_sha`. GitLab rebases the branch and takes no
    /// expected SHA.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] when the forge refuses the update for any reason but a moved head.
    fn update_pull_request_branch(&self, number: u64, expected_head_sha: &str) -> Result<HeadGuarded>;

    /// Changes the base branch of pull request `number` to `base`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn change_pull_request_base(&self, number: u64, base: &str) -> Result<()>;

    /// Lists open pull/merge requests with head CI, `Review triage` verdict, and labels.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn list_open_pull_requests(&self) -> Result<Vec<OpenPullRequest>>;

    /// Returns whether a review thread of the listed `pr` is unresolved. The listing answers on GitHub, which reads the
    /// threads of every pull request. GitLab and Forgejo read them there only on a pull request that could merge (see
    /// [`OpenPullRequest::unresolved_threads`]), and ask again here.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn has_unresolved_threads(&self, pr: &OpenPullRequest) -> Result<bool>;

    /// Lists every comment created at or after `since` (Unix epoch seconds) on the `watched` pull requests and issues,
    /// with each author's write access already resolved.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn list_comments_since(&self, since: u64, watched: &WatchedTargets) -> Result<Vec<ForgeComment>>;

    /// Lists pull/merge requests closed or merged at or after `since` (Unix epoch seconds).
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn list_closed_pull_requests(&self, since: u64) -> Result<Vec<ClosedPullRequest>>;

    /// Reads the latest commit status named `context` on commit `sha`, or `None` when the commit has none.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn commit_status(&self, sha: &str, context: &str) -> Result<Option<CommitStatus>>;

    /// Opens a pull request and returns its number and URL.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn create_pull_request(&self, draft: &PullRequestDraft) -> Result<CreatedPullRequest>;

    /// Publishes a commit status.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn create_commit_status(&self, request: &CommitStatusRequest) -> Result<()>;

    /// Lists the repository's own active rulesets that apply to `branch`, leaving out rulesets it inherits.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] when the forge cannot be read or does not support rulesets.
    fn branch_rulesets(&self, branch: &str) -> Result<Vec<BranchRuleset>>;

    /// Makes ruleset `ruleset_id` require `check`, replacing any check with the same context, and lets the repository
    /// admin role bypass it. Keeps the ruleset's other rules and bypass actors.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn add_merge_rule(&self, ruleset_id: u64, check: &RequiredCheck) -> Result<()>;

    /// Creates a ruleset named `name` on `branch` that requires `check` and that only the repository admin role can
    /// bypass, and returns the name the forge gave it.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn create_merge_rule(&self, name: &str, branch: &str, check: &RequiredCheck) -> Result<String>;

    /// Lists the secret names in deployment environment `environment`, or `None` when the environment does not exist.
    /// Never returns secret values.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] when the forge cannot be read.
    fn environment_secret_names(&self, environment: &str) -> Result<Option<Vec<String>>>;

    /// Turns off auto-merge on a pull request node ID.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn disable_auto_merge(&self, pr_node_id: &str) -> Result<()>;

    /// Lists repository labels.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn list_labels(&self) -> Result<Vec<RemoteLabel>>;

    /// Creates a repository label.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn create_label(&self, spec: LabelSpec) -> Result<()>;

    /// Updates a repository label.
    ///
    /// # Errors
    ///
    /// Returns [`crate::error::Error::Forge`] or [`crate::error::Error::Http`] on failure.
    fn update_label(&self, spec: LabelSpec) -> Result<()>;
}

#[cfg(test)]
mod tests {
    use super::{CiFailure, CiSummary, HeadCi, PullRequestOrigin, ReportComment, StatusVerdict};
    use crate::config::ForgeKind;
    use crate::ports::StatusSource;

    #[test]
    fn a_pull_request_is_the_repositorys_own_only_when_head_and_base_name_the_same_repository() {
        let pairs = [(Some(1), Some(1)), (Some(2), Some(1)), (None, Some(1)), (None, None)];

        let origins = pairs.map(|(head, base)| PullRequestOrigin::of_repositories(head, base));

        let fork = PullRequestOrigin::Fork;
        assert_eq!(origins, [PullRequestOrigin::SameRepository, fork, fork, fork]);
    }

    #[test]
    fn a_ci_state_reads_as_words_and_its_summary_drops_a_failed_runs_url() {
        let failed = HeadCi::Failed(CiFailure {
            workflow_name: "CI".to_owned(),
            run_url: "https://ci.example/runs/2".to_owned(),
            run_id: None,
            failed_at_epoch_secs: 0,
            has_newer_run: false,
        });
        let states = [HeadCi::Unfinished, HeadCi::Passed, failed, HeadCi::Other("cancelled".to_owned())];

        let described: Vec<String> = states.iter().map(HeadCi::describe).collect();
        let summaries: Vec<CiSummary> = states.iter().map(HeadCi::summary).collect();

        assert_eq!(described, ["unfinished", "passed", "failed in https://ci.example/runs/2", "cancelled"]);
        assert_eq!(
            summaries.iter().map(CiSummary::describe).collect::<Vec<_>>(),
            ["unfinished", "passed", "failed", "cancelled"]
        );
        assert_eq!(summaries[2], CiSummary::Failed { run_url: "https://ci.example/runs/2".to_owned() });
    }

    #[test]
    fn a_verdict_reads_as_its_state_and_its_description_when_it_has_one() {
        let verdict = |description: &str| StatusVerdict {
            state: "success".to_owned(),
            description: description.to_owned(),
            source: StatusSource::Forge(Some("github-actions[bot]".to_owned())),
        };

        assert_eq!(verdict("Approved by the maintainer").describe(), "success: Approved by the maintainer");
        assert_eq!(verdict("").describe(), "success");
    }

    #[test]
    fn each_forge_trusts_a_report_from_the_login_whose_statuses_it_trusts() {
        // Setup
        let authors = ["github-actions[bot]", "maintainer", "stranger"];

        // Execute
        let trusted = [ForgeKind::GitHub, ForgeKind::GitLab, ForgeKind::Forgejo].map(|forge| {
            authors.map(|author| {
                let comment = ReportComment { id: 1, author: author.to_owned(), body: String::new() };
                comment.is_from_triage(forge, "maintainer")
            })
        });

        // Assert
        assert_eq!(trusted, [[true, false, false], [true, true, true], [false, true, false]]);
    }
}
