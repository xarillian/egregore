//! Pull request review triage orchestration supporting GitHub/Linear trackers and pluggable classifiers.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::iter;
use std::path::{Path, PathBuf};

use egregore_domain::config::{AutoMergeMode, ProbabilityFloor, ProjectConfig};
use egregore_domain::diff::ChangeDiff;
use egregore_domain::error::{Error, Result};
use egregore_domain::guardrails::{covered_paths, listed_patterns};
use egregore_domain::labels::EgregoreLabel;
use egregore_domain::ports::{
    CiRun, ClassificationRequest, ClassifierBackend, CodeForge, CommitStatusRequest, GitInspector, IssueEvent, IssueId,
    IssueTracker, LedgerStore, OverrideRecord, PullRequest, RuleRunner, TriageVerdictRecord,
};
use egregore_domain::triage::classifiers::{
    ClassifierScore, ReviewClassifier, choice_questions, load_lints, load_review_classifiers, score_review_answers,
};
use egregore_domain::triage::review_rules::{
    CheckConclusion, HoldReason, SignOff, extract_issue_id, labelled_after_push, maintainer_sign_off,
    model_attribution_hold,
};
use egregore_domain::triage::summary::{ReviewClassifierSummary, ReviewJudgement, render_summary};

use crate::change::{WorkingChange, working_change};
use crate::lint::{judge_lints, lints_need_a_model};
use crate::merge_gate::REVIEW_TRIAGE;

/// Controls whether review triage fetches PR refs from `origin` or inspects already-local commits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitSource {
    FetchOrigin,
    LocalRepo,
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
    /// A `workflow_run` names a head commit that no open pull request carries.
    NoPullRequest { head_sha: String },
    /// The pull request has a verdict.
    Decided { pr: Box<PullRequest>, verdict: ReviewVerdict },
    /// The pull request passed the fixed rules, but its classifiers or lints could not run.
    Unclassified { pr: Box<PullRequest>, failure: Error },
}

impl ReviewDecision {
    /// Returns the verdict, which holds when no pull request carries the head commit.
    ///
    /// # Errors
    ///
    /// Returns the classifier failure when the classifiers could not run.
    pub fn into_verdict(self) -> Result<ReviewVerdict> {
        match self {
            Self::NoPullRequest { head_sha } => Ok(ReviewVerdict::Held(vec![no_pull_request(&head_sha)])),
            Self::Decided { verdict, .. } => Ok(verdict),
            Self::Unclassified { failure, .. } => Err(failure),
        }
    }
}

/// Why review triage lets a change merge on its own or holds it for the maintainer.
#[derive(Debug)]
pub enum ReviewVerdict {
    /// The maintainer signed off on the head commit, so no rule runs.
    SignedOff(SignOff),
    /// Fixed rules hold the change, so no classifier or lint runs.
    Held(Vec<HoldReason>),
    /// Fixed rules pass and the project runs no classifier and has no lints.
    FixedRulesOnly,
    /// Fixed rules pass and the classifiers, and the lints when there are any, judged the change.
    Classified(ReviewJudgement),
}

impl ReviewVerdict {
    /// Returns the check conclusion: `success` lets the change merge on its own.
    #[must_use]
    pub fn conclusion(&self) -> CheckConclusion {
        match self {
            Self::SignedOff(_) | Self::FixedRulesOnly => CheckConclusion::Success,
            Self::Held(_) => CheckConclusion::ActionRequired,
            Self::Classified(judgement) if judgement.passed() => CheckConclusion::Success,
            Self::Classified(_) => CheckConclusion::ActionRequired,
        }
    }

    /// Returns one line per fixed rule hold, classifier score, or lint score, then the verdict.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let rules_pass = format!("[PASS] {FIXED_RULES:<20} none hold the change");
        let mut lines = match self {
            Self::SignedOff(_) => Vec::new(),
            Self::Held(reasons) => reasons.iter().map(hold_line).collect(),
            Self::FixedRulesOnly => vec![rules_pass],
            Self::Classified(judgement) => iter::once(rules_pass)
                .chain(
                    judgement
                        .summaries()
                        .flat_map(|summary| summary.answers.iter().map(|score| score_line(score, summary.floor))),
                )
                .collect(),
        };
        lines.push(format!("Verdict: {}", self.headline()));
        lines
    }

    fn headline(&self) -> &'static str {
        match (self, self.conclusion()) {
            (Self::SignedOff(sign_off), _) => sign_off.verdict(),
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

    /// Returns the classifiers and lints that held the change, lints named `lint:<name>`.
    fn held_classifiers(&self) -> Vec<String> {
        self.judgement().map_or_else(Vec::new, |judgement| {
            judgement.summaries().flat_map(failing).map(|score| score.name.clone()).collect()
        })
    }

    const fn judgement(&self) -> Option<&ReviewJudgement> {
        match self {
            Self::Classified(judgement) => Some(judgement),
            Self::SignedOff(_) | Self::Held(_) | Self::FixedRulesOnly => None,
        }
    }
}

/// Names one hold for the classifiers that held the change, then one per failing lint with its score.
fn judgement_holds(judgement: &ReviewJudgement) -> Vec<HoldReason> {
    let held: Vec<&str> = failing(&judgement.classifiers).map(|score| score.name.as_str()).collect();
    let classifier_hold = (!held.is_empty()).then(|| format!("Classifier held {}", held.join(", ")));
    let lint_holds = judgement.lints.iter().flat_map(|lints| {
        failing(lints).map(|score| format!("{} failed ({})", score.name, score_detail(score, lints.floor)))
    });
    classifier_hold.into_iter().chain(lint_holds).map(|reason| HoldReason { reason, findings: Vec::new() }).collect()
}

fn failing(summary: &ReviewClassifierSummary) -> impl Iterator<Item = &ClassifierScore> {
    summary.answers.iter().filter(|score| !score.allowed)
}

const FIXED_RULES: &str = "fixed rules";

/// Prefix that sets a lint apart from a review classifier of the same name wherever review triage reports both.
const LINT_PREFIX: &str = "lint:";

/// Renders a lint or review classifier's score as a doctor-style line: its top choice, then the probability mass on
/// its passing (`merges_on`) choices.
pub(crate) fn score_line(score: &ClassifierScore, floor: ProbabilityFloor) -> String {
    let status = if score.allowed { "PASS" } else { "FAIL" };
    format!("[{status}] {:<20} {}", score.name, score_detail(score, floor))
}

/// Gives a score's top choice and passing probability mass, and the floor it missed when it failed.
fn score_detail(score: &ClassifierScore, floor: ProbabilityFloor) -> String {
    let verdict = format!("{}; passing choices {:.2}", score.choice, score.merging_probability);
    if score.allowed { verdict } else { format!("{verdict}, needs {:.2}", floor.get()) }
}

fn hold_line(reason: &HoldReason) -> String {
    let findings = if reason.findings.is_empty() { String::new() } else { format!(": {}", reason.findings.join(", ")) };
    format!("[FAIL] {FIXED_RULES:<20} {}{findings}", reason.reason)
}

/// Evaluates a pull request for maintainer sign-off, deterministic rules, review classifiers, and lints.
///
/// Publishes the `Review triage` commit status on the head commit and enables auto-merge when configured.
/// When the classifiers or lints cannot run, the status concludes `action_required`, names the failure, and holds the
/// merge.
///
/// # Errors
///
/// Returns an error if config, classifiers, git commands, or forge/tracker/classifier calls fail. A classifier failure
/// still returns an error after its status publishes, because the failed job is the only signal that reaches the
/// maintainer: GitHub sends no notification for the status, and runs in Actions have no ledger.
pub fn run_review_triage(deps: &ReviewDeps<'_>, input: &ReviewTriageInput) -> Result<CheckConclusion> {
    let config = ProjectConfig::load_from_repo(&input.repo_path)?;
    match decide_review(deps, input, &config)? {
        ReviewDecision::NoPullRequest { head_sha } => publish_missing_pull_request(deps, input, &head_sha),
        ReviewDecision::Decided { pr, verdict } => publish_verdict(deps, input, &config, &pr, &verdict),
        ReviewDecision::Unclassified { pr, failure } => Err(publish_classifier_failure(deps, &pr, input, failure)),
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
    let pr_number = if input.event_name == "workflow_run" {
        let head_sha = input
            .head_sha
            .as_deref()
            .ok_or_else(|| Error::Validation("head_sha is required when event is workflow_run".to_owned()))?;
        match deps.forge.find_open_pr_for_commit(head_sha)? {
            Some(number) => number,
            None => return Ok(ReviewDecision::NoPullRequest { head_sha: head_sha.to_owned() }),
        }
    } else {
        input
            .pr_number
            .ok_or_else(|| Error::Validation("pr_number is required for non-workflow_run events".to_owned()))?
    };
    let pr = Box::new(deps.forge.get_pull_request(pr_number)?);
    decide_pull_request(deps, input, config, pr)
}

fn decide_pull_request(
    deps: &ReviewDeps<'_>,
    input: &ReviewTriageInput,
    config: &ProjectConfig,
    pr: Box<PullRequest>,
) -> Result<ReviewDecision> {
    let ci_run = deps.forge.latest_ci_run(&pr.head_sha)?;
    let reviews = deps.forge.list_pr_reviews(pr.number)?;
    let events = deps.forge.list_issue_events(pr.number)?;
    let ci_created_at = ci_run.as_ref().map(|run| run.created_at.as_str());

    if let Some(sign_off) =
        maintainer_sign_off(&input.maintainer, &pr.head_sha, &reviews, &events, &pr.labels, ci_created_at)
    {
        return Ok(ReviewDecision::Decided { pr, verdict: ReviewVerdict::SignedOff(sign_off) });
    }

    if input.commit_source == CommitSource::FetchOrigin {
        deps.git.fetch_pr_refs(&input.repo_path, &pr.base_ref, pr.number)?;
    }
    let merge_base = deps.git.merge_base(&input.repo_path, &pr.base_sha, &pr.head_sha)?;
    let diff = deps.git.diff(&input.repo_path, &merge_base, &pr.head_sha)?;
    let change = Change {
        repo_path: &input.repo_path,
        merge_base: &merge_base,
        head: &pr.head_sha,
        diff: &diff,
        description: &pr.body,
    };
    let mut reasons = pull_request_rules(&input.maintainer, &pr, ci_run.as_ref(), &events);
    reasons.extend(change_rules(config, deps.git, deps.rules, &change)?);
    let issue_id = match FixedRules::judge(reasons, extract_issue_id(&pr.body, &pr.head_ref, &config.tracker)) {
        FixedRules::Held(reasons) => return Ok(ReviewDecision::Decided { pr, verdict: ReviewVerdict::Held(reasons) }),
        FixedRules::Passed(issue_id) => issue_id,
    };

    let model = match deps.classifier {
        Ok(model) => model,
        Err(err) => return Ok(ReviewDecision::Unclassified { pr, failure: Error::Classifier(err.to_string()) }),
    };
    let judges = match ModelJudges::load(model, &input.repo_path) {
        Ok(Some(judges)) => judges,
        Ok(None) => return Ok(ReviewDecision::Decided { pr, verdict: ReviewVerdict::FixedRulesOnly }),
        Err(failure) => return Ok(ReviewDecision::Unclassified { pr, failure }),
    };
    let model_diff = diff.for_model();
    let proposal = Proposal { issue_id: &issue_id, title: &pr.title, description: &pr.body, diff: &model_diff };
    Ok(match judges.judge(deps.tracker, &input.repo_path, config, &proposal) {
        Ok(judgement) => ReviewDecision::Decided { pr, verdict: ReviewVerdict::Classified(judgement) },
        Err(failure) => ReviewDecision::Unclassified { pr, failure },
    })
}

/// A working tree to review as if a pull request carried its change.
#[derive(Debug)]
pub struct WorkingTreeReview<'a> {
    pub repo_path: &'a Path,
    /// Ref the change branches from; the manifest's `default_branch` when absent.
    pub base: Option<&'a str>,
    /// Issue the change implements; read from `description` or `head_ref` when absent, as from a pull request.
    pub issue: Option<IssueId>,
    pub head_ref: &'a str,
    /// Stands in for the pull request description.
    pub description: &'a str,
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

/// Decides the verdict review triage would give a pull request carrying the working tree's change.
///
/// Judges everything since the merge base of the base ref and `HEAD`, uncommitted edits to tracked files included,
/// with the fixed rules that need no pull request, the review classifiers, and the lints. Skips maintainer sign-off,
/// CI, and the external-contributor label, and gives the classifiers an empty pull request title. Writes nothing.
///
/// # Errors
///
/// Returns an error if config, classifiers, lints, git commands, rule commands, or tracker or classifier calls fail.
pub fn review_working_tree(
    deps: &WorkingTreeDeps<'_>,
    config: &ProjectConfig,
    review: &WorkingTreeReview<'_>,
) -> Result<ReviewVerdict> {
    let base = review.base.unwrap_or(&config.default_branch);
    let WorkingChange { merge_base, diff } = working_change(deps.git, review.repo_path, base)?;
    let head = deps.git.snapshot_working_tree(review.repo_path)?;
    let change = Change {
        repo_path: review.repo_path,
        merge_base: &merge_base,
        head: &head,
        diff: &diff,
        description: review.description,
    };
    let reasons = change_rules(config, deps.git, deps.rules, &change)?;
    let named_issue =
        review.issue.clone().or_else(|| extract_issue_id(review.description, review.head_ref, &config.tracker));
    let issue_id = match FixedRules::judge(reasons, named_issue) {
        FixedRules::Held(reasons) => return Ok(ReviewVerdict::Held(reasons)),
        FixedRules::Passed(issue_id) => issue_id,
    };
    let Some(judges) = ModelJudges::load(deps.classifier, review.repo_path)? else {
        return Ok(ReviewVerdict::FixedRulesOnly);
    };
    let tracker = (deps.tracker)()?;
    let model_diff = diff.for_model();
    let proposal = Proposal { issue_id: &issue_id, title: "", description: review.description, diff: &model_diff };
    judges.judge(tracker.as_ref(), review.repo_path, config, &proposal).map(ReviewVerdict::Classified)
}

/// The decision model review triage chose, and the lints it judges beside the review classifiers.
///
/// Classifiers and lints share the model, but each asks it separately, since lints see only the diff.
struct ModelJudges<'a> {
    model: &'a dyn ClassifierBackend,
    lints: Option<BTreeMap<String, ReviewClassifier>>,
}

impl<'a> ModelJudges<'a> {
    /// Loads the lints from the checkout triage reads, or returns `None` when there is no model and no lints, so
    /// nothing needs judging.
    ///
    /// # Errors
    ///
    /// Returns an error when a lint is invalid, or when there are lints but no model to judge them.
    fn load(model: Option<&'a dyn ClassifierBackend>, repo_path: &Path) -> Result<Option<Self>> {
        match (model, load_lints(repo_path)?) {
            (Some(model), lints) => Ok(Some(Self { model, lints })),
            (None, None) => Ok(None),
            (None, Some(_)) => Err(lints_need_a_model()),
        }
    }

    /// Asks the review classifiers about the change against its issue, then the lints about its diff.
    fn judge(
        &self,
        tracker: &dyn IssueTracker,
        repo_path: &Path,
        config: &ProjectConfig,
        proposal: &Proposal<'_>,
    ) -> Result<ReviewJudgement> {
        let classifiers = classify_change(tracker, self.model, repo_path, config.review.min_probability, proposal)?;
        let lints = self
            .lints
            .as_ref()
            .map(|lints| judge_lints(self.model, lints, proposal.diff, config).map(labelled_as_lints))
            .transpose()?;
        Ok(ReviewJudgement { classifiers, lints })
    }
}

/// Names each lint's score `lint:<name>`, so a lint never shares a name with a review classifier in the summary, in the
/// dry run, or in the ledger.
fn labelled_as_lints(mut summary: ReviewClassifierSummary) -> ReviewClassifierSummary {
    for score in &mut summary.answers {
        score.name = format!("{LINT_PREFIX}{}", score.name);
    }
    summary
}

/// A change the fixed rules judge, whether a pull request carries it or it sits in a working tree.
struct Change<'a> {
    repo_path: &'a Path,
    merge_base: &'a str,
    head: &'a str,
    diff: &'a ChangeDiff,
    /// The pull request description, or the text standing in for it.
    description: &'a str,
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
                reasons.push(HoldReason { reason: "names no tracked issue".to_owned(), findings: Vec::new() });
                Self::Held(reasons)
            }
        }
    }
}

/// Checks the rules only a pull request can break: an external author's `egregore:review` label and CI.
fn pull_request_rules(
    maintainer: &str,
    pr: &PullRequest,
    ci_run: Option<&CiRun>,
    events: &[IssueEvent],
) -> Vec<HoldReason> {
    let mut reasons = Vec::new();
    let ci_created_at = ci_run.map(|run| run.created_at.as_str());

    if pr.author != maintainer
        && !labelled_after_push(EgregoreLabel::Review.name(), maintainer, &pr.labels, events, ci_created_at)
    {
        reasons.push(HoldReason {
            reason: format!(
                "external PR waits for the maintainer to add the `{}` label after its latest push",
                EgregoreLabel::Review.name()
            ),
            findings: Vec::new(),
        });
    }

    if ci_run.and_then(|run| run.conclusion.as_deref()) != Some("success") {
        reasons.push(HoldReason { reason: "CI has not passed".to_owned(), findings: Vec::new() });
    }
    reasons
}

/// Checks the rules any change can break: its size, guardrail and protected paths, model attribution, and
/// `review_rules_cmd`.
fn change_rules(
    config: &ProjectConfig,
    git: &dyn GitInspector,
    rules: &dyn RuleRunner,
    change: &Change<'_>,
) -> Result<Vec<HoldReason>> {
    let mut reasons = Vec::new();
    let max_lines = config.review.max_diff_lines.get();
    let changed_lines = change.diff.changed_lines();
    if changed_lines > max_lines {
        let uncounted =
            change.diff.generated_files().map_or_else(String::new, |files| format!(" ({files} not counted)"));
        reasons.push(HoldReason {
            reason: format!("changes {changed_lines} lines, over the limit of {max_lines}{uncounted}"),
            findings: Vec::new(),
        });
    }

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
    reasons.extend(model_attribution_hold(&commits, change.description));

    if let Some(cmd) = &config.review_rules_cmd {
        reasons.extend(rules.run_review_rules(change.repo_path, cmd, change.merge_base, change.head)?);
    }
    Ok(reasons)
}

/// Asks the classifier backend about a proposed change and returns the scored summary.
fn classify_change(
    tracker: &dyn IssueTracker,
    backend: &dyn ClassifierBackend,
    repo_path: &Path,
    floor: ProbabilityFloor,
    proposal: &Proposal<'_>,
) -> Result<ReviewClassifierSummary> {
    let issue = tracker.get_issue(proposal.issue_id)?;
    let classifiers = load_review_classifiers(repo_path)?;
    let state = serde_json::json!({
        "issue": {
            "identifier": issue.id.to_string(),
            "title": issue.title,
            "description": issue.body.as_deref().unwrap_or(""),
        },
        "pull_request": {
            "title": proposal.title,
            "description": proposal.description,
        },
        "diff": proposal.diff,
    });
    judge(backend, &classifiers, state, floor)
}

/// Asks `backend` each classifier's question about `state` and scores the answers against `floor`.
pub(crate) fn judge(
    backend: &dyn ClassifierBackend,
    classifiers: &BTreeMap<String, ReviewClassifier>,
    state: serde_json::Value,
    floor: ProbabilityFloor,
) -> Result<ReviewClassifierSummary> {
    let questions = choice_questions(classifiers);
    let response = backend.evaluate(&ClassificationRequest { state, questions })?;
    let answers = score_review_answers(classifiers, &response.answers, floor);
    Ok(ReviewClassifierSummary { model: response.model, input_tokens: response.usage.input_tokens, floor, answers })
}

/// Publishes a verdict on the pull request: records a maintainer override, concludes the status, enables auto-merge
/// or holds the merge, and records the verdict.
fn publish_verdict(
    deps: &ReviewDeps<'_>,
    input: &ReviewTriageInput,
    config: &ProjectConfig,
    pr: &PullRequest,
    verdict: &ReviewVerdict,
) -> Result<CheckConclusion> {
    let repo_label = deps.forge.repo_id().to_string();
    if let ReviewVerdict::SignedOff(sign_off) = verdict {
        record_override(deps.ledger, &repo_label, pr, *sign_off)?;
    }
    let conclusion = verdict.conclusion();
    let reasons = verdict.hold_reasons();
    let publish = || {
        conclude_review(deps.forge, input, &pr.head_sha, conclusion, verdict.headline(), &reasons, verdict.judgement())
    };
    match conclusion {
        CheckConclusion::Success => {
            publish()?;
            maybe_enable_auto_merge(deps.forge, &pr.node_id, config.review.auto_merge)?;
        }
        CheckConclusion::ActionRequired => hold_pull_request(deps.forge, pr, publish).map_err(Error::Forge)?,
    }
    let reason_strings: Vec<String> = reasons.iter().map(|r| r.reason.clone()).collect();
    record_verdict(
        deps.ledger,
        &repo_label,
        pr.number,
        &pr.head_sha,
        conclusion.as_str(),
        &reason_strings,
        &verdict.held_classifiers(),
    )?;
    Ok(conclusion)
}

/// Records that the maintainer signed off on a head commit the classifiers had held.
fn record_override(
    ledger: Option<&dyn LedgerStore>,
    repo_label: &str,
    pr: &PullRequest,
    sign_off: SignOff,
) -> Result<()> {
    let Some(ledger) = ledger else {
        return Ok(());
    };
    let Some(held_json) = ledger.held_classifiers_for_sha(repo_label, pr.number, &pr.head_sha)? else {
        return Ok(());
    };
    let method = match sign_off {
        SignOff::ApprovedByMaintainer => "approval",
        SignOff::BypassedByMaintainer => "bypass",
    };
    ledger.record_override(&OverrideRecord {
        repo: repo_label.to_owned(),
        pr_number: pr.number,
        head_sha: pr.head_sha.clone(),
        method: method.to_owned(),
        classifiers_json: held_json,
    })
}

/// Holds a `workflow_run` head commit that no open pull request carries, recording the hold against pull request 0.
fn publish_missing_pull_request(
    deps: &ReviewDeps<'_>,
    input: &ReviewTriageInput,
    head_sha: &str,
) -> Result<CheckConclusion> {
    let reason = no_pull_request(head_sha);
    conclude_review(
        deps.forge,
        input,
        head_sha,
        CheckConclusion::ActionRequired,
        "Requires maintainer review",
        std::slice::from_ref(&reason),
        None,
    )?;
    let repo_label = deps.forge.repo_id().to_string();
    record_verdict(deps.ledger, &repo_label, 0, head_sha, "action_required", &[reason.reason], &[])?;
    Ok(CheckConclusion::ActionRequired)
}

fn no_pull_request(head_sha: &str) -> HoldReason {
    HoldReason { reason: format!("no open pull request has head commit {head_sha}"), findings: Vec::new() }
}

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
) -> Error {
    let reason = HoldReason { reason: failure.to_string(), findings: Vec::new() };
    let held = hold_pull_request(deps.forge, pr, || {
        conclude_review(
            deps.forge,
            input,
            &pr.head_sha,
            CheckConclusion::ActionRequired,
            "Review triage could not classify",
            std::slice::from_ref(&reason),
            None,
        )
    });
    if let Err(hold_err) = held {
        return Error::Forge(format!("{failure}; {hold_err}"));
    }
    let repo_label = deps.forge.repo_id().to_string();
    match record_verdict(deps.ledger, &repo_label, pr.number, &pr.head_sha, "action_required", &[reason.reason], &[]) {
        Ok(()) => failure,
        Err(ledger_err) => {
            Error::Database(format!("{failure}; recording the hold in the ledger also failed: {ledger_err}"))
        }
    }
}

fn conclude_review(
    forge: &dyn CodeForge,
    input: &ReviewTriageInput,
    head_sha: &str,
    conclusion: CheckConclusion,
    verdict: &str,
    reasons: &[HoldReason],
    judgement: Option<&ReviewJudgement>,
) -> Result<()> {
    if let Some(summary_path) = &input.step_summary {
        let mut file = OpenOptions::new().create(true).append(true).open(summary_path)?;
        file.write_all(render_summary(verdict, reasons, judgement).as_bytes())?;
    }

    let title_full = if reasons.is_empty() {
        verdict.to_owned()
    } else {
        let joined: Vec<&str> = reasons.iter().map(|r| r.reason.as_str()).collect();
        format!("{verdict}: {}", joined.join("; "))
    };
    // GitHub refuses a commit status description longer than 140 characters.
    let description: String = title_full.chars().take(140).collect();

    forge.create_commit_status(&CommitStatusRequest {
        context: REVIEW_TRIAGE.to_owned(),
        sha: head_sha.to_owned(),
        conclusion,
        target_url: input.run_url.clone(),
        description,
    })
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

/// Turns off auto-merge left on from an earlier passing push, since only `CI` may be a required check.
fn withhold_auto_merge(forge: &dyn CodeForge, pr: &PullRequest) -> Result<()> {
    if pr.auto_merge_enabled {
        forge.disable_auto_merge(&pr.node_id)?;
    }
    Ok(())
}

fn maybe_enable_auto_merge(forge: &dyn CodeForge, pr_node_id: &str, mode: AutoMergeMode) -> Result<()> {
    if mode != AutoMergeMode::Off {
        forge.enable_auto_merge(pr_node_id, mode)?;
    }
    Ok(())
}

fn record_verdict(
    ledger: Option<&dyn LedgerStore>,
    repo: &str,
    target_number: u64,
    head_sha: &str,
    verdict: &str,
    reasons: &[String],
    classifiers: &[String],
) -> Result<()> {
    let Some(ledger) = ledger else {
        return Ok(());
    };
    let reasons_json = serde_json::to_string(reasons).map_err(|err| Error::Database(format!("JSON error: {err}")))?;
    let classifiers_json =
        serde_json::to_string(classifiers).map_err(|err| Error::Database(format!("JSON error: {err}")))?;

    ledger.record_triage_verdict(&TriageVerdictRecord {
        kind: "review".to_owned(),
        repo: repo.to_owned(),
        target_number,
        head_sha: Some(head_sha.to_owned()),
        verdict: verdict.to_owned(),
        reasons_json,
        classifiers_json,
    })
}

fn read_optional_file(path: &Path) -> Result<Option<String>> {
    if !path.exists() {
        return Ok(None);
    }
    Ok(Some(fs::read_to_string(path)?))
}
