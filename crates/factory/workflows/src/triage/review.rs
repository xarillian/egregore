//! Pull request review triage orchestration supporting GitHub/Linear trackers and pluggable classifiers.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::iter;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use egregore_factory_rules::config::{ProjectConfig, ReviewConfig, ReviewResult, ReviewThresholds};
use egregore_factory_rules::daemon::world::HoldRelease;
use egregore_factory_rules::diff::{ChangeDiff, ChangeSize};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::guardrails::{covered_paths, listed_patterns};
use egregore_factory_rules::labels::EgregoreLabel;
use egregore_factory_rules::model_attribution::ModelAttribution;
use egregore_factory_rules::ports::{
    ClassificationRequest, ClassifierBackend, CodeForge, CommitStatusRequest, GitInspector, IssueId, IssueTracker,
    LedgerStore, OpenPullRequest, OverrideRecord, PullRequest, PullRequestOrigin, RepoId, RuleRunner,
    STATUS_DESCRIPTION_MAX_CHARS, StatusVerdict, StoredReviewVerdict, TriageVerdict, TriageVerdictRecord,
};
use egregore_factory_rules::triage::classifiers::{
    ClassifierScore, choice_questions, load_review_classifiers, score_review_answers,
};
use egregore_factory_rules::triage::review_rules::{
    CheckConclusion, HoldReason, SENT_BACK_TO_AGENT, SignOff, extract_issue_id, maintainer_sign_off,
    marked_attribution, model_attribution_hold,
};
use egregore_factory_rules::triage::summary::{ReviewClassifierSummary, render_summary};

use super::{
    Triggering, awaits_fork_label, ci_passed, classified_issue, pull_request_change, record_verdict,
    triggering_pull_request,
};

use crate::change::{WorkingChange, working_change};
use crate::diagnose::{CheckStatus, DoctorFinding};
use crate::merge_rule::REVIEW_TRIAGE;

/// Controls whether review triage fetches PR refs from `origin` or inspects already-local commits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitSource {
    FetchOrigin,
    LocalRepo,
}

/// How review triage knows whether CI passed on the head commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CiEvidence {
    /// From the forge's latest CI run on the commit.
    LatestRun,
    /// The caller saw CI pass. On GitHub that covers every workflow, where the latest run is of one named `CI`.
    SeenPassed,
}

/// Inputs describing the pull request or commit event triggering review triage.
#[derive(Debug, Clone)]
pub struct ReviewTriageInput {
    pub pr_number: Option<u64>,
    pub head_sha: Option<String>,
    pub event_name: String,
    pub run_url: String,
    /// File the action-first summary is appended to, such as GitHub's `GITHUB_STEP_SUMMARY`. The commit status links
    /// to `run_url`, which shows it.
    pub step_summary: Option<PathBuf>,
    pub repo_path: PathBuf,
    pub maintainer: String,
    pub commit_source: CommitSource,
}

impl ReviewTriageInput {
    /// Returns what a judgement of the pull request reads, apart from the event and where the result goes.
    pub(super) fn grounds(&self) -> ReviewGrounds<'_> {
        ReviewGrounds {
            repo_path: &self.repo_path,
            maintainer: &self.maintainer,
            commit_source: self.commit_source,
            ci: CiEvidence::LatestRun,
        }
    }
}

/// The checkout, maintainer, and CI evidence that a pull request is judged by.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ReviewGrounds<'a> {
    /// Checkout of the default branch, whose rules judge the pull request.
    pub(crate) repo_path: &'a Path,
    pub(crate) maintainer: &'a str,
    pub(crate) commit_source: CommitSource,
    pub(crate) ci: CiEvidence,
}

/// Port dependencies injected into [`run_review_triage`].
pub struct ReviewDeps<'a> {
    pub forge: &'a dyn CodeForge,
    pub tracker: &'a dyn IssueTracker,
    /// Holds the error from building the backend, so triage can publish it on the status instead of failing silently.
    pub classifier: std::result::Result<Option<&'a dyn ClassifierBackend>, &'a Error>,
    pub git: &'a dyn GitInspector,
    pub rules: &'a dyn RuleRunner,
    pub ledger: Option<&'a dyn LedgerStore>,
}

impl fmt::Debug for ReviewDeps<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReviewDeps")
            .field("repo", &self.forge.repo_id().to_string())
            .field("has_classifier", &matches!(self.classifier, Ok(Some(_))))
            .field("has_ledger", &self.ledger.is_some())
            .finish_non_exhaustive()
    }
}

/// What review triage decided about a pull request, before anything is published.
#[derive(Debug)]
pub enum ReviewDecision {
    /// A `workflow_run` names a commit that is no longer the head of an open pull request, because the pull request
    /// merged, closed, or moved on to a newer head while CI ran.
    Stale { head_sha: String },
    /// The pull request has a verdict. `allowed_attribution` names each line of model attribution its marker let
    /// through.
    Decided { pr: Box<PullRequest>, verdict: ReviewVerdict, allowed_attribution: Vec<String> },
    /// The pull request passed the fixed rules, but its classifiers could not run.
    Unclassified { pr: Box<PullRequest>, failure: Error, allowed_attribution: Vec<String> },
}

/// What a published review triage run did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewOutcome {
    /// Triage published a `Review triage` status with this conclusion.
    Concluded(CheckConclusion),
    /// The commit is no longer the head of an open pull request, so triage published nothing.
    Stale { head_sha: String },
}

/// Why review triage lets a change merge on its own or holds it for the maintainer.
#[derive(Debug)]
pub enum ReviewVerdict {
    /// The maintainer signed off on the head commit, so no rule runs.
    SignedOff(SignOff),
    /// Fixed rules hold the change, so no classifier runs, or the change is too large for the decision model.
    Held(Vec<HoldReason>),
    /// Fixed rules pass and the project runs no classifier.
    FixedRulesOnly,
    /// Fixed rules pass and the classifiers judged the change.
    Classified(ReviewClassifierSummary),
}

impl ReviewVerdict {
    /// Returns the check conclusion, where `Success` lets the change merge on its own.
    #[must_use]
    pub fn conclusion(&self) -> CheckConclusion {
        match self {
            Self::SignedOff(_) | Self::FixedRulesOnly => CheckConclusion::Success,
            Self::Held(_) => CheckConclusion::ActionRequired,
            Self::Classified(judgement) if judgement.passed() => CheckConclusion::Success,
            Self::Classified(_) => CheckConclusion::ActionRequired,
        }
    }

    /// Returns one line per fixed rule hold or classifier score, then the verdict.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let rules_pass = format!("[PASS] {FIXED_RULES:<20} none hold the change");
        let mut lines = match self {
            Self::SignedOff(_) => Vec::new(),
            Self::Held(reasons) => reasons.iter().map(hold_line).collect(),
            Self::FixedRulesOnly => vec![rules_pass],
            Self::Classified(judgement) => {
                iter::once(rules_pass).chain(judgement.answers.iter().map(score_line)).collect()
            }
        };
        lines.push(format!("Verdict: {}", self.headline()));
        lines
    }

    fn headline(&self) -> &'static str {
        match (self, self.conclusion()) {
            (Self::SignedOff(sign_off), _) => sign_off.verdict(),
            (Self::Classified(judgement), _) if judgement.result() == ReviewResult::Fix => SENT_BACK_TO_AGENT,
            (Self::FixedRulesOnly, _) => "May merge on its own (fixed rules only)",
            (Self::Held(_) | Self::Classified(_), CheckConclusion::Success) => "May merge on its own",
            (Self::Held(_) | Self::Classified(_), CheckConclusion::ActionRequired) => "Requires maintainer review",
        }
    }

    fn hold_reasons(&self) -> Vec<HoldReason> {
        match self {
            Self::Held(reasons) => reasons.clone(),
            Self::Classified(judgement) => judgement_holds(judgement),
            Self::SignedOff(_) | Self::FixedRulesOnly => Vec::new(),
        }
    }

    /// Returns the classifiers that held the change or sent it back.
    fn held_classifiers(&self) -> Vec<String> {
        self.judgement().map_or_else(Vec::new, |judgement| failing(judgement).map(|score| score.name.clone()).collect())
    }

    const fn judgement(&self) -> Option<&ReviewClassifierSummary> {
        match self {
            Self::Classified(judgement) => Some(judgement),
            Self::SignedOff(_) | Self::Held(_) | Self::FixedRulesOnly => None,
        }
    }
}

/// Names one hold for the classifiers that held the change, or each finding that sends it back to the agent.
fn judgement_holds(judgement: &ReviewClassifierSummary) -> Vec<HoldReason> {
    if judgement.result() == ReviewResult::Fix {
        return failing(judgement).map(|score| hold(sent_back_finding(score))).collect();
    }
    let held: Vec<&str> = failing(judgement).map(|score| score.name.as_str()).collect();
    (!held.is_empty()).then(|| hold(format!("Classifier held {}", held.join(", ")))).into_iter().collect()
}

fn failing(summary: &ReviewClassifierSummary) -> impl Iterator<Item = &ClassifierScore> {
    summary.answers.iter().filter(|score| score.result != ReviewResult::Pass)
}

/// Names the rule that sent the change back and the answer that the model leaned to instead of a passing one.
fn sent_back_finding(score: &ClassifierScore) -> String {
    let doubt = score.doubt.as_ref().map_or_else(String::new, |doubt| format!(" ({})", doubt.choice));
    format!("{}{doubt}", score.name)
}

const FIXED_RULES: &str = "fixed rules";

/// Renders a review classifier's score as a doctor-style line showing its top choice and the probability mass on its
/// passing (`merges_on`) choices.
fn score_line(score: &ClassifierScore) -> String {
    let detail = format!("{}; passing choices {:.2}", score.choice, score.merging_probability);
    let needs = score.unmet_floor().map_or_else(String::new, |floor| format!(", needs {floor:.2}"));
    let (status, detail) = match score.result {
        ReviewResult::Pass => (CheckStatus::Pass, detail),
        ReviewResult::Fix => (CheckStatus::Fail, format!("{detail}{needs}, goes back to the agent")),
        ReviewResult::Hold => (CheckStatus::Fail, format!("{detail}{needs}")),
    };
    DoctorFinding { check: score.name.clone(), status, detail }.to_string()
}

fn hold_line(reason: &HoldReason) -> String {
    let findings = if reason.findings.is_empty() { String::new() } else { format!(": {}", reason.findings.join(", ")) };
    DoctorFinding::fail(FIXED_RULES, format!("{}{findings}", reason.reason)).to_string()
}

/// Evaluates a pull request for maintainer sign-off, deterministic rules, and review classifiers.
///
/// Publishes the `Review triage` commit status on the head commit, turning off auto-merge on a held pull request. When
/// the classifiers cannot run, the status concludes `action_required`, names the failure, and holds the merge. A
/// `workflow_run` whose commit is no longer the head of an open pull request publishes nothing and records nothing.
///
/// # Errors
///
/// Returns an error if config, classifiers, git commands, or forge, tracker, or classifier calls fail. A classifier
/// failure still returns an error after its status publishes, because the failed job is the only signal that reaches the
/// maintainer when GitHub sends no notification for the status and runs in Actions have no ledger.
pub fn run_review_triage(deps: &ReviewDeps<'_>, input: &ReviewTriageInput) -> Result<ReviewOutcome> {
    let config = ProjectConfig::load_from_repo(&input.repo_path)?;
    match decide_review(deps, input, &config)? {
        ReviewDecision::Stale { head_sha } => Ok(ReviewOutcome::Stale { head_sha }),
        ReviewDecision::Decided { pr, verdict, allowed_attribution } => {
            let notes = SummaryNotes { size_limit: config.review.max_diff_lines, allowed_attribution };
            publish_verdict(deps, input, &pr, &verdict, &notes).map(ReviewOutcome::Concluded)
        }
        ReviewDecision::Unclassified { pr, failure, allowed_attribution } => {
            let notes = SummaryNotes { size_limit: config.review.max_diff_lines, allowed_attribution };
            Err(publish_classifier_failure(deps, &pr, input, failure, &notes))
        }
    }
}

/// Decides a pull request's review triage verdict without publishing it.
///
/// Writes nothing to the forge, the tracker, or the ledger. With [`CommitSource::FetchOrigin`] it fetches the pull
/// request's refs into the local checkout.
///
/// # Errors
///
/// Returns an error if the event names no pull request or commit, or if classifiers, git commands, or forge or tracker
/// reads fail. A failure of the classifiers themselves is [`ReviewDecision::Unclassified`] instead.
pub fn decide_review(
    deps: &ReviewDeps<'_>,
    input: &ReviewTriageInput,
    config: &ProjectConfig,
) -> Result<ReviewDecision> {
    let head_sha = input.head_sha.as_deref();
    let pr_number = match triggering_pull_request(deps.forge, &input.event_name, head_sha, input.pr_number)? {
        Triggering::PullRequest(number) => number,
        Triggering::Stale { head_sha } => return Ok(ReviewDecision::Stale { head_sha: head_sha.to_owned() }),
    };
    let pr = Box::new(deps.forge.get_pull_request(pr_number)?);
    decide_pull_request(deps, input.grounds(), config, pr)
}

fn decide_pull_request(
    deps: &ReviewDeps<'_>,
    grounds: ReviewGrounds<'_>,
    config: &ProjectConfig,
    pr: Box<PullRequest>,
) -> Result<ReviewDecision> {
    let reviews = deps.forge.list_pr_reviews(pr.number)?;
    if let Some(sign_off) = maintainer_sign_off(grounds.maintainer, &pr.head_sha, &reviews) {
        let verdict = ReviewVerdict::SignedOff(sign_off);
        return Ok(ReviewDecision::Decided { pr, verdict, allowed_attribution: Vec::new() });
    }

    let (merge_base, diff) = pull_request_change(deps.git, grounds, &pr)?;
    let change = Change {
        repo_path: grounds.repo_path,
        merge_base: &merge_base,
        head: &pr.head_sha,
        diff: &diff,
        description: &pr.body,
        attribution: marked_attribution(&pr),
    };
    let mut reasons = pull_request_rules(deps.forge, grounds, &pr)?;
    let ChangeFindings { holds, allowed_attribution } = change_rules(config, deps.git, deps.rules, &change)?;
    reasons.extend(holds);
    let judged = match FixedRules::judge(reasons, extract_issue_id(&pr.body, &pr.head_ref, &config.tracker)) {
        FixedRules::Held(reasons) => Ok(ReviewVerdict::Held(reasons)),
        FixedRules::Passed(issue_id) => judge_pull_request(deps, grounds.repo_path, config, &pr, &issue_id, &diff),
    };
    Ok(match judged {
        Ok(verdict) => ReviewDecision::Decided { pr, verdict, allowed_attribution },
        Err(failure) => ReviewDecision::Unclassified { pr, failure, allowed_attribution },
    })
}

/// Asks the classifiers about a pull request that passed the fixed rules.
///
/// # Errors
///
/// Returns the reason they could not judge it.
fn judge_pull_request(
    deps: &ReviewDeps<'_>,
    repo_path: &Path,
    config: &ProjectConfig,
    pr: &PullRequest,
    issue_id: &IssueId,
    diff: &ChangeDiff,
) -> Result<ReviewVerdict> {
    let Some(model) = deps.classifier.map_err(|err| Error::Classifier(err.to_string()))? else {
        return Ok(ReviewVerdict::FixedRulesOnly);
    };
    let model_diff = diff.for_model();
    let proposal = Proposal { issue_id, title: &pr.title, description: &pr.body, diff: &model_diff };
    classified_verdict(model, deps.tracker, repo_path, config, &proposal, diff)
}

/// A working tree to review as if a pull request carried its change.
#[derive(Debug)]
pub struct WorkingTreeReview<'a> {
    pub repo_path: &'a Path,
    /// Ref the change branches from, defaulting to the manifest's `default_branch` when absent.
    pub base: Option<&'a str>,
    /// Issue the change implements, read from `description` or `head_ref` when absent.
    pub issue: Option<IssueId>,
    pub head_ref: &'a str,
    /// Stands in for the pull request description.
    pub description: &'a str,
    /// Whether the change may carry model attribution, which review triage reads from a pull request's marker.
    pub attribution: ModelAttribution,
}

/// Connects to the issue tracker, so a review that reads no issue needs no tracker credentials.
pub type TrackerConnector<'a> = dyn Fn() -> Result<Box<dyn IssueTracker>> + 'a;

/// Port dependencies injected into [`review_working_tree`].
pub struct WorkingTreeDeps<'a> {
    /// Runs only when the change names an issue and a classifier will read it.
    pub tracker: &'a TrackerConnector<'a>,
    pub classifier: Option<&'a dyn ClassifierBackend>,
    pub git: &'a dyn GitInspector,
    pub rules: &'a dyn RuleRunner,
}

impl fmt::Debug for WorkingTreeDeps<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkingTreeDeps").field("has_classifier", &self.classifier.is_some()).finish_non_exhaustive()
    }
}

/// What a dry run on a working tree found.
#[derive(Debug)]
pub struct WorkingTreeDecision {
    pub verdict: ReviewVerdict,
    /// The model attribution lines that would have held the change, had its attribution not been allowed.
    pub allowed_attribution: Vec<String>,
}

/// Decides the verdict review triage would give a pull request carrying the working tree's change.
///
/// Judges everything since the merge base of the base ref and `HEAD`, uncommitted edits to tracked files included,
/// with the fixed rules that need no pull request and the review classifiers. Skips maintainer sign-off, CI, and the
/// external-contributor label, and gives the classifiers an empty pull request title. Writes nothing.
///
/// # Errors
///
/// Returns an error if config, classifiers, git commands, rule commands, or tracker or classifier calls fail.
pub fn review_working_tree(
    deps: &WorkingTreeDeps<'_>,
    config: &ProjectConfig,
    review: &WorkingTreeReview<'_>,
) -> Result<WorkingTreeDecision> {
    let base = review.base.unwrap_or(&config.default_branch);
    let WorkingChange { merge_base, diff } = working_change(deps.git, review.repo_path, base)?;
    let head = deps.git.snapshot_working_tree(review.repo_path)?;
    let change = Change {
        repo_path: review.repo_path,
        merge_base: &merge_base,
        head: &head,
        diff: &diff,
        description: review.description,
        attribution: review.attribution,
    };
    let ChangeFindings { holds, allowed_attribution } = change_rules(config, deps.git, deps.rules, &change)?;
    let verdict = judge_working_tree(deps, config, review, holds, &diff)?;
    Ok(WorkingTreeDecision { verdict, allowed_attribution })
}

/// Judges a working-tree change in which the fixed rules any change can break found `holds`.
///
/// # Errors
///
/// Returns the reason the classifiers could not judge it.
fn judge_working_tree(
    deps: &WorkingTreeDeps<'_>,
    config: &ProjectConfig,
    review: &WorkingTreeReview<'_>,
    holds: Vec<HoldReason>,
    diff: &ChangeDiff,
) -> Result<ReviewVerdict> {
    let named_issue =
        review.issue.clone().or_else(|| extract_issue_id(review.description, review.head_ref, &config.tracker));
    let issue_id = match FixedRules::judge(holds, named_issue) {
        FixedRules::Held(reasons) => return Ok(ReviewVerdict::Held(reasons)),
        FixedRules::Passed(issue_id) => issue_id,
    };
    let Some(model) = deps.classifier else {
        return Ok(ReviewVerdict::FixedRulesOnly);
    };
    let tracker = (deps.tracker)()?;
    let model_diff = diff.for_model();
    let proposal = Proposal { issue_id: &issue_id, title: "", description: review.description, diff: &model_diff };
    classified_verdict(model, tracker.as_ref(), review.repo_path, config, &proposal, diff)
}

/// Judges the change with the review classifiers, or holds it for the maintainer when it is too large for the model to
/// judge in one request.
fn classified_verdict(
    model: &dyn ClassifierBackend,
    tracker: &dyn IssueTracker,
    repo_path: &Path,
    config: &ProjectConfig,
    proposal: &Proposal<'_>,
    diff: &ChangeDiff,
) -> Result<ReviewVerdict> {
    match classify_change(tracker, model, repo_path, &config.review.thresholds, proposal) {
        Ok(judgement) => Ok(ReviewVerdict::Classified(judgement)),
        Err(Error::TooLargeForModel(_)) => {
            let size = diff.size(&config.review.size_exclude);
            Ok(ReviewVerdict::Held(vec![model_size_hold(model.label(), size)]))
        }
        Err(failure) => Err(failure),
    }
}

fn model_size_hold(model: &str, size: ChangeSize) -> HoldReason {
    hold(format!("{}, more than {model} can judge in one request, {MAINTAINER_REVIEWS}", changed_lines(size)))
}

/// A change the fixed rules judge, whether a pull request carries it or it sits in a working tree.
struct Change<'a> {
    repo_path: &'a Path,
    merge_base: &'a str,
    head: &'a str,
    diff: &'a ChangeDiff,
    /// The pull request description, or the text standing in for it.
    description: &'a str,
    attribution: ModelAttribution,
}

/// What the fixed rules any change can break found in one.
struct ChangeFindings {
    holds: Vec<HoldReason>,
    /// The model attribution lines that would have held the change, had its attribution not been allowed.
    allowed_attribution: Vec<String>,
}

/// What a change says about itself to the classifiers: the issue it implements, its pull request text, and its diff.
struct Proposal<'a> {
    issue_id: &'a IssueId,
    title: &'a str,
    description: &'a str,
    diff: &'a str,
}

/// Outcome of the fixed rules: the reasons they hold a change, or the issue it implements.
enum FixedRules {
    Held(Vec<HoldReason>),
    Passed(IssueId),
}

impl FixedRules {
    /// Holds the change when any reason does, or when it names no tracked issue.
    fn judge(mut reasons: Vec<HoldReason>, issue_id: Option<IssueId>) -> Self {
        match issue_id {
            Some(issue_id) if reasons.is_empty() => Self::Passed(issue_id),
            Some(_) => Self::Held(reasons),
            None => {
                reasons.push(hold("names no tracked issue"));
                Self::Held(reasons)
            }
        }
    }
}

/// Checks the rules only a pull request can break, namely a fork pull request's `egregore:review` label and CI.
///
/// # Errors
///
/// Returns an error if the forge cannot read the CI run or the label events.
fn pull_request_rules(forge: &dyn CodeForge, grounds: ReviewGrounds<'_>, pr: &PullRequest) -> Result<Vec<HoldReason>> {
    let mut reasons = Vec::new();
    if grounds.ci == CiEvidence::SeenPassed && pr.origin != PullRequestOrigin::Fork {
        return Ok(reasons);
    }
    let (pushed_by, passed) = match grounds.ci {
        CiEvidence::SeenPassed => (forge.head_pushed_by(&pr.head_sha)?, true),
        CiEvidence::LatestRun => {
            let ci_run = forge.latest_ci_run(&pr.head_sha)?;
            let passed = ci_passed(ci_run.as_ref());
            (ci_run.map(|run| run.created_at), passed)
        }
    };
    let events = forge.list_issue_events(pr.number)?;
    if awaits_fork_label(grounds.maintainer, pr, pushed_by.as_deref(), &events) {
        reasons.push(hold(fork_label_hold()));
    }
    if !passed {
        reasons.push(hold("CI has not passed"));
    }
    Ok(reasons)
}

fn fork_label_hold() -> String {
    format!(
        "fork PR waits for the maintainer to add the `{}` label after its latest push",
        EgregoreLabel::Review.name()
    )
}

/// Checks the rules any change can break, covering its size, guardrail and protected paths, model attribution, and
/// `review_rules_cmd`. Allowed model attribution holds nothing.
fn change_rules(
    config: &ProjectConfig,
    git: &dyn GitInspector,
    rules: &dyn RuleRunner,
    change: &Change<'_>,
) -> Result<ChangeFindings> {
    let mut reasons = Vec::new();
    reasons.extend(size_hold(&config.review, change.diff));

    let touched_paths = git.changed_paths(change.repo_path, change.merge_base, change.head)?;
    for (list, reason) in [("guardrails", "changes guardrail files"), ("protected", "changes protected files")] {
        if let Some(raw) = read_optional_file(&change.repo_path.join(".agents").join(list))? {
            let matches = covered_paths(&touched_paths, &listed_patterns(&raw));
            if !matches.is_empty() {
                reasons.push(HoldReason {
                    reason: reason.to_owned(),
                    findings: matches.into_iter().map(|p| p.display().to_string()).collect(),
                });
            }
        }
    }

    let commits = git.commit_messages(change.repo_path, change.merge_base, change.head)?;
    let attribution_hold = model_attribution_hold(&commits, change.description);
    let allowed_attribution = match change.attribution {
        ModelAttribution::Refused => {
            reasons.extend(attribution_hold);
            Vec::new()
        }
        ModelAttribution::Allowed => attribution_hold.into_iter().flat_map(|hold| hold.findings).collect(),
    };

    if let Some(cmd) = &config.review_rules_cmd {
        reasons.extend(rules.run_review_rules(change.repo_path, cmd, change.merge_base, change.head)?);
    }
    Ok(ChangeFindings { holds: reasons, allowed_attribution })
}

/// Holds a change whose code lines exceed `max_diff_lines`. Without a limit, nothing is counted and nothing holds.
fn size_hold(review: &ReviewConfig, diff: &ChangeDiff) -> Option<HoldReason> {
    let max_lines = review.max_diff_lines?.get();
    let size = diff.size(&review.size_exclude);
    if size.code <= max_lines {
        return None;
    }
    let uncounted = diff.generated_files().map_or_else(String::new, |files| format!(" ({files} not counted)"));
    Some(hold(format!("{}, over the limit of {max_lines}{uncounted}, {MAINTAINER_REVIEWS}", changed_lines(size))))
}

/// Returns a hold that names no files.
fn hold(reason: impl Into<String>) -> HoldReason {
    HoldReason { reason: reason.into(), findings: Vec::new() }
}

/// Ends every size hold, since a size limit routes a change to the maintainer instead of asking its author to shrink it.
const MAINTAINER_REVIEWS: &str = "so the maintainer reviews it";

pub(super) fn changed_lines(size: ChangeSize) -> String {
    format!("changes {} code lines ({} in all)", size.code, size.all)
}

fn classify_change(
    tracker: &dyn IssueTracker,
    backend: &dyn ClassifierBackend,
    repo_path: &Path,
    thresholds: &ReviewThresholds,
    proposal: &Proposal<'_>,
) -> Result<ReviewClassifierSummary> {
    let issue = tracker.get_issue(proposal.issue_id)?;
    let classifiers = load_review_classifiers(repo_path)?;
    let state = serde_json::json!({
        "issue": classified_issue(&issue),
        "pull_request": {
            "title": proposal.title,
            "description": proposal.description,
        },
        "diff": proposal.diff,
    });
    let questions = choice_questions(classifiers.iter().map(|(name, rule)| (name, &rule.rubric)));
    let response = backend.evaluate(&ClassificationRequest { state, questions })?;
    let answers = score_review_answers(&classifiers, &response.answers, thresholds);
    Ok(ReviewClassifierSummary { model: response.model, input_tokens: response.usage.input_tokens, answers })
}

fn publish_verdict(
    deps: &ReviewDeps<'_>,
    input: &ReviewTriageInput,
    pr: &PullRequest,
    verdict: &ReviewVerdict,
    notes: &SummaryNotes,
) -> Result<CheckConclusion> {
    if let ReviewVerdict::SignedOff(sign_off) = verdict {
        record_override(deps.ledger, deps.forge.repo_id(), pr, *sign_off)?;
    }
    let conclusion = verdict.conclusion();
    let reasons = verdict.hold_reasons();
    let publish = || {
        conclude_review(
            deps.forge,
            input,
            &pr.head_sha,
            &Conclusion {
                conclusion,
                verdict: verdict.headline(),
                reasons: &reasons,
                judgement: verdict.judgement(),
                notes,
            },
        )
    };
    match conclusion {
        CheckConclusion::Success => publish()?,
        CheckConclusion::ActionRequired => hold_pull_request(deps.forge, pr, publish).map_err(Error::Forge)?,
    }
    record_verdict(deps.ledger, &verdict_record(deps.forge.repo_id(), pr, verdict))?;
    Ok(conclusion)
}

/// Returns what the ledger keeps of `verdict` on `pr`'s head.
fn verdict_record(repo: &RepoId, pr: &PullRequest, verdict: &ReviewVerdict) -> TriageVerdictRecord {
    let concluded = (verdict.conclusion(), verdict.headline());
    TriageVerdictRecord {
        classifiers: verdict.held_classifiers(),
        ..conclusion_record(repo, pr, concluded, verdict.hold_reasons())
    }
}

/// Returns the ledger record of a conclusion and its headline on `pr`'s head, which no classifier held.
fn conclusion_record(
    repo: &RepoId,
    pr: &PullRequest,
    (conclusion, headline): (CheckConclusion, &str),
    reasons: Vec<HoldReason>,
) -> TriageVerdictRecord {
    TriageVerdictRecord {
        repo: repo.clone(),
        verdict: TriageVerdict::Review {
            number: pr.number,
            head_sha: pr.head_sha.clone(),
            conclusion,
            description: status_description(headline, &reasons),
        },
        reasons: reasons.into_iter().map(|hold| hold.reason).collect(),
        classifiers: Vec::new(),
    }
}

/// A verdict on the head of a pull request that the daemon has yet to store and post.
#[derive(Debug)]
pub(crate) struct HeadJudgement {
    pub(crate) pr: PullRequest,
    verdict: ReviewVerdict,
}

/// Returns pull request `number`, or `None` when it has moved on from `head_sha` to another head.
///
/// # Errors
///
/// Returns an error if the forge cannot read the pull request.
pub(crate) fn pull_request_at(forge: &dyn CodeForge, (number, head_sha): (u64, &str)) -> Result<Option<PullRequest>> {
    Ok(Some(forge.get_pull_request(number)?).filter(|pr| pr.head_sha == head_sha))
}

/// Decides review triage's verdict on `pr`'s head. Writes nothing.
///
/// # Errors
///
/// Returns an error as [`decide_review`] does, and when the classifiers could not judge the change.
pub(crate) fn judge_head(
    deps: &ReviewDeps<'_>,
    grounds: ReviewGrounds<'_>,
    config: &ProjectConfig,
    pr: PullRequest,
) -> Result<Option<HeadJudgement>> {
    match decide_pull_request(deps, grounds, config, Box::new(pr))? {
        ReviewDecision::Decided { pr, verdict, .. } => Ok(Some(HeadJudgement { pr: *pr, verdict })),
        ReviewDecision::Unclassified { failure, .. } => Err(failure),
        ReviewDecision::Stale { .. } => Ok(None),
    }
}

/// Returns the verdict that the maintainer's approval gives `pr`'s head, or `None` when nothing approves it.
///
/// # Errors
///
/// Returns an error if the forge cannot read the reviews.
pub(crate) fn approved_head(forge: &dyn CodeForge, maintainer: &str, pr: PullRequest) -> Result<Option<HeadJudgement>> {
    let sign_off = maintainer_sign_off(maintainer, &pr.head_sha, &forge.list_pr_reviews(pr.number)?);
    Ok(sign_off.map(|sign_off| HeadJudgement { pr, verdict: ReviewVerdict::SignedOff(sign_off) }))
}

/// Returns how the maintainer released the head of `pr` that the stored verdict `held`, or `None` while it still holds.
///
/// # Errors
///
/// Returns an error if the forge cannot read the pull request, its reviews, or its label events.
pub(crate) fn hold_release(
    forge: &dyn CodeForge,
    maintainer: &str,
    pr: &OpenPullRequest,
    held: &StoredReviewVerdict,
) -> Result<Option<HoldRelease>> {
    if maintainer_sign_off(maintainer, &pr.head_sha, &forge.list_pr_reviews(pr.number)?).is_some() {
        return Ok(Some(HoldRelease::Approved));
    }
    let labelled = pr.labels.iter().any(|label| label == EgregoreLabel::Review.name());
    if !labelled || !held.reasons.contains(&fork_label_hold()) {
        return Ok(None);
    }
    let pushed_by = forge.head_pushed_by(&pr.head_sha)?;
    let events = forge.list_issue_events(pr.number)?;
    let waits = awaits_fork_label(maintainer, &forge.get_pull_request(pr.number)?, pushed_by.as_deref(), &events);
    Ok((!waits).then_some(HoldRelease::Labelled))
}

/// Records `judgement` in `ledger`, with the override of the classifiers that a maintainer's approval passed over, and
/// returns the verdict to post.
///
/// # Errors
///
/// Returns an error if the ledger cannot be written.
pub(crate) fn store_judgement(
    ledger: &dyn LedgerStore,
    repo: &RepoId,
    judgement: &HeadJudgement,
) -> Result<StatusVerdict> {
    let HeadJudgement { pr, verdict } = judgement;
    if let ReviewVerdict::SignedOff(sign_off) = verdict {
        record_override(Some(ledger), repo, pr, *sign_off)?;
    }
    ledger.record_triage_verdict(&verdict_record(repo, pr, verdict))?;
    let description = status_description(verdict.headline(), &verdict.hold_reasons());
    Ok(StatusVerdict::stored(verdict.conclusion(), description))
}

/// Posts the stored `verdict` as the `Review triage` status on `pr`'s head, turning off auto-merge first on a hold.
///
/// Posts nothing while auto-merge stays on. The daemon tries again until the forge shows the verdict, so a hold that
/// shows has turned auto-merge off.
///
/// # Errors
///
/// Returns an error if the forge refuses the status or keeps auto-merge on.
pub(crate) fn post_stored_verdict(forge: &dyn CodeForge, pr: &PullRequest, verdict: &StatusVerdict) -> Result<()> {
    let conclusion = if verdict.passed() {
        CheckConclusion::Success
    } else {
        withhold_auto_merge(forge, pr)?;
        CheckConclusion::ActionRequired
    };
    forge.create_commit_status(&CommitStatusRequest {
        context: REVIEW_TRIAGE.to_owned(),
        sha: pr.head_sha.clone(),
        state: conclusion.into(),
        target_url: String::new(),
        description: verdict.description.clone(),
    })
}

fn record_override(ledger: Option<&dyn LedgerStore>, repo: &RepoId, pr: &PullRequest, sign_off: SignOff) -> Result<()> {
    let Some(ledger) = ledger else {
        return Ok(());
    };
    let Some(classifiers) = ledger.held_classifiers_for_sha(repo, pr.number, &pr.head_sha)? else {
        return Ok(());
    };
    let method = match sign_off {
        SignOff::ApprovedByMaintainer => "approval",
    };
    ledger.record_override(&OverrideRecord {
        repo: repo.clone(),
        pr_number: pr.number,
        head_sha: pr.head_sha.clone(),
        method: method.to_owned(),
        classifiers,
    })
}

const COULD_NOT_CLASSIFY: &str = "Review triage could not classify";

/// Withholds auto-merge, publishes an `action_required` status naming why classification failed, records the hold,
/// then returns the failure.
///
/// The returned error also names any failure to publish the status or record the hold. A status that fails to publish
/// leaves no hold in the ledger, since nothing on the pull request holds it either.
fn publish_classifier_failure(
    deps: &ReviewDeps<'_>,
    pr: &PullRequest,
    input: &ReviewTriageInput,
    failure: Error,
    notes: &SummaryNotes,
) -> Error {
    let reason = hold(failure.to_string());
    let held = hold_pull_request(deps.forge, pr, || {
        conclude_review(
            deps.forge,
            input,
            &pr.head_sha,
            &Conclusion {
                conclusion: CheckConclusion::ActionRequired,
                verdict: COULD_NOT_CLASSIFY,
                reasons: std::slice::from_ref(&reason),
                judgement: None,
                notes,
            },
        )
    });
    if let Err(hold_err) = held {
        return Error::Forge(format!("{failure}; {hold_err}"));
    }
    let concluded = (CheckConclusion::ActionRequired, COULD_NOT_CLASSIFY);
    let record = conclusion_record(deps.forge.repo_id(), pr, concluded, vec![reason]);
    match record_verdict(deps.ledger, &record) {
        Ok(()) => failure,
        Err(ledger_err) => {
            Error::Database(format!("{failure}; recording the hold in the ledger also failed: {ledger_err}"))
        }
    }
}

/// What review triage concluded about a head commit, as the job summary and the commit status report it.
struct Conclusion<'a> {
    conclusion: CheckConclusion,
    verdict: &'a str,
    reasons: &'a [HoldReason],
    judgement: Option<&'a ReviewClassifierSummary>,
    notes: &'a SummaryNotes,
}

/// What only the job summary reports about a review.
struct SummaryNotes {
    /// The project's `max_diff_lines`.
    size_limit: Option<NonZeroUsize>,
    allowed_attribution: Vec<String>,
}

fn conclude_review(
    forge: &dyn CodeForge,
    input: &ReviewTriageInput,
    head_sha: &str,
    concluded: &Conclusion<'_>,
) -> Result<()> {
    let Conclusion { conclusion, verdict, reasons, judgement, notes } = *concluded;
    if let Some(summary_path) = &input.step_summary {
        let mut file = OpenOptions::new().create(true).append(true).open(summary_path)?;
        let summary = render_summary(verdict, reasons, judgement, notes.size_limit, &notes.allowed_attribution);
        file.write_all(summary.as_bytes())?;
    }

    forge.create_commit_status(&CommitStatusRequest {
        context: REVIEW_TRIAGE.to_owned(),
        sha: head_sha.to_owned(),
        state: conclusion.into(),
        target_url: input.run_url.clone(),
        description: status_description(verdict, reasons),
    })
}

/// Joins the verdict and its hold reasons after `: `, cut to the length GitHub accepts in a commit status.
fn status_description(verdict: &str, reasons: &[HoldReason]) -> String {
    let holds = reasons.iter().map(|reason| reason.reason.as_str()).collect::<Vec<_>>().join("; ");
    let description = if holds.is_empty() { verdict.to_owned() } else { format!("{verdict}: {holds}") };
    description.chars().take(STATUS_DESCRIPTION_MAX_CHARS).collect()
}

/// Turns off auto-merge, then publishes a hold with `publish`.
///
/// Runs both steps even when one fails, so a failed publish cannot leave a held pull request set to merge.
///
/// # Errors
///
/// Returns a description naming each step that failed.
fn hold_pull_request(
    forge: &dyn CodeForge,
    pr: &PullRequest,
    publish: impl FnOnce() -> Result<()>,
) -> std::result::Result<(), String> {
    let withheld = withhold_auto_merge(forge, pr);
    let published = publish();
    match (published, withheld) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(publish_err), Ok(())) => Err(format!("publishing the Review triage status failed: {publish_err}")),
        (Ok(()), Err(withhold_err)) => Err(format!("turning off auto-merge failed: {withhold_err}")),
        (Err(publish_err), Err(withhold_err)) => Err(format!(
            "publishing the Review triage status failed: {publish_err}; turning off auto-merge also failed: {withhold_err}"
        )),
    }
}

/// Turns off auto-merge left enabled from an earlier passing push so a held pull request cannot merge on a repository
/// without the merge rule.
fn withhold_auto_merge(forge: &dyn CodeForge, pr: &PullRequest) -> Result<()> {
    if pr.auto_merge_enabled {
        forge.disable_auto_merge(&pr.node_id)?;
    }
    Ok(())
}

fn read_optional_file(path: &Path) -> Result<Option<String>> {
    if !path.exists() {
        return Ok(None);
    }
    Ok(Some(fs::read_to_string(path)?))
}
