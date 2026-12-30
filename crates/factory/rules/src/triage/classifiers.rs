//! YAML classifier loading, validation, and probability scoring for issue triage, review triage, and lints.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::{IssueResult, IssueThresholds, LintThresholds, ReviewResult, ReviewThresholds};
use crate::error::{Error, Result};
use crate::guardrails::covers;
use crate::ports::{ClassifierAnswer, ClassifierQuestion};

/// Directory, relative to the repository root, holding the decision-model lints that `egregore lint` runs.
pub const LINTS_DIR: &str = ".agents/lints";

/// Issue readiness classifier loaded from `.agents/classifiers/issues/*.yml`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct IssueClassifier {
    pub instructions: String,
    pub criteria: BTreeMap<String, String>,
    pub starts_on: Vec<String>,
    /// Replaces the project's `[triage] thresholds` for this classifier alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thresholds: Option<IssueThresholds>,
}

/// What a decision model is asked about a change: the rubric of a review rule in `.agents/classifiers/review/*.yml` and
/// of a lint in `.agents/lints/*.yml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ReviewClassifier {
    pub instructions: String,
    pub criteria: BTreeMap<String, String>,
    pub merges_on: Vec<String>,
}

/// Pull request review rule loaded from `.agents/classifiers/review/*.yml`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ReviewRule {
    #[serde(flatten)]
    pub rubric: ReviewClassifier,
    /// Replaces the project's `[review] thresholds` for this rule alone.
    #[serde(default)]
    pub thresholds: Option<ReviewThresholds>,
}

/// Decision-model lint loaded from `.agents/lints/*.yml`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Lint {
    #[serde(flatten)]
    pub rubric: ReviewClassifier,
    /// Whether the lint runs at all.
    #[serde(default = "lint_enabled")]
    enabled: bool,
    /// Path patterns, in `.agents/guardrails` syntax, of the files the lint judges. Empty means every file.
    #[serde(default)]
    pub files: Vec<String>,
    /// Replaces the project's `[lint] thresholds` for this lint alone.
    #[serde(default)]
    pub thresholds: Option<LintThresholds>,
}

impl Lint {
    /// Returns whether the lint judges the file at `path`.
    #[must_use]
    pub fn judges(&self, path: &Path) -> bool {
        self.files.is_empty() || self.files.iter().any(|pattern| covers(pattern, path))
    }
}

const fn lint_enabled() -> bool {
    true
}

/// Highest-probability answer outside the passing set, surfaced when a classifier does not pass.
#[derive(Debug, Clone, PartialEq)]
pub struct ClassifierDoubt {
    pub choice: String,
    pub probability: f64,
    pub criteria: String,
}

/// Scored outcome for a single review classifier.
#[derive(Debug, Clone, PartialEq)]
pub struct ClassifierScore {
    pub name: String,
    pub question: String,
    pub choice: String,
    pub merging_probability: f64,
    pub merges_on: Vec<String>,
    pub probabilities: BTreeMap<String, f64>,
    pub doubt: Option<ClassifierDoubt>,
    /// Lowest merging probability that passes, or `None` when no threshold passes.
    pub passes_at: Option<f64>,
    pub result: ReviewResult,
}

/// Loads and validates all issue classifiers under `<repo_path>/.agents/classifiers/issues/*.yml`.
///
/// # Errors
///
/// Returns [`Error::Classifier`] if the directory is missing, empty, or contains invalid YAML/keys.
pub fn load_issue_classifiers(repo_path: &Path) -> Result<BTreeMap<String, IssueClassifier>> {
    let dir = repo_path.join(".agents").join("classifiers").join("issues");
    load_classifiers_from_dir(&dir, |name, raw| {
        let parsed: IssueClassifier = serde_yaml_ng::from_str(raw)
            .map_err(|err| Error::Classifier(format!("invalid issue classifier `{name}`: {err}")))?;
        validate_classifier(name, &parsed.instructions, &parsed.criteria, &parsed.starts_on, "starts_on")?;
        Ok(parsed)
    })
}

/// Loads and validates all review classifiers under `<repo_path>/.agents/classifiers/review/*.yml`.
///
/// # Errors
///
/// Returns [`Error::Classifier`] if the directory is missing, empty, or contains invalid YAML/keys.
pub fn load_review_classifiers(repo_path: &Path) -> Result<BTreeMap<String, ReviewRule>> {
    let dir = repo_path.join(".agents").join("classifiers").join("review");
    load_classifiers_from_dir(&dir, |name, raw| {
        let rule: ReviewRule = serde_yaml_ng::from_str(raw)
            .map_err(|err| Error::Classifier(format!("invalid review classifier `{name}`: {err}")))?;
        let ReviewClassifier { instructions, criteria, merges_on } = &rule.rubric;
        validate_classifier(name, instructions, criteria, merges_on, "merges_on")?;
        Ok(rule)
    })
}

/// Loads and validates the lints under `<repo_path>/.agents/lints/*.yml` and returns the enabled ones. A repository
/// without the directory has none.
///
/// # Errors
///
/// Returns [`Error::Classifier`] if the directory exists but is empty or holds invalid YAML/keys.
pub fn load_lints(repo_path: &Path) -> Result<BTreeMap<String, Lint>> {
    let dir = repo_path.join(LINTS_DIR);
    if !dir.is_dir() {
        return Ok(BTreeMap::new());
    }
    let mut lints = load_classifiers_from_dir(&dir, |name, raw| {
        let lint: Lint =
            serde_yaml_ng::from_str(raw).map_err(|err| Error::Classifier(format!("invalid lint `{name}`: {err}")))?;
        let ReviewClassifier { instructions, criteria, merges_on } = &lint.rubric;
        validate_classifier(name, instructions, criteria, merges_on, "merges_on")?;
        Ok(lint)
    })?;
    lints.retain(|_, lint| lint.enabled);
    Ok(lints)
}

/// Builds the choice questions a decision model answers for each issue classifier.
#[must_use]
pub fn issue_choice_questions(classifiers: &BTreeMap<String, IssueClassifier>) -> BTreeMap<String, ClassifierQuestion> {
    build_choice_questions(classifiers.iter().map(|(name, c)| (name, &c.instructions, &c.criteria)))
}

/// Builds the choice questions a decision model answers for each review classifier.
#[must_use]
pub fn choice_questions<'a>(
    classifiers: impl IntoIterator<Item = (&'a String, &'a ReviewClassifier)>,
) -> BTreeMap<String, ClassifierQuestion> {
    build_choice_questions(classifiers.into_iter().map(|(name, c)| (name, &c.instructions, &c.criteria)))
}

fn build_choice_questions<'a>(
    items: impl IntoIterator<Item = (&'a String, &'a String, &'a BTreeMap<String, String>)>,
) -> BTreeMap<String, ClassifierQuestion> {
    items
        .into_iter()
        .map(|(name, instructions, criteria)| {
            let question =
                ClassifierQuestion { kind: "choice", instructions: instructions.clone(), criteria: criteria.clone() };
            (name.clone(), question)
        })
        .collect()
}

/// One issue classifier that does not start an issue by itself, and the line saying why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueRefusal {
    pub classifier: String,
    pub reason: String,
    pub result: IssueResult,
}

/// Judges each classifier's answer against its own thresholds, or else `defaults`, and returns one refusal per
/// classifier that does not pass.
#[must_use]
pub fn score_issue_answers(
    classifiers: &BTreeMap<String, IssueClassifier>,
    answers: &BTreeMap<String, ClassifierAnswer>,
    defaults: &IssueThresholds,
    backend_label: &str,
) -> Vec<IssueRefusal> {
    let mut refusals = Vec::new();

    for (name, classifier) in classifiers {
        let thresholds = classifier.thresholds.as_ref().unwrap_or(defaults);
        let probabilities = answers.get(name).map(|answer| &answer.probabilities);
        let starting = sum_selected_probabilities(probabilities, &classifier.starts_on);
        let result = thresholds.judge(starting);
        if result == IssueResult::Pass {
            continue;
        }

        let doubt = highest_non_passing_doubt(probabilities, &classifier.starts_on, &classifier.criteria);
        let starting_rounded = round_two_decimals(starting);
        // Say no floor where the confidence is not under one, since a list may pass a lower confidence than it refuses.
        let floor = match thresholds.passes_at() {
            Some(passes_at) if starting < passes_at => {
                format!(", under the {:.2} floor", round_two_decimals(passes_at))
            }
            Some(_) | None => String::new(),
        };

        let mut line =
            format!("{name}: {backend_label} put {starting_rounded:.2} on the answers that start the issue{floor}.");
        if let Some(doubt) = doubt {
            let doubt_rounded = round_two_decimals(doubt.probability);
            line.push_str(&format!(" It put {doubt_rounded:.2} on {}: {}", doubt.choice, doubt.criteria));
        }
        refusals.push(IssueRefusal { classifier: name.clone(), reason: line, result });
    }

    refusals
}

impl ClassifierScore {
    /// Returns the merging probability that the rule passes at, when the score is under it.
    #[must_use]
    pub fn unmet_floor(&self) -> Option<f64> {
        self.passes_at.filter(|passes_at| self.merging_probability < *passes_at)
    }
}

/// Returns the strictest result among `refusals`, or `Pass` when no classifier refused.
#[must_use]
pub fn strictest_issue_result(refusals: &[IssueRefusal]) -> IssueResult {
    refusals.iter().map(|refusal| refusal.result).max().unwrap_or(IssueResult::Pass)
}

/// Returns the strictest result among `scores`, or `Pass` when there are none.
#[must_use]
pub fn strictest_review_result(scores: &[ClassifierScore]) -> ReviewResult {
    scores.iter().map(|score| score.result).max().unwrap_or(ReviewResult::Pass)
}

/// Judges each rule's answer against its own thresholds, or else `defaults`.
#[must_use]
pub fn score_review_answers(
    rules: &BTreeMap<String, ReviewRule>,
    answers: &BTreeMap<String, ClassifierAnswer>,
    defaults: &ReviewThresholds,
) -> Vec<ClassifierScore> {
    rules
        .iter()
        .map(|(name, ReviewRule { rubric: classifier, thresholds })| {
            let thresholds = thresholds.as_ref().unwrap_or(defaults);
            let answer = answers.get(name);
            let probabilities = answer.map(|entry| entry.probabilities.clone()).unwrap_or_default();
            let merging_probability = sum_selected_probabilities(Some(&probabilities), &classifier.merges_on);
            let choice = answer.map(|entry| entry.choice.clone()).unwrap_or_else(|| "none".to_owned());
            let doubt = highest_non_passing_doubt(Some(&probabilities), &classifier.merges_on, &classifier.criteria);
            ClassifierScore {
                name: name.clone(),
                question: extract_question(&classifier.instructions, name),
                choice,
                merging_probability,
                merges_on: classifier.merges_on.clone(),
                probabilities,
                doubt,
                passes_at: thresholds.passes_at(),
                result: thresholds.judge(merging_probability),
            }
        })
        .collect()
}

fn load_classifiers_from_dir<T>(dir: &Path, parse: impl Fn(&str, &str) -> Result<T>) -> Result<BTreeMap<String, T>> {
    let entries = fs::read_dir(dir)
        .map_err(|err| Error::Classifier(format!("failed to read classifier directory {}: {err}", dir.display())))?;

    let mut result = BTreeMap::new();
    for entry in entries {
        let entry =
            entry.map_err(|err| Error::Classifier(format!("failed to read entry in {}: {err}", dir.display())))?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("yml") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let raw = fs::read_to_string(&path)
            .map_err(|err| Error::Classifier(format!("failed to read classifier {}: {err}", path.display())))?;
        refuse_min_probability(&path, &raw)?;
        result.insert(stem.to_owned(), parse(stem, &raw)?);
    }

    if result.is_empty() {
        return Err(Error::Classifier(format!("no .yml classifiers found in {}", dir.display())));
    }

    Ok(result)
}

/// Refuses a rule file that still sets `min_probability`, which a parse would otherwise ignore in favour of the
/// project's thresholds.
fn refuse_min_probability(path: &Path, raw: &str) -> Result<()> {
    // Leave a file that is not a YAML mapping to the typed parse, whose error says what is wrong with it.
    let parsed = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(raw).ok();
    if parsed.is_none_or(|rule| rule.get("min_probability").is_none()) {
        return Ok(());
    }
    Err(Error::Classifier(format!(
        "{} sets min_probability, which egregore no longer reads: write `thresholds` instead, such as \
         [{{at_least: 0.8, result: pass}}, {{at_least: 0, result: fail}}]",
        path.display()
    )))
}

fn validate_classifier(
    name: &str,
    instructions: &str,
    criteria: &BTreeMap<String, String>,
    passing_keys: &[String],
    field_name: &str,
) -> Result<()> {
    if instructions.trim().is_empty() {
        return Err(Error::Classifier(format!("classifier `{name}` has empty instructions")));
    }
    if criteria.is_empty() {
        return Err(Error::Classifier(format!("classifier `{name}` has empty criteria")));
    }
    if passing_keys.is_empty() {
        return Err(Error::Classifier(format!("classifier `{name}` has empty `{field_name}`")));
    }
    for key in passing_keys {
        if !criteria.contains_key(key) {
            return Err(Error::Classifier(format!(
                "classifier `{name}` lists `{key}` in `{field_name}`, which is missing from `criteria`"
            )));
        }
    }
    Ok(())
}

pub(super) fn sum_selected_probabilities(
    probabilities: Option<&BTreeMap<String, f64>>,
    passing_keys: &[String],
) -> f64 {
    let Some(probabilities) = probabilities else {
        return 0.0;
    };
    passing_keys.iter().filter_map(|key| probabilities.get(key)).copied().sum()
}

fn highest_non_passing_doubt(
    probabilities: Option<&BTreeMap<String, f64>>,
    passing_keys: &[String],
    criteria: &BTreeMap<String, String>,
) -> Option<ClassifierDoubt> {
    let probabilities = probabilities?;
    probabilities
        .iter()
        .filter(|(key, _)| !passing_keys.iter().any(|passing| passing == *key))
        .max_by(|(_, a), (_, b)| a.total_cmp(b))
        .map(|(choice, probability)| ClassifierDoubt {
            choice: choice.clone(),
            probability: *probability,
            criteria: criteria.get(choice).cloned().unwrap_or_default(),
        })
}

fn extract_question(instructions: &str, fallback: &str) -> String {
    match instructions.split_once('?') {
        Some((head, _)) => format!("{head}?"),
        None => fallback.to_owned(),
    }
}

fn round_two_decimals(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use proptest::prelude::*;
    use proptest::sample::select;

    use super::{
        IssueClassifier, ReviewClassifier, ReviewRule, choice_questions, issue_choice_questions,
        load_issue_classifiers, load_lints, load_review_classifiers, score_issue_answers, score_review_answers,
        strictest_issue_result, strictest_review_result,
    };
    use crate::config::{
        IssueResult, IssueThresholds, LintResult, ReviewResult, ReviewThresholds, Threshold, ThresholdResult,
        Thresholds,
    };
    use crate::ports::ClassifierAnswer;

    static NEXT_DIR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let nanos = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
            let path = std::env::temp_dir().join(format!(
                "egregore-{prefix}-{nanos}-{}-{}",
                std::process::id(),
                NEXT_DIR.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            if self.0.exists() {
                fs::remove_dir_all(&self.0).expect("cleanup temp dir");
            }
        }
    }

    #[test]
    fn loads_and_validates_classifiers_from_disk() {
        let dir = TempDir::new("classifiers");
        let issues_dir = dir.0.join(".agents/classifiers/issues");
        let review_dir = dir.0.join(".agents/classifiers/review");
        fs::create_dir_all(&issues_dir).expect("mkdir issues");
        fs::create_dir_all(&review_dir).expect("mkdir review");

        fs::write(
            issues_dir.join("scope.yml"),
            "instructions: Is scope bounded?\ncriteria:\n  bounded: Clear.\n  unbounded: Vague.\nstarts_on: [bounded]\n",
        )
        .expect("write issue yml");
        fs::write(
            review_dir.join("diff.yml"),
            "instructions: Does diff match? Extra detail.\ncriteria:\n  trivial: No behavior change.\n  same_intent: Same.\n  different: Diverges.\nmerges_on: [trivial, same_intent]\n",
        )
        .expect("write review yml");

        let issue_map = load_issue_classifiers(&dir.0).expect("issue classifiers load");
        let review_map = load_review_classifiers(&dir.0).expect("review classifiers load");
        assert!(issue_map.contains_key("scope"));
        assert!(review_map.contains_key("diff"));
    }

    #[test]
    fn rejects_classifier_whose_starts_on_key_is_not_in_criteria() {
        let dir = TempDir::new("bad-classifier");
        let issues_dir = dir.0.join(".agents/classifiers/issues");
        fs::create_dir_all(&issues_dir).expect("mkdir issues");
        fs::write(
            issues_dir.join("broken.yml"),
            "instructions: Check?\ncriteria:\n  bounded: Clear.\nstarts_on: [missing_key]\n",
        )
        .expect("write broken yml");

        assert!(load_issue_classifiers(&dir.0).is_err());
    }

    const LINT_YAML: &str = "instructions: Does a comment restate the code?\ncriteria:\n  clean: No.\n  restates: Yes.\nmerges_on: [clean]\n";

    #[test]
    fn repository_without_a_lints_directory_has_no_lints() {
        let dir = TempDir::new("no-lints");

        assert!(load_lints(&dir.0).expect("no lints is not an error").is_empty());
    }

    #[test]
    fn lints_load_by_file_stem_and_validate_like_review_classifiers() {
        let dir = TempDir::new("lints");
        let lints_dir = dir.0.join(".agents/lints");
        fs::create_dir_all(&lints_dir).expect("mkdir lints");
        fs::write(lints_dir.join("comments.yml"), LINT_YAML).expect("write lint");
        fs::write(lints_dir.join("README.md"), "not a lint").expect("write readme");

        let lints = load_lints(&dir.0).expect("lints load");

        assert_eq!(lints.keys().collect::<Vec<_>>(), ["comments"]);
        assert_eq!(lints["comments"].rubric.merges_on, ["clean"]);
    }

    #[test]
    fn a_lint_file_reads_its_files_and_thresholds_and_a_disabled_lint_is_left_out() {
        // Setup
        let dir = TempDir::new("lint-keys");
        let lints_dir = dir.0.join(".agents/lints");
        fs::create_dir_all(&lints_dir).expect("mkdir lints");
        let keys = "files: [\"**/*.rs\"]\nthresholds: [{at_least: 0.5, result: warn}, {at_least: 0, result: hold}]\n";
        fs::write(lints_dir.join("comments.yml"), format!("{LINT_YAML}{keys}")).expect("write lint");
        fs::write(lints_dir.join("names.yml"), format!("{LINT_YAML}enabled: false\n")).expect("write lint");

        // Execute
        let lints = load_lints(&dir.0).expect("lints load");

        // Assert
        assert_eq!(lints.keys().collect::<Vec<_>>(), ["comments"]);
        let comments = &lints["comments"];
        assert!(comments.judges(Path::new("src/lib.rs")));
        assert!(!comments.judges(Path::new("README.md")));
        let thresholds = comments.thresholds.as_ref().expect("own thresholds");
        assert_eq!([0.5, 0.4].map(|c| thresholds.judge(c)), [LintResult::Warn, LintResult::Hold]);
    }

    #[test]
    fn a_lint_with_a_threshold_list_that_stops_above_zero_is_refused() {
        let dir = TempDir::new("bad-thresholds");
        let lints_dir = dir.0.join(".agents/lints");
        fs::create_dir_all(&lints_dir).expect("mkdir lints");
        let bad = format!("{LINT_YAML}thresholds: [{{at_least: 0.5, result: pass}}]\n");
        fs::write(lints_dir.join("comments.yml"), bad).expect("write lint");

        let err = load_lints(&dir.0).expect_err("invalid thresholds");

        assert!(err.to_string().contains("must end at at_least = 0"), "{err}");
    }

    #[test]
    fn invalid_lint_is_an_error_naming_it_as_a_lint() {
        let dir = TempDir::new("bad-lint");
        let lints_dir = dir.0.join(".agents/lints");
        fs::create_dir_all(&lints_dir).expect("mkdir lints");
        fs::write(lints_dir.join("comments.yml"), "instructions: [unclosed").expect("write lint");

        let err = load_lints(&dir.0).expect_err("invalid lint");

        assert!(err.to_string().contains("invalid lint `comments`"), "{err}");
    }

    #[test]
    fn empty_lints_directory_is_an_error() {
        let dir = TempDir::new("empty-lints");
        fs::create_dir_all(dir.0.join(".agents/lints")).expect("mkdir lints");

        assert!(load_lints(&dir.0).is_err());
    }

    #[test]
    fn choice_questions_carry_each_rubric_under_its_name() {
        let lint: ReviewClassifier = serde_yaml_ng::from_str(LINT_YAML).expect("lint yaml");
        let classifiers = BTreeMap::from([("comments".to_owned(), lint)]);

        let questions = choice_questions(&classifiers);

        let question = &questions["comments"];
        assert_eq!(question.kind, "choice");
        assert_eq!(question.instructions, "Does a comment restate the code?");
        assert_eq!(question.criteria["restates"], "Yes.");
    }

    #[test]
    fn issue_choice_questions_carry_each_issue_rubric_under_its_name() {
        let issue = IssueClassifier {
            instructions: "Is scope bounded?".to_owned(),
            criteria: BTreeMap::from([("bounded".to_owned(), "Clear.".to_owned())]),
            starts_on: vec!["bounded".to_owned()],
            thresholds: None,
        };
        let classifiers = BTreeMap::from([("scope".to_owned(), issue)]);

        let questions = issue_choice_questions(&classifiers);

        let question = &questions["scope"];
        assert_eq!(question.kind, "choice");
        assert_eq!(question.instructions, "Is scope bounded?");
        assert_eq!(question.criteria["bounded"], "Clear.");
    }

    #[test]
    fn sums_multiple_merges_on_answers_and_reports_top_doubt_below_floor() {
        let mut review_classifiers = BTreeMap::new();
        review_classifiers.insert(
            "diff".to_owned(),
            ReviewRule {
                rubric: ReviewClassifier {
                    instructions: "How far does `diff` depart? Details follow.".to_owned(),
                    criteria: BTreeMap::from([
                        ("trivial".to_owned(), "No behavior change.".to_owned()),
                        ("same_intent".to_owned(), "Keeps intent.".to_owned()),
                        ("different".to_owned(), "Changes something else.".to_owned()),
                    ]),
                    merges_on: vec!["trivial".to_owned(), "same_intent".to_owned()],
                },
                thresholds: None,
            },
        );

        let split_pass = BTreeMap::from([(
            "diff".to_owned(),
            ClassifierAnswer {
                choice: "same_intent".to_owned(),
                probabilities: BTreeMap::from([
                    ("trivial".to_owned(), 0.35),
                    ("same_intent".to_owned(), 0.45),
                    ("different".to_owned(), 0.20),
                ]),
            },
        )]);

        let scores = score_review_answers(&review_classifiers, &split_pass, &ReviewThresholds::default());
        assert_eq!(scores.len(), 1);
        assert_eq!(scores[0].question, "How far does `diff` depart?");
        assert_eq!(scores[0].result, ReviewResult::Pass);

        let mut issue_classifiers = BTreeMap::new();
        issue_classifiers.insert(
            "scope".to_owned(),
            IssueClassifier {
                instructions: "Is scope bounded?".to_owned(),
                criteria: BTreeMap::from([
                    ("bounded".to_owned(), "Clear bounds.".to_owned()),
                    ("unbounded".to_owned(), "Missing bounds.".to_owned()),
                ]),
                starts_on: vec!["bounded".to_owned()],
                thresholds: None,
            },
        );

        let low_issue = BTreeMap::from([(
            "scope".to_owned(),
            ClassifierAnswer {
                choice: "bounded".to_owned(),
                probabilities: BTreeMap::from([("bounded".to_owned(), 0.72), ("unbounded".to_owned(), 0.28)]),
            },
        )]);
        let refusals = score_issue_answers(&issue_classifiers, &low_issue, &IssueThresholds::default(), "Jev");
        assert_eq!(refusals.len(), 1);
        assert_eq!(refusals[0].classifier, "scope");
        assert!(refusals[0].reason.starts_with("scope: "));
        assert!(refusals[0].reason.contains("0.72"));
        assert!(refusals[0].reason.contains("unbounded"));
        assert!(refusals[0].reason.contains("Missing bounds."));
    }

    fn passing_at<R: ThresholdResult>(at_least: f64) -> Thresholds<R> {
        Thresholds::new(vec![
            Threshold { at_least, result: R::PASS },
            Threshold { at_least: 0.0, result: R::BELOW_PASS },
        ])
        .expect("thresholds")
    }

    /// Returns the answer to a rule whose passing choice is `yes`, with `confidence` on that choice.
    fn answer(confidence: f64) -> ClassifierAnswer {
        ClassifierAnswer {
            choice: "yes".to_owned(),
            probabilities: BTreeMap::from([("yes".to_owned(), confidence), ("no".to_owned(), 1.0 - confidence)]),
        }
    }

    fn criteria() -> BTreeMap<String, String> {
        BTreeMap::from([("yes".to_owned(), "It does.".to_owned()), ("no".to_owned(), "It does not.".to_owned())])
    }

    fn issue_rule(thresholds: Option<IssueThresholds>) -> IssueClassifier {
        IssueClassifier {
            instructions: "Is it settled?".to_owned(),
            criteria: criteria(),
            starts_on: vec!["yes".to_owned()],
            thresholds,
        }
    }

    fn review_rule(thresholds: Option<ReviewThresholds>) -> ReviewRule {
        let rubric = ReviewClassifier {
            instructions: "Is it clean?".to_owned(),
            criteria: criteria(),
            merges_on: vec!["yes".to_owned()],
        };
        ReviewRule { rubric, thresholds }
    }

    #[test]
    fn a_rule_is_judged_by_its_own_thresholds_or_the_projects() {
        // Setup
        let issue_rules = BTreeMap::from([
            ("lenient".to_owned(), issue_rule(Some(passing_at(0.7)))),
            ("strict".to_owned(), issue_rule(None)),
        ]);
        let review_rules = BTreeMap::from([
            ("lenient".to_owned(), review_rule(Some(passing_at(0.7)))),
            ("strict".to_owned(), review_rule(None)),
        ]);
        let answers = BTreeMap::from([("lenient".to_owned(), answer(0.75)), ("strict".to_owned(), answer(0.75))]);

        // Execute
        let refusals = score_issue_answers(&issue_rules, &answers, &IssueThresholds::default(), "Jev");
        let scores = score_review_answers(&review_rules, &answers, &ReviewThresholds::default());

        // Assert
        let refused: Vec<(&str, IssueResult)> = refusals.iter().map(|r| (r.classifier.as_str(), r.result)).collect();
        let scored: Vec<(&str, ReviewResult)> = scores.iter().map(|s| (s.name.as_str(), s.result)).collect();
        assert_eq!(refused, [("strict", IssueResult::Fail)]);
        assert_eq!(scored, [("lenient", ReviewResult::Pass), ("strict", ReviewResult::Hold)]);
    }

    #[test]
    fn a_rule_file_reads_its_thresholds_and_one_with_min_probability_is_refused_by_name() {
        // Setup
        let dir = TempDir::new("rule-thresholds");
        let write = |kind: &str, passing: &str, keys: &str| {
            let rules = dir.0.join(".agents/classifiers").join(kind);
            fs::create_dir_all(&rules).expect("mkdir rules");
            let text =
                format!("instructions: Is it?\ncriteria:\n  yes: It is.\n  no: It is not.\n{passing}: [yes]\n{keys}");
            fs::write(rules.join("scope.yml"), text).expect("write rule");
        };
        let own =
            |low: &str| format!("thresholds: [{{at_least: 0.5, result: pass}}, {{at_least: 0, result: {low}}}]\n");

        // Execute
        write("issues", "starts_on", &own("ask"));
        write("review", "merges_on", &own("fix"));
        let issue = load_issue_classifiers(&dir.0).expect("issue rule loads");
        let review = load_review_classifiers(&dir.0).expect("review rule loads");
        write("issues", "starts_on", "min_probability: 0.7\n");
        write("review", "merges_on", "min_probability: 0.7\n");
        let refused = [
            load_issue_classifiers(&dir.0).expect_err("removed key").to_string(),
            load_review_classifiers(&dir.0).expect_err("removed key").to_string(),
        ];

        // Assert
        let asks = issue["scope"].thresholds.as_ref().expect("own thresholds");
        let fixes = review["scope"].thresholds.as_ref().expect("own thresholds");
        assert_eq!([0.5, 0.4].map(|c| asks.judge(c)), [IssueResult::Pass, IssueResult::Ask]);
        assert_eq!([0.5, 0.4].map(|c| fixes.judge(c)), [ReviewResult::Pass, ReviewResult::Fix]);
        for message in refused {
            assert!(message.contains("min_probability") && message.contains("thresholds"), "{message}");
            assert!(message.contains("scope.yml"), "{message}");
        }
    }

    fn thresholds<R: ThresholdResult + std::fmt::Debug + 'static>(
        results: &'static [R],
    ) -> impl Strategy<Value = Thresholds<R>> {
        (prop::collection::btree_set(1_u32..=100, 0..4), prop::collection::vec(select(results), 4)).prop_map(
            |(above, results)| {
                let at_least = above.into_iter().rev().chain([0]).map(|percent| f64::from(percent) / 100.0);
                let listed = at_least.zip(results).map(|(at_least, result)| Threshold { at_least, result });
                Thresholds::new(listed.collect()).expect("descends to 0")
            },
        )
    }

    /// Generates each rule's own thresholds, which it may lack, and the confidence of its answer.
    fn rules<R: ThresholdResult + std::fmt::Debug + 'static>(
        results: &'static [R],
    ) -> impl Strategy<Value = Vec<(Option<Thresholds<R>>, f64)>> {
        prop::collection::vec((prop::option::of(thresholds(results)), 0.0..=1.0), 1..6)
    }

    const ISSUE_RESULTS: &[IssueResult] = &[IssueResult::Pass, IssueResult::Ask, IssueResult::Fail];
    const REVIEW_RESULTS: &[ReviewResult] = &[ReviewResult::Pass, ReviewResult::Fix, ReviewResult::Hold];

    proptest! {
        #[test]
        fn an_issue_gets_the_strictest_result_of_its_rules_whatever_their_order(
            rules in rules(ISSUE_RESULTS),
            defaults in thresholds(ISSUE_RESULTS),
        ) {
            // Setup
            let own = rules.iter().map(|(own, confidence)| own.as_ref().unwrap_or(&defaults).judge(*confidence));
            let strictest = own.max().expect("at least one rule");
            let verdict = |named: Vec<(String, &(Option<IssueThresholds>, f64))>| {
                let classifiers = named.iter().map(|(name, (own, _))| (name.clone(), issue_rule(own.clone()))).collect();
                let answers = named.iter().map(|(name, (_, confidence))| (name.clone(), answer(*confidence))).collect();
                strictest_issue_result(&score_issue_answers(&classifiers, &answers, &defaults, "Jev"))
            };

            // Execute
            let forward = verdict(rules.iter().enumerate().map(|(at, rule)| (format!("rule-{at}"), rule)).collect());
            let reversed = verdict(rules.iter().rev().enumerate().map(|(at, rule)| (format!("rule-{at}"), rule)).collect());

            // Assert
            prop_assert_eq!(forward, strictest);
            prop_assert_eq!(reversed, strictest);
        }

        #[test]
        fn a_change_gets_the_strictest_result_of_its_rules_whatever_their_order(
            rules in rules(REVIEW_RESULTS),
            defaults in thresholds(REVIEW_RESULTS),
        ) {
            // Setup
            let own = rules.iter().map(|(own, confidence)| own.as_ref().unwrap_or(&defaults).judge(*confidence));
            let strictest = own.max().expect("at least one rule");
            let verdict = |named: Vec<(String, &(Option<ReviewThresholds>, f64))>| {
                let rules = named.iter().map(|(name, (own, _))| (name.clone(), review_rule(own.clone()))).collect();
                let answers = named.iter().map(|(name, (_, confidence))| (name.clone(), answer(*confidence))).collect();
                strictest_review_result(&score_review_answers(&rules, &answers, &defaults))
            };

            // Execute
            let forward = verdict(rules.iter().enumerate().map(|(at, rule)| (format!("rule-{at}"), rule)).collect());
            let reversed = verdict(rules.iter().rev().enumerate().map(|(at, rule)| (format!("rule-{at}"), rule)).collect());

            // Assert
            prop_assert_eq!(forward, strictest);
            prop_assert_eq!(reversed, strictest);
        }
    }
}
