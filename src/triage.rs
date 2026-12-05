//! Orchestration for issue readiness triage and pull request review triage.

use std::collections::BTreeMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::classifiers::{load_issue_classifiers, load_review_classifiers, score_issue_answers, score_review_answers};
use crate::config::{AutoMergeMode, ProbabilityFloor, ProjectConfig};
use crate::error::{Error, Result};
use crate::github::{CheckRunOutput, CheckRunRequest, CommentAuthorKind, GitHubClient, GitHubPullRequest, RepoId};
use crate::guardrails::{covered_paths, listed_patterns};
use crate::issue_rules::{IssueSnapshot, check_issue};
use crate::jev::{JevClient, JevQuestion};
use crate::labels::EgregoreLabel;
use crate::ledger::{Ledger, OverrideRecord, TriageVerdictRecord};
use crate::review_rules::{
    CheckConclusion, HoldReason, ReviewJevSummary, extract_issue_number, labelled_after_push, maintainer_sign_off,
    parse_rule_command_output, render_summary,
};

const FEEDBACK_MARKER: &str = "<!-- egregore:triage-feedback -->";

/// Outcome of evaluating a GitHub issue against fixed rules and Jev classifiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssueTriageOutcome {
    Ready,
    NotReady(Vec<String>),
}

/// Controls whether review triage fetches PR refs from `origin` or inspects already-local commits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitSource {
    FetchOrigin,
    LocalRepo,
}

/// Inputs required to run review triage on a pull request or CI commit.
#[derive(Debug, Clone)]
pub struct ReviewTriageInput {
    pub repo: RepoId,
    pub pr_number: Option<u64>,
    pub head_sha: Option<String>,
    pub event_name: String,
    pub run_url: String,
    pub repo_path: PathBuf,
    pub maintainer: String,
    pub commit_source: CommitSource,
}

/// Evaluates GitHub issue `number` against fixed rules and `.agents/classifiers/issues/*.yml`.
///
/// Updates repository labels (`egregore:implementation` or `egregore:under-specified`),
/// posts or updates a single feedback comment on failure, and optionally logs to `ledger`.
///
/// # Errors
///
/// Returns an error if config/classifiers fail to load or GitHub/Jev API calls fail.
pub fn run_issue_triage(
    github: &GitHubClient,
    jev: &JevClient,
    repo: &RepoId,
    number: u64,
    repo_path: &Path,
    ledger: Option<&Ledger>,
) -> Result<IssueTriageOutcome> {
    let config = ProjectConfig::load_from_repo(repo_path)?;
    let classifiers = load_issue_classifiers(repo_path)?;
    let issue = github.get_issue(repo, number)?;

    let snapshot =
        IssueSnapshot { labels: issue.labels.clone(), issue_type: issue.issue_type.clone(), body: issue.body.clone() };
    let mut reasons = check_issue(&snapshot);
    let mut held_classifiers = Vec::new();

    if reasons.is_empty() {
        let questions: BTreeMap<String, JevQuestion> = classifiers
            .iter()
            .map(|(name, c)| {
                (
                    name.clone(),
                    JevQuestion { kind: "choice", instructions: c.instructions.clone(), criteria: c.criteria.clone() },
                )
            })
            .collect();

        let comments: Vec<serde_json::Value> = issue
            .comments
            .iter()
            .filter(|c| c.author_kind == CommentAuthorKind::Human)
            .map(|c| serde_json::json!({ "author": c.author, "body": c.body }))
            .collect();

        let state = serde_json::json!({
            "issue": {
                "number": issue.number,
                "title": issue.title,
                "description": issue.body.as_deref().unwrap_or(""),
                "comments": comments,
            }
        });

        let response = jev.evaluate(&config.review.jev_model, state, &questions)?;
        let jev_refusals = score_issue_answers(&classifiers, &response.answers, config.review.min_probability);
        for refusal in &jev_refusals {
            if let Some((name, _)) = refusal.split_once(':') {
                held_classifiers.push(name.to_owned());
            }
        }
        reasons.extend(jev_refusals);
    }

    if reasons.is_empty() {
        github.remove_label(repo, number, EgregoreLabel::Triage.name())?;
        github.remove_label(repo, number, EgregoreLabel::UnderSpecified.name())?;
        github.add_labels(repo, number, &[EgregoreLabel::Implementation.name()])?;
        record_verdict(ledger, "issue", repo, number, None, "implementation", &[], &[])?;
        Ok(IssueTriageOutcome::Ready)
    } else {
        github.remove_label(repo, number, EgregoreLabel::Triage.name())?;
        github.add_labels(repo, number, &[EgregoreLabel::UnderSpecified.name()])?;
        let comment = format_issue_feedback(&reasons);
        github.upsert_feedback_comment(repo, number, FEEDBACK_MARKER, &comment)?;
        record_verdict(ledger, "issue", repo, number, None, "under-specified", &reasons, &held_classifiers)?;
        Ok(IssueTriageOutcome::NotReady(reasons))
    }
}

/// Evaluates a pull request for maintainer sign-off, deterministic rules, and Jev review classifiers.
///
/// Publishes the `Review triage` check run on the head commit and enables auto-merge when configured.
///
/// # Errors
///
/// Returns an error if configuration, classifiers, git commands, or GitHub/Jev APIs fail.
pub fn run_review_triage(
    github: &GitHubClient,
    jev: &JevClient,
    input: &ReviewTriageInput,
    ledger: Option<&Ledger>,
) -> Result<CheckConclusion> {
    let config = ProjectConfig::load_from_repo(&input.repo_path)?;
    let pr_number = resolve_pr_number(github, input, config.review.min_probability, ledger)?;
    let Some(pr_number) = pr_number else {
        return Ok(CheckConclusion::ActionRequired);
    };

    let pr = github.get_pull_request(&input.repo, pr_number)?;
    let ci_run = github.latest_ci_run(&input.repo, &pr.head_sha)?;
    let reviews = github.list_pr_reviews(&input.repo, pr.number)?;
    let events = github.list_issue_events(&input.repo, pr.number)?;
    let ci_created_at = ci_run.as_ref().map(|run| run.created_at.as_str());

    if let Some(sign_off) =
        maintainer_sign_off(&input.maintainer, &pr.head_sha, &reviews, &events, &pr.labels, ci_created_at)
    {
        if let Some(ledger) = ledger
            && let Some(held_json) =
                ledger.held_classifiers_for_sha(&input.repo.to_string(), pr.number, &pr.head_sha)?
        {
            let method = match sign_off {
                crate::review_rules::SignOff::ApprovedByMaintainer => "approval",
                crate::review_rules::SignOff::BypassedByMaintainer => "bypass",
            };
            ledger.record_override(&OverrideRecord {
                repo: input.repo.to_string(),
                pr_number: pr.number,
                head_sha: pr.head_sha.clone(),
                method: method.to_owned(),
                classifiers_json: held_json,
            })?;
        }

        conclude_review(
            github,
            &input.repo,
            &pr.head_sha,
            &input.run_url,
            CheckConclusion::Success,
            sign_off.verdict(),
            config.review.min_probability,
            &[],
            None,
        )?;
        maybe_enable_auto_merge(github, &pr.node_id, config.review.auto_merge)?;
        record_verdict(ledger, "review", &input.repo, pr.number, Some(&pr.head_sha), "success", &[], &[])?;
        return Ok(CheckConclusion::Success);
    }

    let fixed = evaluate_fixed_review_rules(&config, input, &pr, ci_run.as_ref(), &events)?;
    if !fixed.reasons.is_empty() {
        let reason_strings: Vec<String> = fixed.reasons.iter().map(|r| r.reason.clone()).collect();
        conclude_review(
            github,
            &input.repo,
            &pr.head_sha,
            &input.run_url,
            CheckConclusion::ActionRequired,
            "Requires maintainer review",
            config.review.min_probability,
            &fixed.reasons,
            None,
        )?;
        record_verdict(
            ledger,
            "review",
            &input.repo,
            pr.number,
            Some(&pr.head_sha),
            "action_required",
            &reason_strings,
            &[],
        )?;
        return Ok(CheckConclusion::ActionRequired);
    }

    let Some(issue_number) = fixed.issue_number else {
        return Err(Error::Validation("fixed review rules returned no issue number".to_owned()));
    };
    let Some(base_sha) = fixed.merge_base else {
        return Err(Error::Validation("fixed review rules returned no merge-base SHA".to_owned()));
    };

    let issue = github.get_issue(&input.repo, issue_number)?;
    let diff = git_stdout(&input.repo_path, &["diff", &base_sha, &pr.head_sha])?;
    let classifiers = load_review_classifiers(&input.repo_path)?;
    let questions: BTreeMap<String, JevQuestion> = classifiers
        .iter()
        .map(|(name, c)| {
            (
                name.clone(),
                JevQuestion { kind: "choice", instructions: c.instructions.clone(), criteria: c.criteria.clone() },
            )
        })
        .collect();

    let state = serde_json::json!({
        "issue": {
            "number": issue.number,
            "title": issue.title,
            "description": issue.body.as_deref().unwrap_or(""),
        },
        "pull_request": {
            "title": pr.title,
            "description": pr.body,
        },
        "diff": diff,
    });

    let jev_response = jev.evaluate(&config.review.jev_model, state, &questions)?;
    let scores = score_review_answers(&classifiers, &jev_response.answers, config.review.min_probability);
    let failed_names: Vec<String> = scores.iter().filter(|s| !s.allowed).map(|s| s.name.clone()).collect();

    let jev_summary =
        ReviewJevSummary { model: jev_response.model, input_tokens: jev_response.usage.input_tokens, answers: scores };

    let (conclusion, verdict, hold_reasons) = if failed_names.is_empty() {
        (CheckConclusion::Success, "May merge on its own", Vec::new())
    } else {
        (
            CheckConclusion::ActionRequired,
            "Requires maintainer review",
            vec![HoldReason { reason: format!("Jev held {}", failed_names.join(", ")), findings: Vec::new() }],
        )
    };

    conclude_review(
        github,
        &input.repo,
        &pr.head_sha,
        &input.run_url,
        conclusion,
        verdict,
        config.review.min_probability,
        &hold_reasons,
        Some(&jev_summary),
    )?;

    if conclusion == CheckConclusion::Success {
        maybe_enable_auto_merge(github, &pr.node_id, config.review.auto_merge)?;
    }

    let reason_strings: Vec<String> = hold_reasons.iter().map(|r| r.reason.clone()).collect();
    record_verdict(
        ledger,
        "review",
        &input.repo,
        pr.number,
        Some(&pr.head_sha),
        conclusion.as_str(),
        &reason_strings,
        &failed_names,
    )?;

    Ok(conclusion)
}

struct FixedReviewEvaluation {
    reasons: Vec<HoldReason>,
    issue_number: Option<u64>,
    merge_base: Option<String>,
}

fn resolve_pr_number(
    github: &GitHubClient,
    input: &ReviewTriageInput,
    floor: ProbabilityFloor,
    ledger: Option<&Ledger>,
) -> Result<Option<u64>> {
    if input.event_name == "workflow_run" {
        let sha = input
            .head_sha
            .as_deref()
            .ok_or_else(|| Error::Validation("head_sha is required when event is workflow_run".to_owned()))?;
        if let Some(number) = github.find_open_pr_for_commit(&input.repo, sha)? {
            return Ok(Some(number));
        }
        let reason = HoldReason { reason: format!("no open pull request has head commit {sha}"), findings: Vec::new() };
        conclude_review(
            github,
            &input.repo,
            sha,
            &input.run_url,
            CheckConclusion::ActionRequired,
            "Requires maintainer review",
            floor,
            std::slice::from_ref(&reason),
            None,
        )?;
        record_verdict(ledger, "review", &input.repo, 0, Some(sha), "action_required", &[reason.reason], &[])?;
        return Ok(None);
    }

    input
        .pr_number
        .ok_or_else(|| Error::Validation("pr_number is required for non-workflow_run events".to_owned()))
        .map(Some)
}

fn evaluate_fixed_review_rules(
    config: &ProjectConfig,
    input: &ReviewTriageInput,
    pr: &GitHubPullRequest,
    ci_run: Option<&crate::github::CiRun>,
    events: &[crate::github::IssueEvent],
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
        let base_refspec = format!("+refs/heads/{}:refs/triage/base", pr.base_ref);
        let head_refspec = format!("+refs/pull/{}/head:refs/triage/head", pr.number);
        git_status(
            &input.repo_path,
            &[
                "-c",
                "credential.helper=",
                "-c",
                "credential.helper=!gh auth git-credential",
                "fetch",
                "--quiet",
                "--no-tags",
                "origin",
                &base_refspec,
                &head_refspec,
            ],
        )?;
    }

    let merge_base = git_stdout(&input.repo_path, &["merge-base", &pr.base_sha, &pr.head_sha])?.trim().to_owned();

    let touched_paths = changed_paths(&input.repo_path, &merge_base, &pr.head_sha)?;
    let guardrail_patterns_raw = read_optional_file(&input.repo_path.join(".agents/guardrails"))?;
    let protected_patterns_raw = read_optional_file(&input.repo_path.join(".agents/protected"))?;

    if let Some(raw) = guardrail_patterns_raw {
        let patterns = listed_patterns(&raw);
        let matches = covered_paths(&touched_paths, &patterns);
        if !matches.is_empty() {
            reasons.push(HoldReason {
                reason: "changes guardrail files".to_owned(),
                findings: matches.into_iter().map(|p| p.display().to_string()).collect(),
            });
        }
    }

    if let Some(raw) = protected_patterns_raw {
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
        let cmd_reasons = run_review_rules_cmd(&input.repo_path, cmd, &merge_base, &pr.head_sha)?;
        reasons.extend(cmd_reasons);
    }

    let issue_number = extract_issue_number(&pr.body, &pr.head_ref);
    if issue_number.is_none() {
        reasons.push(HoldReason { reason: "names no GitHub issue".to_owned(), findings: Vec::new() });
    }

    Ok(FixedReviewEvaluation { reasons, issue_number, merge_base: Some(merge_base) })
}

#[expect(clippy::too_many_arguments, reason = "conclude_review posts all fields of a GitHub check run")]
fn conclude_review(
    github: &GitHubClient,
    repo: &RepoId,
    head_sha: &str,
    run_url: &str,
    conclusion: CheckConclusion,
    verdict: &str,
    floor: ProbabilityFloor,
    reasons: &[HoldReason],
    jev: Option<&ReviewJevSummary>,
) -> Result<()> {
    let summary = render_summary(verdict, floor, reasons, jev);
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

    github.create_check_run(
        repo,
        &CheckRunRequest {
            name: "Review triage".to_owned(),
            head_sha: head_sha.to_owned(),
            conclusion: conclusion.as_str().to_owned(),
            details_url: run_url.to_owned(),
            output: CheckRunOutput { title, summary },
        },
    )
}

fn maybe_enable_auto_merge(github: &GitHubClient, pr_node_id: &str, mode: AutoMergeMode) -> Result<()> {
    if mode != AutoMergeMode::Off {
        github.enable_auto_merge(pr_node_id, mode)?;
    }
    Ok(())
}

fn format_issue_feedback(reasons: &[String]) -> String {
    let mut body = String::from(FEEDBACK_MARKER);
    body.push_str("\nIssue triage moved this issue to `egregore:under-specified`. Fix these checks and re-apply `egregore:triage`:\n");
    for reason in reasons {
        body.push_str("\n- ");
        body.push_str(reason);
    }
    body
}

#[expect(clippy::too_many_arguments, reason = "maps directly onto the triage_verdicts schema columns")]
fn record_verdict(
    ledger: Option<&Ledger>,
    kind: &str,
    repo: &RepoId,
    target_number: u64,
    head_sha: Option<&str>,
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
        kind: kind.to_owned(),
        repo: repo.to_string(),
        target_number,
        head_sha: head_sha.map(str::to_owned),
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

fn changed_paths(repo_path: &Path, base: &str, head: &str) -> Result<Vec<PathBuf>> {
    let output = git_stdout(repo_path, &["diff", "-z", "--name-status", "--find-renames", base, head])?;
    let mut fields = output.split('\0').filter(|f| !f.is_empty());
    let mut paths = Vec::new();

    while let Some(status) = fields.next() {
        let kind = status.chars().next();
        match kind {
            Some('R' | 'C') => {
                if let Some(src) = fields.next() {
                    paths.push(PathBuf::from(src));
                }
                if let Some(dst) = fields.next() {
                    paths.push(PathBuf::from(dst));
                }
            }
            Some(_) => {
                if let Some(name) = fields.next() {
                    paths.push(PathBuf::from(name));
                }
            }
            None => {}
        }
    }

    paths.sort();
    paths.dedup();
    Ok(paths)
}

fn run_review_rules_cmd(repo_path: &Path, cmd: &[String], base: &str, head: &str) -> Result<Vec<HoldReason>> {
    let Some((program, args)) = cmd.split_first() else {
        return Ok(Vec::new());
    };
    let output = Command::new(program)
        .args(args)
        .arg(base)
        .arg(head)
        .current_dir(repo_path)
        .output()
        .map_err(|err| Error::RuleCommand(format!("failed to execute `{program}`: {err}")))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error::RuleCommand(format!("`{program}` exited with {}: {}", output.status, stderr.trim())));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_rule_command_output(&stdout)
}

fn git_stdout(repo_path: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo_path)
        .output()
        .map_err(|err| Error::Git(format!("failed to run git: {err}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Git(format!("git {} failed: {}", args.join(" "), stderr.trim())));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn git_status(repo_path: &Path, args: &[&str]) -> Result<()> {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo_path)
        .output()
        .map_err(|err| Error::Git(format!("failed to run git: {err}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Git(format!("git {} failed: {}", args.join(" "), stderr.trim())));
    }
    Ok(())
}
