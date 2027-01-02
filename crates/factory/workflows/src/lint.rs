//! Decision-model lints, rubrics in `.agents/lints/` judged against the diff a change makes, and `egregore lint`, which
//! judges the working tree with them.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use egregore_factory_rules::config::{LintResult, LintRun, LintThresholds, ProjectConfig, ReviewRuns};
use egregore_factory_rules::diff::ChangeDiff;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::guardrails::covers;
use egregore_factory_rules::hooks::HookVerdict;
use egregore_factory_rules::ports::{ClassificationRequest, ClassifierBackend, GitInspector};
use egregore_factory_rules::triage::classifiers::{LINTS_DIR, Lint, choice_questions, load_lints};
use egregore_factory_rules::triage::lints::{LintVerdict, score_lints, worst_result};

use crate::change::{WorkingChange, working_change};
use crate::diagnose::{DoctorFinding, badged_line};

/// Tells an agent whose lints cannot run locally, in a project whose CI runs them, that the pull request need not wait
/// for them.
const LINTS_JUDGED_IN_CI: &str =
    "The lints run in the `Lints` job, so the pull request need not wait for a local result.";

/// Says what becomes of a pull request whose lints could not run locally, given where the project runs them.
#[must_use]
pub const fn unrun_lints_note(run: LintRun) -> &'static str {
    match run {
        LintRun::Ci | LintRun::Both => LINTS_JUDGED_IN_CI,
        LintRun::Before => "No CI job runs these lints, so the pull request need not wait for them.",
    }
}

/// Builds a decision model for a project, or returns `None` when there is none to build.
pub type ModelConnector<'a> = dyn Fn(&ProjectConfig) -> Result<Option<Box<dyn ClassifierBackend>>> + 'a;

/// Port dependencies injected into [`run_lints`].
pub struct LintDeps<'a> {
    pub git: &'a dyn GitInspector,
    /// Builds the model that judges the project's lints, or returns `None` when its backend is `none`. Runs only when
    /// there are lints and a diff to judge, so nothing to judge needs no model credentials.
    pub connect: &'a ModelConnector<'a>,
    /// Builds the model that judges when the lints' own model cannot be built or fails a call, or returns `None` when the
    /// project has no fallback. Runs only then.
    pub fallback: &'a ModelConnector<'a>,
}

impl fmt::Debug for LintDeps<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LintDeps").finish_non_exhaustive()
    }
}

/// The lints to ask about a change, grouped by the diff each one judges.
pub(crate) struct LintQuestions<'a> {
    by_diff: BTreeMap<String, BTreeMap<&'a String, &'a Lint>>,
}

impl<'a> LintQuestions<'a> {
    /// Leaves out the files `exclude` names, then gives each lint the files it judges. A lint left with no file is not
    /// asked. Lints that judge the same diff share one request.
    pub(crate) fn about(lints: &'a BTreeMap<String, Lint>, change: &ChangeDiff, exclude: &[String]) -> Self {
        let change = change.keeping(|path| !exclude.iter().any(|pattern| covers(pattern, path)));
        let mut by_diff: BTreeMap<String, BTreeMap<&String, &Lint>> = BTreeMap::new();
        for (name, lint) in lints {
            let judged = change.keeping(|path| lint.judges(path));
            if !judged.authored.is_empty() {
                by_diff.entry(judged.for_model()).or_default().insert(name, lint);
            }
        }
        Self { by_diff }
    }

    /// Returns whether no lint has a file to judge.
    pub(crate) fn is_empty(&self) -> bool {
        self.by_diff.is_empty()
    }

    /// Asks `model` about each diff, and nothing else about the change, and scores each lint against its thresholds, or
    /// else `defaults`.
    ///
    /// # Errors
    ///
    /// Returns an error when a call fails or the model leaves a lint unanswered.
    pub(crate) fn ask(&self, model: &dyn ClassifierBackend, defaults: &LintThresholds) -> Result<LintJudgement> {
        let mut judgement = LintJudgement { model: String::new(), verdicts: Vec::new() };
        for (diff, lints) in &self.by_diff {
            let request = ClassificationRequest {
                state: serde_json::json!({ "diff": diff }),
                questions: choice_questions(lints.iter().map(|(name, lint)| (*name, &lint.rubric))),
            };
            let response = model.evaluate(&request)?;
            judgement.verdicts.extend(score_lints(lints.iter().map(|(n, l)| (*n, *l)), &response.answers, defaults)?);
            judgement.model = response.model;
        }
        judgement.verdicts.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(judgement)
    }
}

/// What a model found in a change, one verdict per lint it was asked about, in name order.
#[derive(Debug)]
pub struct LintJudgement {
    pub model: String,
    pub verdicts: Vec<LintVerdict>,
}

/// What `egregore lint` found.
#[derive(Debug)]
pub enum LintOutcome {
    NoLints,
    /// The working tree changes nothing but generated files, if any, since its merge base with `base`. `generated` names
    /// how many generated files it changes, when it changes any.
    EmptyDiff {
        base: String,
        generated: Option<String>,
    },
    /// No file the working tree changes is left for any lint to judge.
    NothingApplies,
    /// A decision model judged the lints. `fallback_cause` says why the fallback model judged instead of the lints' own,
    /// when it did.
    Judged {
        judgement: LintJudgement,
        fallback_cause: Option<String>,
    },
}

impl LintOutcome {
    /// Returns whether no lint failed. Nothing to judge counts as a pass.
    #[must_use]
    pub fn passed(&self) -> bool {
        match self {
            Self::NoLints | Self::EmptyDiff { .. } | Self::NothingApplies => true,
            Self::Judged { judgement, .. } => worst_result(&judgement.verdicts) != Some(LintResult::Fail),
        }
    }

    /// Renders one doctor-style line per lint, then a tally naming the model.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        match self {
            Self::NoLints => vec![nothing_to_judge(&format!("no lint in {LINTS_DIR}/"))],
            Self::EmptyDiff { base, generated } => {
                let apart = generated.as_ref().map_or_else(String::new, |files| format!(", apart from {files}"));
                vec![nothing_to_judge(&format!("no changes since the merge base with {base}{apart}"))]
            }
            Self::NothingApplies => vec![nothing_to_judge("no lint judges a changed file")],
            Self::Judged { judgement, fallback_cause } => judged_lines(judgement, fallback_cause.as_deref()),
        }
    }
}

fn judged_lines(judgement: &LintJudgement, fallback_cause: Option<&str>) -> Vec<String> {
    let LintJudgement { model, verdicts } = judgement;
    let passing = verdicts.iter().filter(|verdict| verdict.result == LintResult::Pass).count();
    let judge = match fallback_cause {
        None => model.clone(),
        Some(cause) => format!("{model} as the [lint] fallback, because the lints' decision model failed: {cause}"),
    };
    let tally = format!("{passing} of {} lints pass, judged by {judge}", verdicts.len());
    verdicts.iter().map(verdict_line).chain([tally]).collect()
}

fn verdict_line(verdict: &LintVerdict) -> String {
    badged_line(&verdict.result.as_str().to_uppercase(), &verdict.name, &verdict.detail())
}

/// Returns whether something starts the project's `Lints` job, which is part of the review workflow. A project whose
/// review triage runs in CI has the job wherever it keeps the workflow. Where the daemon must start the workflow, it
/// does so only for review triage in CI.
///
/// # Errors
///
/// Returns an error if the checkout's CI file cannot be read.
pub(crate) fn has_lints_job(config: &ProjectConfig, repo_path: &Path) -> Result<bool> {
    let forge = config.forge.kind;
    Ok(config.review.runs == ReviewRuns::Ci || (!forge.dispatches_triage() && forge.has_review_workflow(repo_path)?))
}

/// Judges the diff from the merge base of `base` (the manifest's `default_branch` when `None`) and `HEAD` to the
/// working tree against each lint in `.agents/lints/`.
///
/// # Errors
///
/// Returns an error when a lint is invalid, git fails, the project has no decision model, or the model fails with no
/// fallback to judge instead.
pub fn run_lints(
    deps: &LintDeps<'_>,
    config: &ProjectConfig,
    repo_path: &Path,
    base: Option<&str>,
) -> Result<LintOutcome> {
    let lints = load_lints(repo_path)?;
    if lints.is_empty() {
        return Ok(LintOutcome::NoLints);
    }
    let base = base.unwrap_or(&config.default_branch);
    let WorkingChange { diff, .. } = working_change(deps.git, repo_path, base)?;
    if diff.authored.is_empty() {
        return Ok(LintOutcome::EmptyDiff { base: base.to_owned(), generated: diff.generated_files() });
    }
    let questions = LintQuestions::about(&lints, &diff, &config.lint.exclude);
    if questions.is_empty() {
        return Ok(LintOutcome::NothingApplies);
    }
    let ask = |model: &dyn ClassifierBackend| questions.ask(model, &config.lint.thresholds);
    let (judgement, fallback_cause) = judge_with_fallback(deps, config, &ask)?;
    Ok(LintOutcome::Judged { judgement, fallback_cause })
}

/// Returns the error for lints whose decision model backend is `none`.
pub(crate) fn lints_need_a_model(config: &ProjectConfig) -> Error {
    let table = config.lint.judge(&config.classifier).table();
    Error::Config(format!("lints need a decision model, but [{table}].backend is `none`"))
}

/// Runs the lints against `base` before a pull request opens and shows the agent what they found, without ever refusing
/// the pull request. A project whose lints run only in CI, or one with nothing to judge, allows without a notice.
#[must_use]
pub fn advise_on_lints(deps: &LintDeps<'_>, config: &ProjectConfig, repo_path: &Path, base: &str) -> HookVerdict {
    if !config.lint.run.runs_before() {
        return HookVerdict::Allow;
    }
    let in_ci = if config.lint.run.runs_in_ci() {
        " A failing lint fails the `Lints` status in CI, and an agent repairs it."
    } else {
        ""
    };
    let advisory = format!(
        "Lints are advisory here and do not block the pull request.{in_ci} `egregore lint --base {base}` judges them \
         again."
    );
    let outcome = match run_lints(deps, config, repo_path, Some(base)) {
        Ok(outcome) => outcome,
        Err(err) => {
            let note = unrun_lints_note(config.lint.run);
            return HookVerdict::AllowWithNotice(format!("Lints could not run: {err}\n{note}"));
        }
    };
    let LintOutcome::Judged { judgement, .. } = &outcome else {
        return HookVerdict::Allow;
    };
    let verdict = match worst_result(&judgement.verdicts) {
        Some(LintResult::Fail) => "Lints failed.",
        Some(LintResult::Hold) => "Lints hold this change for the operator.",
        Some(LintResult::Warn) => "Lints passed with warnings.",
        Some(LintResult::Pass) | None => "Lints passed.",
    };
    HookVerdict::AllowWithNotice(format!("{verdict} {advisory}\n{}", outcome.lines().join("\n")))
}

/// Judges with the lints' model, or with the fallback when that model cannot be built or fails a call, returning why it
/// fell back. A model that answers is final, so a failing lint never reaches the fallback.
fn judge_with_fallback(
    deps: &LintDeps<'_>,
    config: &ProjectConfig,
    ask: &dyn Fn(&dyn ClassifierBackend) -> Result<LintJudgement>,
) -> Result<(LintJudgement, Option<String>)> {
    let judged = match (deps.connect)(config) {
        Ok(Some(model)) => ask(model.as_ref()),
        Ok(None) => return Err(lints_need_a_model(config)),
        Err(err) => Err(err),
    };
    let cause = match judged {
        Ok(judgement) => return Ok((judgement, None)),
        Err(cause) => cause,
    };
    let fallback = match (deps.fallback)(config) {
        Ok(Some(model)) => model,
        Ok(None) => return Err(cause),
        Err(err) => return Err(both_failed(&cause, &err)),
    };
    let judgement = ask(fallback.as_ref()).map_err(|err| both_failed(&cause, &err))?;
    Ok((judgement, Some(cause.to_string())))
}

fn both_failed(cause: &Error, fallback: &Error) -> Error {
    Error::Classifier(format!(
        "the lints' decision model failed ({cause}), and so did the [lint] fallback ({fallback})"
    ))
}

fn nothing_to_judge(reason: &str) -> String {
    DoctorFinding::pass("lints", format!("{reason}, so there is nothing to judge")).to_string()
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::time::{SystemTime, UNIX_EPOCH};

    use egregore_factory_rules::config::ProjectConfig;
    use egregore_factory_rules::diff::ChangeDiff;
    use egregore_factory_rules::error::{Error, Result};
    use egregore_factory_rules::ports::{
        ClassificationRequest, ClassificationResponse, ClassifierAnswer, ClassifierBackend, ClassifierUsage,
        CommitMessage, GitInspector,
    };

    use egregore_factory_rules::hooks::HookVerdict;

    use super::{LintDeps, LintOutcome, ModelConnector, advise_on_lints, run_lints};

    const COMMENTS: &str = "instructions: Does a comment restate the code?\ncriteria:\n  clean: No comment restates code.\n  restates: A comment restates code.\nmerges_on: [clean]\n";
    const NAMES: &str =
        "instructions: Do names say what things are?\ncriteria:\n  clear: Yes.\n  vague: No.\nmerges_on: [clear]\n";
    const DIFF: &str = "diff --git a/src/lib.rs b/src/lib.rs\n+++ b/src/lib.rs\n+// adds one to x\n+x += 1;\n";

    static NEXT_DIR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    struct Repo(PathBuf);

    impl Repo {
        fn with_lints(lints: &[(&str, &str)]) -> Self {
            let nanos = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
            let path = std::env::temp_dir().join(format!(
                "egregore-lint-{nanos}-{}-{}",
                std::process::id(),
                NEXT_DIR.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            for (name, yaml) in lints {
                let file = path.join(".agents/lints").join(format!("{name}.yml"));
                fs::create_dir_all(file.parent().expect("lints dir")).expect("mkdir lints");
                fs::write(file, yaml).expect("write lint");
            }
            Self(path)
        }
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).expect("cleanup temp dir");
        }
    }

    /// Answers merge-base with a fixed SHA and serves `diff` from it, recording what it was asked.
    struct FakeGit {
        diff: &'static str,
        merge_base_asked: RefCell<Vec<(String, String)>>,
        diffed_from: RefCell<Vec<String>>,
    }

    impl FakeGit {
        fn serving(diff: &'static str) -> Self {
            Self { diff, merge_base_asked: RefCell::default(), diffed_from: RefCell::default() }
        }
    }

    impl GitInspector for FakeGit {
        fn check_out_tip(&self, _: &Path, _: &Path, _: &str, _: &str) -> Result<()> {
            Err(Error::Git("lints never check out the default branch".to_owned()))
        }

        fn fetch_pr_refs(&self, _: &Path, _: &str, _: u64) -> Result<()> {
            Err(Error::Git("lints never fetch pull request refs".to_owned()))
        }

        fn merge_base(&self, _: &Path, base: &str, head: &str) -> Result<String> {
            self.merge_base_asked.borrow_mut().push((base.to_owned(), head.to_owned()));
            Ok("base-sha".to_owned())
        }

        fn changed_paths(&self, _: &Path, _: &str, _: &str) -> Result<Vec<PathBuf>> {
            Err(Error::Git("lints never list changed paths".to_owned()))
        }

        fn commit_messages(&self, _: &Path, _: &str, _: &str) -> Result<Vec<CommitMessage>> {
            Err(Error::Git("lints never read commit messages".to_owned()))
        }

        fn diff(&self, _: &Path, _: &str, _: &str) -> Result<ChangeDiff> {
            Err(Error::Git("lints diff against the working tree".to_owned()))
        }

        fn working_tree_diff(&self, _: &Path, base: &str) -> Result<ChangeDiff> {
            self.diffed_from.borrow_mut().push(base.to_owned());
            Ok(ChangeDiff { authored: self.diff.to_owned(), generated: Vec::new() })
        }

        fn snapshot_working_tree(&self, _: &Path) -> Result<String> {
            Err(Error::Git("lints read the working tree through its diff".to_owned()))
        }
    }

    /// Names a lint, the model's top choice for it, and the probability of each choice.
    type Answer<'a> = (&'a str, &'a str, &'a [(&'a str, f64)]);

    /// Answers every request with fixed probabilities per lint, or fails when it has none, sharing one request record
    /// across clones.
    #[derive(Clone)]
    struct FakeModel {
        name: &'static str,
        answers: Option<BTreeMap<String, ClassifierAnswer>>,
        requests: Rc<RefCell<Vec<ClassificationRequest>>>,
    }

    impl FakeModel {
        fn answering(answers: &[Answer<'_>]) -> Self {
            let answers = answers
                .iter()
                .map(|(lint, choice, probabilities)| {
                    let probabilities = probabilities.iter().map(|(key, p)| ((*key).to_owned(), *p)).collect();
                    ((*lint).to_owned(), ClassifierAnswer { choice: (*choice).to_owned(), probabilities })
                })
                .collect();
            Self { name: "fake-model", answers: Some(answers), requests: Rc::default() }
        }

        fn failing() -> Self {
            Self { name: "fake-model", answers: None, requests: Rc::default() }
        }

        fn named(self, name: &'static str) -> Self {
            Self { name, ..self }
        }
    }

    impl ClassifierBackend for FakeModel {
        fn label(&self) -> &str {
            "fake"
        }

        fn evaluate(&self, request: &ClassificationRequest) -> Result<ClassificationResponse> {
            self.requests.borrow_mut().push(request.clone());
            let answers = self.answers.clone().ok_or_else(|| Error::Classifier("model unreachable".to_owned()))?;
            Ok(ClassificationResponse { model: self.name.to_owned(), usage: ClassifierUsage::default(), answers })
        }
    }

    fn manifest(toml: &str) -> ProjectConfig {
        ProjectConfig::parse(toml).expect("manifest")
    }

    fn serving(model: &FakeModel) -> impl Fn(&ProjectConfig) -> Result<Option<Box<dyn ClassifierBackend>>> + '_ {
        move |_| Ok(Some(Box::new(model.clone())))
    }

    fn no_fallback(_: &ProjectConfig) -> Result<Option<Box<dyn ClassifierBackend>>> {
        Ok(None)
    }

    fn unbuildable(_: &ProjectConfig) -> Result<Option<Box<dyn ClassifierBackend>>> {
        Err(Error::Config("TYPESAFE_API_KEY must be set".to_owned()))
    }

    fn lint_from(model: &FakeModel, repo: &Repo, git: &FakeGit, toml: &str, base: Option<&str>) -> Result<LintOutcome> {
        run_lints(&LintDeps { git, connect: &serving(model), fallback: &no_fallback }, &manifest(toml), &repo.0, base)
    }

    /// Lints the default diff with `connect` building the project's model and `fallback` the model behind it.
    fn lint_falling_back(connect: &ModelConnector<'_>, fallback: &ModelConnector<'_>) -> Result<LintOutcome> {
        let repo = Repo::with_lints(&[("comments", COMMENTS)]);
        let git = FakeGit::serving(DIFF);
        run_lints(&LintDeps { git: &git, connect, fallback }, &manifest(""), &repo.0, None)
    }

    fn lint_with(model: &FakeModel, repo: &Repo, git: &FakeGit, toml: &str) -> Result<LintOutcome> {
        lint_from(model, repo, git, toml, None)
    }

    fn clean_at(probability: f64) -> FakeModel {
        FakeModel::answering(&[("comments", "clean", &[("clean", probability), ("restates", 1.0 - probability)])])
    }

    /// Runs the lints with a connector that records whether it was called and has no model to give.
    fn lint_without_model(repo: &Repo, git: &FakeGit, toml: &str) -> (Result<LintOutcome>, bool) {
        let connected = Cell::new(false);
        let connect = |_: &ProjectConfig| -> Result<Option<Box<dyn ClassifierBackend>>> {
            connected.set(true);
            Ok(None)
        };
        let outcome =
            run_lints(&LintDeps { git, connect: &connect, fallback: &no_fallback }, &manifest(toml), &repo.0, None);
        (outcome, connected.get())
    }

    #[test]
    fn repository_without_lints_passes_without_reading_git_or_connecting_a_model() {
        let repo = Repo::with_lints(&[]);
        let git = FakeGit::serving(DIFF);

        let (outcome, connected) = lint_without_model(&repo, &git, "");

        let outcome = outcome.expect("no lints is not an error");
        assert!(outcome.passed());
        assert_eq!(
            outcome.lines(),
            ["[PASS] lints                no lint in .agents/lints/, so there is nothing to judge"]
        );
        assert!(!connected);
        assert!(git.merge_base_asked.borrow().is_empty());
    }

    #[test]
    fn empty_diff_passes_without_connecting_a_model() {
        let repo = Repo::with_lints(&[("comments", COMMENTS)]);

        let (outcome, connected) = lint_without_model(&repo, &FakeGit::serving(""), "default_branch = \"trunk\"");

        let outcome = outcome.expect("empty diff is not an error");
        assert!(outcome.passed());
        assert_eq!(
            outcome.lines(),
            ["[PASS] lints                no changes since the merge base with trunk, so there is nothing to judge"]
        );
        assert!(!connected);
    }

    #[test]
    fn diff_runs_from_the_merge_base_of_the_default_branch_and_head_to_the_working_tree() {
        let repo = Repo::with_lints(&[("comments", COMMENTS)]);
        let git = FakeGit::serving(DIFF);

        lint_with(&clean_at(0.9), &repo, &git, "default_branch = \"trunk\"").expect("lint run");

        assert_eq!(*git.merge_base_asked.borrow(), [("trunk".to_owned(), "HEAD".to_owned())]);
        assert_eq!(*git.diffed_from.borrow(), ["base-sha"]);
    }

    #[test]
    fn base_flag_beats_the_default_branch() {
        let repo = Repo::with_lints(&[("comments", COMMENTS)]);
        let git = FakeGit::serving(DIFF);

        lint_from(&clean_at(0.9), &repo, &git, "", Some("origin/main")).expect("lint run");

        assert_eq!(*git.merge_base_asked.borrow(), [("origin/main".to_owned(), "HEAD".to_owned())]);
    }

    #[test]
    fn model_sees_only_the_diff_and_each_lint_as_a_choice_question() {
        let repo = Repo::with_lints(&[("comments", COMMENTS)]);
        let model = clean_at(0.9);

        lint_with(&model, &repo, &FakeGit::serving(DIFF), "").expect("lint run");

        let requests = model.requests.borrow();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].state, serde_json::json!({ "diff": DIFF }));
        assert_eq!(requests[0].questions["comments"].kind, "choice");
        assert_eq!(requests[0].questions["comments"].instructions, "Does a comment restate the code?");
    }

    #[test]
    fn lint_whose_merges_on_probability_meets_the_floor_exactly_passes() {
        let repo = Repo::with_lints(&[("comments", COMMENTS)]);

        let outcome = lint_with(&clean_at(0.8), &repo, &FakeGit::serving(DIFF), "").expect("lint run");

        assert!(outcome.passed());
        assert_eq!(
            outcome.lines(),
            ["[PASS] comments             clean; passing choices 0.80", "1 of 1 lints pass, judged by fake-model"]
        );
    }

    #[test]
    fn lint_just_under_the_floor_fails_naming_the_floor() {
        let repo = Repo::with_lints(&[("comments", COMMENTS)]);

        let outcome = lint_with(&clean_at(0.79), &repo, &FakeGit::serving(DIFF), "").expect("lint run");

        assert!(!outcome.passed());
        assert_eq!(
            outcome.lines(),
            [
                "[FAIL] comments             clean; passing choices 0.79, needs 0.80",
                "0 of 1 lints pass, judged by fake-model"
            ]
        );
    }

    #[test]
    fn lint_floor_comes_from_the_lint_table_not_review() {
        let repo = Repo::with_lints(&[("comments", COMMENTS)]);
        let manifest = "[review]\nthresholds = [{ at_least = 0.5, result = \"pass\" }, { at_least = 0, result = \"hold\" }]\n[lint]\nthresholds = [{ at_least = 0.9, result = \"pass\" }, { at_least = 0, result = \"fail\" }]\n";

        let outcome = lint_with(&clean_at(0.85), &repo, &FakeGit::serving(DIFF), manifest).expect("lint run");

        assert!(!outcome.passed());
        assert_eq!(outcome.lines()[0], "[FAIL] comments             clean; passing choices 0.85, needs 0.90");
    }

    #[test]
    fn one_failing_lint_among_several_fails_the_run() {
        let repo = Repo::with_lints(&[("comments", COMMENTS), ("names", NAMES)]);
        let model = FakeModel::answering(&[
            ("comments", "restates", &[("clean", 0.1), ("restates", 0.9)]),
            ("names", "clear", &[("clear", 0.95), ("vague", 0.05)]),
        ]);

        let outcome = lint_with(&model, &repo, &FakeGit::serving(DIFF), "").expect("lint run");

        assert!(!outcome.passed());
        assert_eq!(
            outcome.lines(),
            [
                "[FAIL] comments             restates; passing choices 0.10, needs 0.80",
                "[PASS] names                clear; passing choices 0.95",
                "1 of 2 lints pass, judged by fake-model",
            ]
        );
    }

    #[test]
    fn model_failure_is_an_error_rather_than_a_failing_lint() {
        let repo = Repo::with_lints(&[("comments", COMMENTS)]);

        let result = lint_with(&FakeModel::failing(), &repo, &FakeGit::serving(DIFF), "");

        let Err(Error::Classifier(message)) = result else { panic!("expected a classifier error, got {result:?}") };
        assert!(message.contains("model unreachable"), "{message}");
    }

    #[test]
    fn project_without_a_decision_model_cannot_run_its_lints() {
        let repo = Repo::with_lints(&[("comments", COMMENTS)]);

        let (result, _) = lint_without_model(&repo, &FakeGit::serving(DIFF), "");

        let Err(Error::Config(message)) = result else { panic!("expected a config error, got {result:?}") };
        assert!(message.contains("backend is `none`"), "{message}");
    }

    #[test]
    fn unbuildable_model_falls_back_naming_the_fallback_model_and_why() {
        let local = clean_at(0.9).named("chorus:clef");

        let outcome = lint_falling_back(&unbuildable, &serving(&local)).expect("fallback judges");

        assert!(outcome.passed());
        assert_eq!(
            outcome.lines(),
            [
                "[PASS] comments             clean; passing choices 0.90",
                "1 of 1 lints pass, judged by chorus:clef as the [lint] fallback, because the lints' decision model \
                 failed: Configuration error: TYPESAFE_API_KEY must be set",
            ]
        );
    }

    #[test]
    fn model_failing_mid_call_falls_back_after_asking_it_once() {
        let primary = FakeModel::failing();
        let local = clean_at(0.3).named("chorus:clef");

        let outcome = lint_falling_back(&serving(&primary), &serving(&local)).expect("fallback judges");

        assert!(!outcome.passed());
        assert_eq!(
            outcome.lines()[1],
            "0 of 1 lints pass, judged by chorus:clef as the [lint] fallback, because the lints' decision model \
             failed: Classifier error: model unreachable"
        );
        assert_eq!(primary.requests.borrow().len(), 1);
        assert_eq!(local.requests.borrow().len(), 1);
    }

    /// Fallback connector that records whether it ran and has a model to give.
    fn recorded_fallback<'a>(
        consulted: &'a Cell<bool>,
        model: &'a FakeModel,
    ) -> impl Fn(&ProjectConfig) -> Result<Option<Box<dyn ClassifierBackend>>> + 'a {
        move |_| {
            consulted.set(true);
            Ok(Some(Box::new(model.clone())))
        }
    }

    #[test]
    fn failing_lint_is_final_and_never_reaches_the_fallback() {
        let consulted = Cell::new(false);
        let local = clean_at(0.9).named("chorus:clef");

        let outcome = lint_falling_back(&serving(&clean_at(0.3)), &recorded_fallback(&consulted, &local))
            .expect("primary judges");

        assert!(!outcome.passed());
        assert_eq!(outcome.lines()[1], "0 of 1 lints pass, judged by fake-model");
        assert!(!consulted.get());
    }

    #[test]
    fn project_without_a_decision_model_never_reaches_the_fallback() {
        let consulted = Cell::new(false);
        let local = clean_at(0.9);
        let no_model = |_: &ProjectConfig| -> Result<Option<Box<dyn ClassifierBackend>>> { Ok(None) };

        let result = lint_falling_back(&no_model, &recorded_fallback(&consulted, &local));

        let Err(Error::Config(message)) = result else { panic!("expected a config error, got {result:?}") };
        assert!(message.contains("backend is `none`"), "{message}");
        assert!(!consulted.get());
    }

    #[test]
    fn model_failure_without_a_fallback_keeps_its_own_error() {
        let result = lint_falling_back(&unbuildable, &no_fallback);

        let Err(Error::Config(message)) = result else { panic!("expected the model's config error, got {result:?}") };
        assert_eq!(message, "TYPESAFE_API_KEY must be set");
    }

    #[test]
    fn fallback_that_fails_its_call_reports_both_failures() {
        let local = FakeModel::failing();

        let result = lint_falling_back(&unbuildable, &serving(&local));

        let Err(Error::Classifier(message)) = result else { panic!("expected a classifier error, got {result:?}") };
        assert_eq!(
            message,
            "the lints' decision model failed (Configuration error: TYPESAFE_API_KEY must be set), and so did the \
             [lint] fallback (Classifier error: model unreachable)"
        );
    }

    #[test]
    fn fallback_that_cannot_be_built_reports_both_failures() {
        let result = lint_falling_back(&unbuildable, &unbuildable);

        let Err(Error::Classifier(message)) = result else { panic!("expected a classifier error, got {result:?}") };
        assert!(message.ends_with("[lint] fallback (Configuration error: TYPESAFE_API_KEY must be set)"), "{message}");
    }

    fn advise(model: &FakeModel, repo: &Repo) -> HookVerdict {
        let git = FakeGit::serving(DIFF);
        let deps = LintDeps { git: &git, connect: &serving(model), fallback: &no_fallback };
        advise_on_lints(&deps, &manifest(""), &repo.0, "origin/main")
    }

    #[test]
    fn passing_lints_allow_the_pull_request_showing_their_lines() {
        let repo = Repo::with_lints(&[("comments", COMMENTS)]);

        assert_eq!(
            advise(&clean_at(0.9), &repo),
            HookVerdict::AllowWithNotice(
                "Lints passed. Lints are advisory here and do not block the pull request. A failing lint fails the \
                 `Lints` status in CI, and an agent repairs it. `egregore lint --base origin/main` judges them again.\n\
                 [PASS] comments             clean; passing choices 0.90\n\
                 1 of 1 lints pass, judged by fake-model"
                    .to_owned()
            )
        );
    }

    #[test]
    fn failing_lint_allows_the_pull_request_with_an_advisory_naming_the_lint() {
        let repo = Repo::with_lints(&[("comments", COMMENTS)]);

        assert_eq!(
            advise(&clean_at(0.3), &repo),
            HookVerdict::AllowWithNotice(
                "Lints failed. Lints are advisory here and do not block the pull request. A failing lint fails the \
                 `Lints` status in CI, and an agent repairs it. `egregore lint --base origin/main` judges them again.\n\
                 [FAIL] comments             clean; passing choices 0.30, needs 0.80\n\
                 0 of 1 lints pass, judged by fake-model"
                    .to_owned()
            )
        );
    }

    #[test]
    fn lints_that_cannot_run_allow_the_pull_request_saying_why() {
        let repo = Repo::with_lints(&[("comments", COMMENTS)]);

        assert_eq!(
            advise(&FakeModel::failing(), &repo),
            HookVerdict::AllowWithNotice(
                "Lints could not run: Classifier error: model unreachable\n\
                 The lints run in the `Lints` job, so the pull request need not wait for a local result."
                    .to_owned()
            )
        );
    }

    #[test]
    fn lint_that_only_warns_or_holds_passes_locally_showing_its_result() {
        // Setup
        let repo = Repo::with_lints(&[("comments", COMMENTS), ("names", NAMES)]);
        let manifest = "[lint]\nthresholds = [{ at_least = 0.8, result = \"pass\" }, { at_least = 0.5, result = \"warn\" }, \
                        { at_least = 0, result = \"hold\" }]\n";
        let model = FakeModel::answering(&[
            ("comments", "clean", &[("clean", 0.6), ("restates", 0.4)]),
            ("names", "vague", &[("clear", 0.1), ("vague", 0.9)]),
        ]);

        // Execute
        let outcome = lint_with(&model, &repo, &FakeGit::serving(DIFF), manifest).expect("lint run");

        // Assert
        assert!(outcome.passed());
        assert_eq!(
            outcome.lines(),
            [
                "[WARN] comments             clean; passing choices 0.60, needs 0.80",
                "[HOLD] names                vague; passing choices 0.10, needs 0.80",
                "0 of 2 lints pass, judged by fake-model",
            ]
        );
    }

    #[test]
    fn lint_is_asked_only_about_the_files_neither_the_exclusions_nor_the_lint_leave_out() {
        // Setup
        let scoped = format!("{COMMENTS}files: [\"src/\"]\n");
        let repo = Repo::with_lints(&[("comments", &scoped)]);
        let git = FakeGit::serving(
            "diff --git a/src/lib.rs b/src/lib.rs\n+++ b/src/lib.rs\n+x\n\
             diff --git a/src/fixtures/a.rs b/src/fixtures/a.rs\n+++ b/src/fixtures/a.rs\n+y\n\
             diff --git a/build.rs b/build.rs\n+++ b/build.rs\n+z\n",
        );
        let model = clean_at(0.9);

        // Execute
        lint_with(&model, &repo, &git, "[lint]\nexclude = [\"src/fixtures/\"]\n").expect("lint run");

        // Assert
        assert_eq!(
            model.requests.borrow()[0].state,
            serde_json::json!({ "diff": "diff --git a/src/lib.rs b/src/lib.rs\n+++ b/src/lib.rs\n+x\n" })
        );
    }

    #[test]
    fn change_no_lint_judges_passes_without_connecting_a_model() {
        // Setup
        let repo = Repo::with_lints(&[("comments", COMMENTS)]);

        // Execute
        let (outcome, connected) = lint_without_model(&repo, &FakeGit::serving(DIFF), "[lint]\nexclude = [\"src/\"]\n");

        // Assert
        assert_eq!(
            outcome.expect("nothing to judge").lines(),
            ["[PASS] lints                no lint judges a changed file, so there is nothing to judge"]
        );
        assert!(!connected);
    }

    #[test]
    fn project_whose_lints_run_only_in_ci_asks_no_model_before_the_pull_request() {
        // Setup
        let repo = Repo::with_lints(&[("comments", COMMENTS)]);
        let git = FakeGit::serving(DIFF);
        let model = clean_at(0.3);
        let deps = LintDeps { git: &git, connect: &serving(&model), fallback: &no_fallback };

        // Execute
        let verdict = advise_on_lints(&deps, &manifest("[lint]\nrun = \"ci\"\n"), &repo.0, "origin/main");

        // Assert
        assert_eq!(verdict, HookVerdict::Allow);
        assert!(model.requests.borrow().is_empty());
    }

    #[test]
    fn nothing_to_judge_allows_without_a_notice() {
        let repo = Repo::with_lints(&[]);

        assert_eq!(advise(&FakeModel::failing(), &repo), HookVerdict::Allow);
    }
}
