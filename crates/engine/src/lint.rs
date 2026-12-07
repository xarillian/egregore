//! Decision-model lints (`egregore lint`): rubrics in `.agents/lints/` judged against the diff a change makes.

use std::fmt;
use std::path::Path;

use egregore_domain::config::{ProbabilityFloor, ProjectConfig};
use egregore_domain::error::{Error, Result};
use egregore_domain::hooks::HookVerdict;
use egregore_domain::ports::{ClassifierBackend, GitInspector};
use egregore_domain::triage::classifiers::{ClassifierScore, LINTS_DIR, load_lints};
use egregore_domain::triage::summary::ReviewClassifierSummary;

use crate::triage::review::judge;

/// Builds the project's decision model, or returns `None` when its `[classifier].backend` is `none`.
pub type ModelConnector<'a> = dyn Fn(&ProjectConfig) -> Result<Option<Box<dyn ClassifierBackend>>> + 'a;

/// Port dependencies injected into [`run_lints`].
pub struct LintDeps<'a> {
    pub git: &'a dyn GitInspector,
    /// Runs only when there are lints and a diff to judge, so nothing to judge needs no model credentials.
    pub connect: &'a ModelConnector<'a>,
}

impl fmt::Debug for LintDeps<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LintDeps").finish_non_exhaustive()
    }
}

/// What `egregore lint` found.
#[derive(Debug)]
pub enum LintOutcome {
    /// The repository has no `.agents/lints/` directory.
    NoLints,
    /// The working tree matches its merge base with `base`.
    EmptyDiff { base: String },
    /// The decision model judged every lint against the diff.
    Judged { summary: ReviewClassifierSummary, floor: ProbabilityFloor },
}

impl LintOutcome {
    /// Returns whether every lint passed. Nothing to judge counts as a pass.
    #[must_use]
    pub fn passed(&self) -> bool {
        match self {
            Self::NoLints | Self::EmptyDiff { .. } => true,
            Self::Judged { summary, .. } => summary.answers.iter().all(|score| score.allowed),
        }
    }

    /// Renders one doctor-style line per lint, then a tally naming the model.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        match self {
            Self::NoLints => vec![nothing_to_judge(&format!("no {LINTS_DIR}/ directory"))],
            Self::EmptyDiff { base } => vec![nothing_to_judge(&format!("no changes since the merge base with {base}"))],
            Self::Judged { summary, floor } => {
                let passing = summary.answers.iter().filter(|score| score.allowed).count();
                let tally = format!("{passing} of {} lints pass, judged by {}", summary.answers.len(), summary.model);
                summary.answers.iter().map(|score| lint_line(score, *floor)).chain([tally]).collect()
            }
        }
    }
}

/// Judges the diff from the merge base of `base` (the manifest's `default_branch` when `None`) and `HEAD` to the
/// working tree against each lint in `.agents/lints/`.
///
/// # Errors
///
/// Returns an error when a lint is invalid, git fails, the project has no decision model, or the model fails.
pub fn run_lints(
    deps: &LintDeps<'_>,
    config: &ProjectConfig,
    repo_path: &Path,
    base: Option<&str>,
) -> Result<LintOutcome> {
    let Some(lints) = load_lints(repo_path)? else {
        return Ok(LintOutcome::NoLints);
    };
    let base = base.unwrap_or(&config.default_branch);
    let merge_base = deps.git.merge_base(repo_path, base, "HEAD")?;
    let diff = deps.git.working_tree_diff(repo_path, &merge_base)?;
    if diff.is_empty() {
        return Ok(LintOutcome::EmptyDiff { base: base.to_owned() });
    }
    let backend = (deps.connect)(config)?
        .ok_or_else(|| Error::Config("lints need a decision model, but [classifier].backend is `none`".to_owned()))?;
    let floor = config.lint.min_probability;
    let summary = judge(backend.as_ref(), &lints, serde_json::json!({ "diff": diff }), floor)?;
    Ok(LintOutcome::Judged { summary, floor })
}

/// Allows a pull request against `base` only when every lint passes. Lints that cannot run refuse it too, since an
/// agent must not open a pull request its lints never judged.
#[must_use]
pub fn require_passing_lints(deps: &LintDeps<'_>, config: &ProjectConfig, repo_path: &Path, base: &str) -> HookVerdict {
    match run_lints(deps, config, repo_path, Some(base)) {
        Ok(outcome) if outcome.passed() => HookVerdict::Allow,
        Ok(outcome) => HookVerdict::Refuse(format!(
            "Lints failed. Change the code until `egregore lint --base {base}` passes:\n{}",
            outcome.lines().join("\n")
        )),
        Err(err) => HookVerdict::Refuse(format!("Lints could not run, so they block the pull request: {err}")),
    }
}

fn nothing_to_judge(reason: &str) -> String {
    format!("[PASS] {:<20} {reason}, so there is nothing to judge", "lints")
}

fn lint_line(score: &ClassifierScore, floor: ProbabilityFloor) -> String {
    let verdict = format!("{} {:.2}", score.choice, score.merging_probability);
    if score.allowed {
        format!("[PASS] {:<20} {verdict}", score.name)
    } else {
        format!("[FAIL] {:<20} {verdict} (needs {:.2})", score.name, floor.get())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::time::{SystemTime, UNIX_EPOCH};

    use egregore_domain::config::ProjectConfig;
    use egregore_domain::error::{Error, Result};
    use egregore_domain::ports::{
        ClassificationRequest, ClassificationResponse, ClassifierAnswer, ClassifierBackend, ClassifierUsage,
        GitInspector,
    };

    use egregore_domain::hooks::HookVerdict;

    use super::{LintDeps, LintOutcome, require_passing_lints, run_lints};

    const COMMENTS: &str = "instructions: Does a comment restate the code?\ncriteria:\n  clean: No comment restates code.\n  restates: A comment restates code.\nmerges_on: [clean]\n";
    const NAMES: &str =
        "instructions: Do names say what things are?\ncriteria:\n  clear: Yes.\n  vague: No.\nmerges_on: [clear]\n";
    const DIFF: &str = "diff --git a/src/lib.rs b/src/lib.rs\n+// adds one to x\n+x += 1;\n";

    struct Repo(PathBuf);

    impl Repo {
        fn with_lints(lints: &[(&str, &str)]) -> Self {
            let nanos = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
            let path = std::env::temp_dir().join(format!("egregore-lint-{nanos}-{}", lints.len()));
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

        fn diff(&self, _: &Path, _: &str, _: &str) -> Result<String> {
            Err(Error::Git("lints diff against the working tree".to_owned()))
        }

        fn working_tree_diff(&self, _: &Path, base: &str) -> Result<String> {
            self.diffed_from.borrow_mut().push(base.to_owned());
            Ok(self.diff.to_owned())
        }
    }

    /// Names a lint, the model's top choice for it, and the probability of each choice.
    type Answer<'a> = (&'a str, &'a str, &'a [(&'a str, f64)]);

    /// Answers every request with fixed probabilities per lint, or fails when it has none; clones share one record
    /// of the requests they were sent.
    #[derive(Clone)]
    struct FakeModel {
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
            Self { answers: Some(answers), requests: Rc::default() }
        }

        fn failing() -> Self {
            Self { answers: None, requests: Rc::default() }
        }
    }

    impl ClassifierBackend for FakeModel {
        fn label(&self) -> &str {
            "fake"
        }

        fn evaluate(&self, request: &ClassificationRequest) -> Result<ClassificationResponse> {
            self.requests.borrow_mut().push(request.clone());
            let answers = self.answers.clone().ok_or_else(|| Error::Classifier("model unreachable".to_owned()))?;
            Ok(ClassificationResponse { model: "fake-model".to_owned(), usage: ClassifierUsage::default(), answers })
        }
    }

    fn manifest(toml: &str) -> ProjectConfig {
        ProjectConfig::parse(toml).expect("manifest")
    }

    fn lint_from(model: &FakeModel, repo: &Repo, git: &FakeGit, toml: &str, base: Option<&str>) -> Result<LintOutcome> {
        let connect =
            |_: &ProjectConfig| -> Result<Option<Box<dyn ClassifierBackend>>> { Ok(Some(Box::new(model.clone()))) };
        run_lints(&LintDeps { git, connect: &connect }, &manifest(toml), &repo.0, base)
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
        let outcome = run_lints(&LintDeps { git, connect: &connect }, &manifest(toml), &repo.0, None);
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
            ["[PASS] lints                no .agents/lints/ directory, so there is nothing to judge"]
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
            ["[PASS] comments             clean 0.80", "1 of 1 lints pass, judged by fake-model"]
        );
    }

    #[test]
    fn lint_just_under_the_floor_fails_naming_the_floor() {
        let repo = Repo::with_lints(&[("comments", COMMENTS)]);

        let outcome = lint_with(&clean_at(0.79), &repo, &FakeGit::serving(DIFF), "").expect("lint run");

        assert!(!outcome.passed());
        assert_eq!(
            outcome.lines(),
            ["[FAIL] comments             clean 0.79 (needs 0.80)", "0 of 1 lints pass, judged by fake-model"]
        );
    }

    #[test]
    fn lint_floor_comes_from_the_lint_table_not_review() {
        let repo = Repo::with_lints(&[("comments", COMMENTS)]);
        let manifest = "[review]\nmin_probability = 0.5\n[lint]\nmin_probability = 0.9\n";

        let outcome = lint_with(&clean_at(0.85), &repo, &FakeGit::serving(DIFF), manifest).expect("lint run");

        assert!(!outcome.passed());
        assert_eq!(outcome.lines()[0], "[FAIL] comments             clean 0.85 (needs 0.90)");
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
                "[FAIL] comments             restates 0.10 (needs 0.80)",
                "[PASS] names                clear 0.95",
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

    fn gate(model: &FakeModel, repo: &Repo) -> HookVerdict {
        let connect =
            |_: &ProjectConfig| -> Result<Option<Box<dyn ClassifierBackend>>> { Ok(Some(Box::new(model.clone()))) };
        let git = FakeGit::serving(DIFF);
        require_passing_lints(&LintDeps { git: &git, connect: &connect }, &manifest(""), &repo.0, "origin/main")
    }

    #[test]
    fn passing_lints_let_the_pull_request_through() {
        let repo = Repo::with_lints(&[("comments", COMMENTS)]);

        assert_eq!(gate(&clean_at(0.9), &repo), HookVerdict::Allow);
    }

    #[test]
    fn failing_lint_refuses_the_pull_request_naming_the_lint_and_its_probability() {
        let repo = Repo::with_lints(&[("comments", COMMENTS)]);

        let verdict = gate(&clean_at(0.3), &repo);

        assert_eq!(
            verdict,
            HookVerdict::Refuse(
                "Lints failed. Change the code until `egregore lint --base origin/main` passes:\n\
                 [FAIL] comments             clean 0.30 (needs 0.80)\n\
                 0 of 1 lints pass, judged by fake-model"
                    .to_owned()
            )
        );
    }

    #[test]
    fn lints_that_cannot_run_refuse_the_pull_request() {
        let repo = Repo::with_lints(&[("comments", COMMENTS)]);

        let verdict = gate(&FakeModel::failing(), &repo);

        let HookVerdict::Refuse(reason) = verdict else { panic!("expected a refusal, got {verdict:?}") };
        assert!(reason.starts_with("Lints could not run, so they block the pull request: "), "{reason}");
        assert!(reason.contains("model unreachable"), "{reason}");
    }
}
