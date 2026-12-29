//! `egregore triage lints`: judges a pull request's change against the project's decision-model lints, keeps the report
//! comment, and posts the `Lints` commit status.

use std::collections::BTreeMap;
use std::fmt;

use egregore_factory_rules::config::{LintResult, ProjectConfig};
use egregore_factory_rules::diff::ChangeDiff;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{CodeForge, CommitStatusRequest, GitInspector, PullRequest};
use egregore_factory_rules::triage::classifiers::{Lint, load_lints};
use egregore_factory_rules::triage::lints::{LINT_REPORT_MARKER, LINTS, LintStatus, LintVerdict, lint_report};
use egregore_factory_rules::triage::review_rules::maintainer_sign_off;

use super::review::{CommitSource, ReviewTriageInput, changed_lines};
use super::{Triggering, awaits_fork_label, triggering_pull_request};
use crate::lint::{LintQuestions, ModelConnector, lints_need_a_model};

/// Port dependencies injected into [`run_lint_triage`].
pub struct LintTriageDeps<'a> {
    pub forge: &'a dyn CodeForge,
    pub git: &'a dyn GitInspector,
    /// Builds the model that judges the project's lints. Runs only when a lint has a file to judge.
    pub connect: &'a ModelConnector<'a>,
}

impl fmt::Debug for LintTriageDeps<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LintTriageDeps").field("repo", &self.forge.repo_id().to_string()).finish_non_exhaustive()
    }
}

/// What a `triage lints` run did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LintTriageOutcome {
    Posted(LintStatus),
    /// Nothing was published, for the reason given.
    Silent(LintSilence),
}

/// Why a `triage lints` run publishes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LintSilence {
    /// The project has no enabled lint, or runs none in CI.
    NoLintsInCi,
    /// The commit is no longer the head of an open pull request.
    Stale,
    /// A fork pull request waits for the maintainer's `egregore:review` label.
    ForkAwaitsLabel,
    CiNotPassed,
}

impl fmt::Display for LintTriageOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Posted(status) => f.write_str(&status.description()),
            Self::Silent(silence) => f.write_str(match silence {
                LintSilence::NoLintsInCi => "No lints run in CI, so there is no `Lints` status to post",
                LintSilence::Stale => "The commit is no longer the head of an open pull request",
                LintSilence::ForkAwaitsLabel => "The fork pull request waits for the `egregore:review` label",
                LintSilence::CiNotPassed => "CI has not passed, so the lints wait",
            }),
        }
    }
}

/// Judges the pull request the event names with the manifest and lints under `input.repo_path`, the default branch's
/// checkout, so a pull request cannot edit what judges it. A failed, held, or warned lint is a verdict, not an error.
///
/// # Errors
///
/// Returns an error when config, git, or the forge fails. When the lints cannot load or the model cannot answer, the
/// `Lints` status says why before the error returns.
pub fn run_lint_triage(deps: &LintTriageDeps<'_>, input: &ReviewTriageInput) -> Result<LintTriageOutcome> {
    let config = ProjectConfig::load_from_repo(&input.repo_path)?;
    let lints = load_lints(&input.repo_path).map(|found| found.filter(|lints| !lints.is_empty()));
    if !config.lint.run.runs_in_ci() || matches!(lints, Ok(None)) {
        return Ok(LintTriageOutcome::Silent(LintSilence::NoLintsInCi));
    }
    let head_sha = input.head_sha.as_deref();
    let number = match triggering_pull_request(deps.forge, &input.event_name, head_sha, input.pr_number)? {
        Triggering::PullRequest(number) => number,
        Triggering::Stale { .. } => return Ok(LintTriageOutcome::Silent(LintSilence::Stale)),
    };
    let pr = deps.forge.get_pull_request(number)?;
    let head = Head { deps, input, pr: &pr };
    if maintainer_sign_off(&input.maintainer, &pr.head_sha, &deps.forge.list_pr_reviews(number)?).is_some() {
        return head.post(LintStatus::Approved);
    }
    if let Some(silence) = silence(deps.forge, &input.maintainer, &pr)? {
        return Ok(LintTriageOutcome::Silent(silence));
    }
    match lints {
        Ok(Some(lints)) => head.judge(&config, &lints),
        Ok(None) => Ok(LintTriageOutcome::Silent(LintSilence::NoLintsInCi)),
        Err(err) => head.unanswered(err),
    }
}

/// Returns why the pull request's lints wait, when they do.
fn silence(forge: &dyn CodeForge, maintainer: &str, pr: &PullRequest) -> Result<Option<LintSilence>> {
    let ci_run = forge.latest_ci_run(&pr.head_sha)?;
    let events = forge.list_issue_events(pr.number)?;
    Ok(if awaits_fork_label(maintainer, pr, ci_run.as_ref(), &events) {
        Some(LintSilence::ForkAwaitsLabel)
    } else if ci_run.and_then(|run| run.conclusion).as_deref() != Some("success") {
        Some(LintSilence::CiNotPassed)
    } else {
        None
    })
}

/// The pull request head a run publishes on.
struct Head<'a> {
    deps: &'a LintTriageDeps<'a>,
    input: &'a ReviewTriageInput,
    pr: &'a PullRequest,
}

impl Head<'_> {
    fn judge(&self, config: &ProjectConfig, lints: &BTreeMap<String, Lint>) -> Result<LintTriageOutcome> {
        let diff = self.diff()?;
        let questions = LintQuestions::about(lints, &diff, &config.lint.exclude);
        if questions.is_empty() {
            self.report(config, &[], ReportedOn::ExistingOnly)?;
            return self.post(LintStatus::NothingApplies);
        }
        let model = match (self.deps.connect)(config) {
            Ok(Some(model)) => model,
            Ok(None) => return self.unanswered(lints_need_a_model(config)),
            Err(err) => return self.unanswered(err),
        };
        match questions.ask(model.as_ref(), &config.lint.thresholds) {
            Ok(judgement) => {
                let passed = judgement.verdicts.iter().all(|verdict| verdict.result == LintResult::Pass);
                let reported = if passed { ReportedOn::ExistingOnly } else { ReportedOn::NewOrExisting };
                self.report(config, &judgement.verdicts, reported)?;
                self.post(LintStatus::of(&judgement.verdicts))
            }
            Err(Error::TooLargeForModel(_)) => {
                self.post(LintStatus::TooLarge(changed_lines(diff.size(&config.review.size_exclude))))
            }
            Err(err) => self.unanswered(err),
        }
    }

    fn diff(&self) -> Result<ChangeDiff> {
        let (git, repo_path, pr) = (self.deps.git, &self.input.repo_path, self.pr);
        if self.input.commit_source == CommitSource::FetchOrigin {
            git.fetch_pr_refs(repo_path, &pr.base_ref, pr.number)?;
        }
        let merge_base = git.merge_base(repo_path, &pr.base_sha, &pr.head_sha)?;
        git.diff(repo_path, &merge_base, &pr.head_sha)
    }

    /// Writes the report on this head into the pull request's report comment.
    fn report(&self, config: &ProjectConfig, verdicts: &[LintVerdict], reported: ReportedOn) -> Result<()> {
        let comments = self.deps.forge.report_comments(self.pr.number, LINT_REPORT_MARKER)?;
        let existing =
            comments.iter().rev().find(|comment| comment.is_from_triage(config.forge.kind, &self.input.maintainer));
        let body = lint_report(&self.pr.head_sha, verdicts);
        match (existing, reported) {
            (Some(comment), _) => self.deps.forge.edit_pull_request_comment(self.pr.number, comment.id, &body),
            (None, ReportedOn::NewOrExisting) => self.deps.forge.comment_on_pull_request(self.pr.number, &body),
            (None, ReportedOn::ExistingOnly) => Ok(()),
        }
    }

    fn post(&self, status: LintStatus) -> Result<LintTriageOutcome> {
        self.deps.forge.create_commit_status(&CommitStatusRequest {
            context: LINTS.to_owned(),
            sha: self.pr.head_sha.clone(),
            state: status.state(),
            target_url: self.input.run_url.clone(),
            description: status.description(),
        })?;
        Ok(LintTriageOutcome::Posted(status))
    }

    /// Posts why the lints could not be judged, then returns `failure`, which also fails the job.
    fn unanswered(&self, failure: Error) -> Result<LintTriageOutcome> {
        match self.post(LintStatus::Unanswered(failure.to_string())) {
            Ok(_) => Err(failure),
            Err(err) => Err(Error::Forge(format!("{failure}; publishing the {LINTS} status failed: {err}"))),
        }
    }
}

/// Which report comments a run writes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReportedOn {
    /// Creates the comment when the pull request has none.
    NewOrExisting,
    ExistingOnly,
}
