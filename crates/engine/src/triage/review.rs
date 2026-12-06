//! Pull request review triage orchestration supporting GitHub/Linear trackers and pluggable classifiers.

use std::collections::BTreeMap;
use std::env;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use egregore_domain::config::{AutoMergeMode, ClassifierBackendKind, ProbabilityFloor, ProjectConfig};
use egregore_domain::error::{Error, Result};
use egregore_domain::guardrails::{covered_paths, listed_patterns};
use egregore_domain::labels::EgregoreLabel;
use egregore_domain::ports::{
    CheckRunOutput, CheckRunRequest, CiRun, ClassificationRequest, ClassifierBackend, ClassifierQuestion, CodeForge,
    GitInspector, IssueEvent, IssueId, IssueTracker, LedgerStore, OverrideRecord, PullRequest, RuleRunner,
    TriageVerdictRecord,
};
use egregore_domain::triage::classifiers::{load_review_classifiers, score_review_answers};
use egregore_domain::triage::review_rules::{
    CheckConclusion, HoldReason, SignOff, extract_issue_id, labelled_after_push, maintainer_sign_off,
};
use egregore_domain::triage::summary::{ReviewClassifierSummary, render_summary};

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
    pub repo_path: PathBuf,
    pub maintainer: String,
    pub commit_source: CommitSource,
}

/// Port dependencies injected into [`run_review_triage`].
pub struct ReviewDeps<'a> {
    pub forge: &'a dyn CodeForge,
    pub tracker: &'a dyn IssueTracker,
    /// Holds the error from building the backend, so triage can publish it on the check instead of failing silently.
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

/// Evaluates a pull request for maintainer sign-off, deterministic rules, and review classifiers.
///
/// Publishes the `Review triage` check run on the head commit and enables auto-merge when configured.
/// When the classifier cannot run, the check concludes `action_required`, names the failure, and holds the merge.
///
/// # Errors
///
/// Returns an error if config, classifiers, git commands, or forge/tracker/classifier calls fail. A classifier failure
/// still returns an error after its check publishes, because the failed job is the only signal that reaches the
/// maintainer: GitHub sends no notification for the check, and runs in Actions have no ledger.
pub fn run_review_triage(deps: &ReviewDeps<'_>, input: &ReviewTriageInput) -> Result<CheckConclusion> {
    let config = ProjectConfig::load_from_repo(&input.repo_path)?;
    let repo_label = deps.forge.repo_id().to_string();

    let Some(pr_number) = resolve_pr_number(deps.forge, input, config.review.min_probability, deps.ledger)? else {
        return Ok(CheckConclusion::ActionRequired);
    };

    let pr = deps.forge.get_pull_request(pr_number)?;
    let ci_run = deps.forge.latest_ci_run(&pr.head_sha)?;
    let reviews = deps.forge.list_pr_reviews(pr.number)?;
    let events = deps.forge.list_issue_events(pr.number)?;
    let ci_created_at = ci_run.as_ref().map(|run| run.created_at.as_str());

    if let Some(sign_off) =
        maintainer_sign_off(&input.maintainer, &pr.head_sha, &reviews, &events, &pr.labels, ci_created_at)
    {
        if let Some(ledger) = deps.ledger
            && let Some(held_json) = ledger.held_classifiers_for_sha(&repo_label, pr.number, &pr.head_sha)?
        {
            let method = match sign_off {
                SignOff::ApprovedByMaintainer => "approval",
                SignOff::BypassedByMaintainer => "bypass",
            };
            ledger.record_override(&OverrideRecord {
                repo: repo_label.clone(),
                pr_number: pr.number,
                head_sha: pr.head_sha.clone(),
                method: method.to_owned(),
                classifiers_json: held_json,
            })?;
        }

        conclude_review(
            deps.forge,
            &pr.head_sha,
            &input.run_url,
            CheckConclusion::Success,
            sign_off.verdict(),
            config.review.min_probability,
            &[],
            None,
        )?;
        maybe_enable_auto_merge(deps.forge, &pr.node_id, config.review.auto_merge)?;
        record_verdict(deps.ledger, &repo_label, pr.number, &pr.head_sha, "success", &[], &[])?;
        return Ok(CheckConclusion::Success);
    }

    let fixed = evaluate_fixed_review_rules(&config, deps, input, &pr, ci_run.as_ref(), &events)?;
    if !fixed.reasons.is_empty() {
        let reason_strings: Vec<String> = fixed.reasons.iter().map(|r| r.reason.clone()).collect();
        hold_pull_request(deps.forge, &pr, || {
            conclude_review(
                deps.forge,
                &pr.head_sha,
                &input.run_url,
                CheckConclusion::ActionRequired,
                "Requires maintainer review",
                config.review.min_probability,
                &fixed.reasons,
                None,
            )
        })
        .map_err(Error::Forge)?;
        record_verdict(deps.ledger, &repo_label, pr.number, &pr.head_sha, "action_required", &reason_strings, &[])?;
        return Ok(CheckConclusion::ActionRequired);
    }

    let Some(issue_id) = fixed.issue_id else {
        return Err(Error::Validation("fixed review rules returned no linked issue".to_owned()));
    };
    let Some(base_sha) = fixed.merge_base else {
        return Err(Error::Validation("fixed review rules returned no merge-base SHA".to_owned()));
    };

    let classifier_backend = match deps.classifier {
        Ok(Some(backend)) if config.classifier.backend != ClassifierBackendKind::None => Some(backend),
        Ok(_) => None,
        Err(err) => {
            let failure = Error::Classifier(err.to_string());
            return Err(publish_classifier_failure(deps, &pr, &input.run_url, &config, failure));
        }
    };
    let Some(classifier_backend) = classifier_backend else {
        let verdict = "May merge on its own (fixed rules only)";
        conclude_review(
            deps.forge,
            &pr.head_sha,
            &input.run_url,
            CheckConclusion::Success,
            verdict,
            config.review.min_probability,
            &[],
            None,
        )?;
        maybe_enable_auto_merge(deps.forge, &pr.node_id, config.review.auto_merge)?;
        record_verdict(deps.ledger, &repo_label, pr.number, &pr.head_sha, "success", &[], &[])?;
        return Ok(CheckConclusion::Success);
    };

    let classified =
        classify_pull_request(deps, classifier_backend, &config, &input.repo_path, &issue_id, &base_sha, &pr);
    let (summary_payload, failed_names) = match classified {
        Ok(result) => result,
        Err(err) => return Err(publish_classifier_failure(deps, &pr, &input.run_url, &config, err)),
    };

    let (conclusion, verdict, hold_reasons) = if failed_names.is_empty() {
        (CheckConclusion::Success, "May merge on its own", Vec::new())
    } else {
        (
            CheckConclusion::ActionRequired,
            "Requires maintainer review",
            vec![HoldReason { reason: format!("Classifier held {}", failed_names.join(", ")), findings: Vec::new() }],
        )
    };

    let publish = || {
        conclude_review(
            deps.forge,
            &pr.head_sha,
            &input.run_url,
            conclusion,
            verdict,
            config.review.min_probability,
            &hold_reasons,
            Some(&summary_payload),
        )
    };
    if conclusion == CheckConclusion::Success {
        publish()?;
        maybe_enable_auto_merge(deps.forge, &pr.node_id, config.review.auto_merge)?;
    } else {
        hold_pull_request(deps.forge, &pr, publish).map_err(Error::Forge)?;
    }

    let reason_strings: Vec<String> = hold_reasons.iter().map(|r| r.reason.clone()).collect();
    record_verdict(
        deps.ledger,
        &repo_label,
        pr.number,
        &pr.head_sha,
        conclusion.as_str(),
        &reason_strings,
        &failed_names,
    )?;

    Ok(conclusion)
}

/// Asks the classifier backend about the pull request and returns the scored summary and the held classifier names.
fn classify_pull_request(
    deps: &ReviewDeps<'_>,
    backend: &dyn ClassifierBackend,
    config: &ProjectConfig,
    repo_path: &Path,
    issue_id: &IssueId,
    base_sha: &str,
    pr: &PullRequest,
) -> Result<(ReviewClassifierSummary, Vec<String>)> {
    let issue = deps.tracker.get_issue(issue_id)?;
    let diff = deps.git.diff(repo_path, base_sha, &pr.head_sha)?;
    let classifiers = load_review_classifiers(repo_path)?;
    let questions: BTreeMap<String, ClassifierQuestion> = classifiers
        .iter()
        .map(|(name, c)| {
            (
                name.clone(),
                ClassifierQuestion {
                    kind: "choice",
                    instructions: c.instructions.clone(),
                    criteria: c.criteria.clone(),
                },
            )
        })
        .collect();

    let state = serde_json::json!({
        "issue": {
            "identifier": issue.id.to_string(),
            "title": issue.title,
            "description": issue.body.as_deref().unwrap_or(""),
        },
        "pull_request": {
            "title": pr.title,
            "description": pr.body,
        },
        "diff": diff,
    });

    let response =
        backend.evaluate(&ClassificationRequest { model: config.classifier.model.clone(), state, questions })?;
    let scores = score_review_answers(&classifiers, &response.answers, config.review.min_probability);
    let failed_names: Vec<String> = scores.iter().filter(|s| !s.allowed).map(|s| s.name.clone()).collect();

    let summary_payload =
        ReviewClassifierSummary { model: response.model, input_tokens: response.usage.input_tokens, answers: scores };
    Ok((summary_payload, failed_names))
}

/// Withholds auto-merge, publishes an `action_required` check naming why classification failed, records the hold,
/// then returns the failure.
///
/// The returned error also names any failure to publish the check or record the hold. A check that fails to publish
/// leaves no hold in the ledger, since nothing on the pull request holds it either.
fn publish_classifier_failure(
    deps: &ReviewDeps<'_>,
    pr: &PullRequest,
    run_url: &str,
    config: &ProjectConfig,
    failure: Error,
) -> Error {
    let reason = HoldReason { reason: failure.to_string(), findings: Vec::new() };
    let held = hold_pull_request(deps.forge, pr, || {
        conclude_review(
            deps.forge,
            &pr.head_sha,
            run_url,
            CheckConclusion::ActionRequired,
            "Review triage could not classify",
            config.review.min_probability,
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

struct FixedReviewEvaluation {
    reasons: Vec<HoldReason>,
    issue_id: Option<IssueId>,
    merge_base: Option<String>,
}

fn resolve_pr_number(
    forge: &dyn CodeForge,
    input: &ReviewTriageInput,
    floor: ProbabilityFloor,
    ledger: Option<&dyn LedgerStore>,
) -> Result<Option<u64>> {
    if input.event_name == "workflow_run" {
        let sha = input
            .head_sha
            .as_deref()
            .ok_or_else(|| Error::Validation("head_sha is required when event is workflow_run".to_owned()))?;
        if let Some(number) = forge.find_open_pr_for_commit(sha)? {
            return Ok(Some(number));
        }
        let reason = HoldReason { reason: format!("no open pull request has head commit {sha}"), findings: Vec::new() };
        conclude_review(
            forge,
            sha,
            &input.run_url,
            CheckConclusion::ActionRequired,
            "Requires maintainer review",
            floor,
            std::slice::from_ref(&reason),
            None,
        )?;
        record_verdict(ledger, &forge.repo_id().to_string(), 0, sha, "action_required", &[reason.reason], &[])?;
        return Ok(None);
    }

    input
        .pr_number
        .ok_or_else(|| Error::Validation("pr_number is required for non-workflow_run events".to_owned()))
        .map(Some)
}

fn evaluate_fixed_review_rules(
    config: &ProjectConfig,
    deps: &ReviewDeps<'_>,
    input: &ReviewTriageInput,
    pr: &PullRequest,
    ci_run: Option<&CiRun>,
    events: &[IssueEvent],
) -> Result<FixedReviewEvaluation> {
    let mut reasons = Vec::new();
    let ci_created_at = ci_run.map(|run| run.created_at.as_str());

    if pr.author != input.maintainer
        && !labelled_after_push(EgregoreLabel::Review.name(), &input.maintainer, &pr.labels, events, ci_created_at)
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

    let changed_lines = pr.additions + pr.deletions;
    let max_lines = config.review.max_diff_lines.get();
    if changed_lines > max_lines {
        reasons.push(HoldReason {
            reason: format!("changes {changed_lines} lines, over the limit of {max_lines}"),
            findings: Vec::new(),
        });
    }

    if input.commit_source == CommitSource::FetchOrigin {
        deps.git.fetch_pr_refs(&input.repo_path, &pr.base_ref, pr.number)?;
    }

    let merge_base = deps.git.merge_base(&input.repo_path, &pr.base_sha, &pr.head_sha)?;
    let touched_paths = deps.git.changed_paths(&input.repo_path, &merge_base, &pr.head_sha)?;

    if let Some(raw) = read_optional_file(&input.repo_path.join(".agents/guardrails"))? {
        let patterns = listed_patterns(&raw);
        let matches = covered_paths(&touched_paths, &patterns);
        if !matches.is_empty() {
            reasons.push(HoldReason {
                reason: "changes guardrail files".to_owned(),
                findings: matches.into_iter().map(|p| p.display().to_string()).collect(),
            });
        }
    }

    if let Some(raw) = read_optional_file(&input.repo_path.join(".agents/protected"))? {
        let patterns = listed_patterns(&raw);
        let matches = covered_paths(&touched_paths, &patterns);
        if !matches.is_empty() {
            reasons.push(HoldReason {
                reason: "changes protected files".to_owned(),
                findings: matches.into_iter().map(|p| p.display().to_string()).collect(),
            });
        }
    }

    if let Some(cmd) = &config.review_rules_cmd {
        let cmd_reasons = deps.rules.run_review_rules(&input.repo_path, cmd, &merge_base, &pr.head_sha)?;
        reasons.extend(cmd_reasons);
    }

    let issue_id = extract_issue_id(&pr.body, &pr.head_ref, &config.tracker);
    if issue_id.is_none() {
        reasons.push(HoldReason { reason: "names no tracked issue".to_owned(), findings: Vec::new() });
    }

    Ok(FixedReviewEvaluation { reasons, issue_id, merge_base: Some(merge_base) })
}

#[expect(clippy::too_many_arguments, reason = "conclude_review populates all GitHub check run fields")]
fn conclude_review(
    forge: &dyn CodeForge,
    head_sha: &str,
    run_url: &str,
    conclusion: CheckConclusion,
    verdict: &str,
    floor: ProbabilityFloor,
    reasons: &[HoldReason],
    summary_payload: Option<&ReviewClassifierSummary>,
) -> Result<()> {
    let summary = render_summary(verdict, floor, reasons, summary_payload);
    if let Ok(summary_path) = env::var("GITHUB_STEP_SUMMARY")
        && !summary_path.is_empty()
    {
        let mut file = OpenOptions::new().create(true).append(true).open(summary_path)?;
        file.write_all(summary.as_bytes())?;
    }

    let title_full = if reasons.is_empty() {
        verdict.to_owned()
    } else {
        let joined: Vec<&str> = reasons.iter().map(|r| r.reason.as_str()).collect();
        format!("{verdict}: {}", joined.join("; "))
    };
    let title: String = title_full.chars().take(140).collect();

    forge.create_check_run(&CheckRunRequest {
        name: "Review triage".to_owned(),
        head_sha: head_sha.to_owned(),
        conclusion: conclusion.as_str().to_owned(),
        details_url: run_url.to_owned(),
        output: CheckRunOutput { title, summary },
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
        (Err(publish_err), Ok(())) => Err(format!("publishing the Review triage check failed: {publish_err}")),
        (Ok(()), Err(withhold_err)) => Err(format!("turning off auto-merge failed: {withhold_err}")),
        (Err(publish_err), Err(withhold_err)) => Err(format!(
            "publishing the Review triage check failed: {publish_err}; turning off auto-merge also failed: {withhold_err}"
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
