//! Review triage that the daemon runs: judging a pull request head, storing the verdict, and posting it.

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::daemon::effect::{failed_judgement_key, failed_review_post_key};
use egregore_factory_rules::daemon::reconciler::JudgementCause;
use egregore_factory_rules::daemon::world::HoldRelease;
use egregore_factory_rules::daemon_log::DaemonEvent;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{PullRequest, RepoId, StatusVerdict};

use super::{Applied, Executor, Outcome, ProjectHandle, attempt};
use crate::triage::review::{
    CiEvidence, CommitSource, HeadJudgement, ReviewDeps, ReviewGrounds, approved_head, judge_head, post_stored_verdict,
    pull_request_at, store_judgement,
};

impl Executor<'_> {
    /// Judges `head_sha`, stores the verdict, then posts it. Records when it failed, so that later passes judge the
    /// other heads first.
    pub(super) fn judge_review(
        &self,
        repo: &RepoId,
        pr_number: u64,
        head_sha: &str,
        cause: JudgementCause,
    ) -> Outcome<Applied> {
        let judged = self.judge_and_post(repo, pr_number, head_sha, cause);
        if let Err(failure) = &judged {
            let key = failed_judgement_key(repo, pr_number, head_sha);
            let reason = failure.error.to_string();
            attempt("record failed judgement", self.deps.ledger.renew_effect(&key, self.now_epoch_secs, &reason))?;
        }
        judged
    }

    /// A post that fails leaves the verdict stored, and a later pass posts it.
    fn judge_and_post(&self, repo: &RepoId, pr_number: u64, head_sha: &str, cause: JudgementCause) -> Outcome<Applied> {
        let project = self.project(repo)?;
        let Some(pr) = attempt("read pull request", pull_request_at(project.forge, (pr_number, head_sha)))? else {
            return Ok(Applied::Deferred);
        };
        let judged = match cause {
            // An approval passes before any rule, so it needs neither the rules nor the decision model.
            JudgementCause::Released(HoldRelease::Approved) => {
                approved_head(project.forge, project.config.tracker.effective_maintainer(repo), pr)
            }
            JudgementCause::CiPassed | JudgementCause::Released(HoldRelease::Labelled) => {
                self.judge_by_default_branch(project, pr)
            }
        };
        let Some(judgement) = attempt("judge pull request", judged)? else {
            return Ok(Applied::Deferred);
        };
        // A pause drops the verdict unstored, as it does for an issue.
        if attempt("read daemon polling state", self.paused())? {
            return Ok(Applied::Paused);
        }
        let stored = attempt("store review verdict", store_judgement(self.deps.ledger, repo, &judgement))?;
        let failed = failed_judgement_key(repo, pr_number, head_sha);
        attempt("forget failed judgement", self.deps.ledger.forget_effect(&failed))?;
        self.log(&DaemonEvent::ReviewJudged { repo, pr_number, verdict: &stored })?;
        self.post(project, &judgement.pr, &stored)?;
        Ok(Applied::Done)
    }

    pub(super) fn post_review_verdict(
        &self,
        repo: &RepoId,
        pr_number: u64,
        head_sha: &str,
        verdict: &StatusVerdict,
    ) -> Outcome<Applied> {
        let project = self.project(repo)?;
        let Some(pr) = attempt("read pull request", pull_request_at(project.forge, (pr_number, head_sha)))? else {
            return Ok(Applied::Deferred);
        };
        self.post(project, &pr, verdict)?;
        Ok(Applied::Done)
    }

    /// Judges the head by the rules, classifiers, and settings on the tip of the project's default branch. The
    /// operator's checkout may have another branch checked out, and agents can move its refs.
    fn judge_by_default_branch(&self, project: &ProjectHandle<'_>, pr: PullRequest) -> Result<Option<HeadJudgement>> {
        let ProjectHandle { repo, path, config, tracker, forge } = project;
        let tools = self.deps.review.ok_or_else(|| Error::Config("no tools to judge pull requests with".to_owned()))?;
        let git = (tools.git)(config.forge.kind);
        let clone = tools.clones.join(repo.folder_name());
        let tip = forge.branch_head_sha(&config.default_branch)?;
        git.check_out_tip(&clone, path, &config.default_branch, &tip)?;
        let rules = ProjectConfig::load_layered(&clone, &self.config.defaults)?;
        let model = (self.deps.decision_model)(&rules).map_err(|error| point_to_checkout(error, project, &rules))?;
        let deps = ReviewDeps {
            forge: *forge,
            tracker: *tracker,
            classifier: Ok(model.as_deref()),
            git: git.as_ref(),
            rules: tools.rules,
            ledger: Some(self.deps.ledger),
        };
        let grounds = ReviewGrounds {
            repo_path: &clone,
            maintainer: rules.tracker.effective_maintainer(repo),
            commit_source: CommitSource::FetchOrigin,
            ci: CiEvidence::SeenPassed,
        };
        judge_head(&deps, grounds, &rules, pr)
    }

    /// Posts `verdict` on `pr`'s head, logging a failure once for each head and reason, since every pass tries again.
    fn post(&self, project: &ProjectHandle<'_>, pr: &PullRequest, verdict: &StatusVerdict) -> Outcome<()> {
        let Err(error) = post_stored_verdict(project.forge, pr, verdict) else {
            return Ok(());
        };
        let key = failed_review_post_key(&project.repo, pr.number, &pr.head_sha, &error.to_string());
        if attempt("read applied effects", self.deps.ledger.is_effect_applied(&key))? {
            return Ok(());
        }
        self.log(&DaemonEvent::CallFailed { repo: Some(&project.repo), call: "post review verdict", error: &error })?;
        attempt("record effect", self.deps.ledger.record_effect(&key, self.now_epoch_secs))
    }
}

/// Adds to `error`, why the decision model of `rules` cannot be made, that the project's checkout names another one.
/// Startup asks for the key of the model that the checkout names.
fn point_to_checkout(error: Error, project: &ProjectHandle<'_>, rules: &ProjectConfig) -> Error {
    let Error::Config(reason) = &error else { return error };
    if project.config.classifier == rules.classifier {
        return error;
    }
    Error::Config(format!(
        "{reason} First update the checkout at {}: its [classifier] differs from the one on `{}`.",
        project.path.display(),
        project.config.default_branch
    ))
}
