//! YAML classifier loading, validation, and probability scoring for issue triage, review triage, and lints.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::{LintThresholds, ProbabilityFloor};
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
    /// Replaces the project's `[review].min_probability` for this classifier alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_probability: Option<ProbabilityFloor>,
}

/// Pull request review classifier loaded from `.agents/classifiers/review/*.yml`, and the rubric of a lint in
/// `.agents/lints/*.yml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ReviewClassifier {
    pub instructions: String,
    pub criteria: BTreeMap<String, String>,
    pub merges_on: Vec<String>,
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

/// Highest-probability answer outside the passing set, surfaced when a classifier falls below the floor.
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
    pub allowed: bool,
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
pub fn load_review_classifiers(repo_path: &Path) -> Result<BTreeMap<String, ReviewClassifier>> {
    let dir = repo_path.join(".agents").join("classifiers").join("review");
    load_classifiers_from_dir(&dir, |name, raw| {
        let parsed: ReviewClassifier = serde_yaml_ng::from_str(raw)
            .map_err(|err| Error::Classifier(format!("invalid review classifier `{name}`: {err}")))?;
        validate_classifier(name, &parsed.instructions, &parsed.criteria, &parsed.merges_on, "merges_on")?;
        Ok(parsed)
    })
}

/// Loads and validates the lints under `<repo_path>/.agents/lints/*.yml` and returns the enabled ones, or `None` when
/// the directory is absent.
///
/// # Errors
///
/// Returns [`Error::Classifier`] if the directory exists but is empty or holds invalid YAML/keys.
pub fn load_lints(repo_path: &Path) -> Result<Option<BTreeMap<String, Lint>>> {
    let dir = repo_path.join(LINTS_DIR);
    if !dir.is_dir() {
        return Ok(None);
    }
    let mut lints = load_classifiers_from_dir(&dir, |name, raw| {
        let lint: Lint =
            serde_yaml_ng::from_str(raw).map_err(|err| Error::Classifier(format!("invalid lint `{name}`: {err}")))?;
        let ReviewClassifier { instructions, criteria, merges_on } = &lint.rubric;
        validate_classifier(name, instructions, criteria, merges_on, "merges_on")?;
        Ok(lint)
    })?;
    lints.retain(|_, lint| lint.enabled);
    Ok(Some(lints))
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

/// One issue classifier that refused to start an issue, and the line saying why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueRefusal {
    pub classifier: String,
    pub reason: String,
}

/// Evaluates classifier probabilities for issue triage and returns one refusal per failing check.
#[must_use]
pub fn score_issue_answers(
    classifiers: &BTreeMap<String, IssueClassifier>,
    answers: &BTreeMap<String, ClassifierAnswer>,
    floor: ProbabilityFloor,
    backend_label: &str,
) -> Vec<IssueRefusal> {
    let mut refusals = Vec::new();

    for (name, classifier) in classifiers {
        let floor_value = classifier.min_probability.unwrap_or(floor).get();
        let probabilities = answers.get(name).map(|answer| &answer.probabilities);
        let starting = sum_selected_probabilities(probabilities, &classifier.starts_on);
        if starting >= floor_value {
            continue;
        }

        let doubt = highest_non_passing_doubt(probabilities, &classifier.starts_on, &classifier.criteria);
        let starting_rounded = round_two_decimals(starting);
        let floor_rounded = round_two_decimals(floor_value);

        let mut line = format!(
            "{name}: {backend_label} put {starting_rounded:.2} on the answers that start the issue, under the {floor_rounded:.2} floor."
        );
        if let Some(doubt) = doubt {
            let doubt_rounded = round_two_decimals(doubt.probability);
            line.push_str(&format!(" It put {doubt_rounded:.2} on {}: {}", doubt.choice, doubt.criteria));
        }
        refusals.push(IssueRefusal { classifier: name.clone(), reason: line });
    }

    refusals
}

/// Evaluates classifier probabilities for review triage into structured scores.
#[must_use]
pub fn score_review_answers(
    classifiers: &BTreeMap<String, ReviewClassifier>,
    answers: &BTreeMap<String, ClassifierAnswer>,
    floor: ProbabilityFloor,
) -> Vec<ClassifierScore> {
    let floor_value = floor.get();
    classifiers
        .iter()
        .map(|(name, classifier)| {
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
                allowed: merging_probability >= floor_value,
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
        result.insert(stem.to_owned(), parse(stem, &raw)?);
    }

    if result.is_empty() {
        return Err(Error::Classifier(format!("no .yml classifiers found in {}", dir.display())));
    }

    Ok(result)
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

    use super::{
        IssueClassifier, ReviewClassifier, choice_questions, issue_choice_questions, load_issue_classifiers,
        load_lints, load_review_classifiers, score_issue_answers, score_review_answers,
    };
    use crate::config::{LintResult, ProbabilityFloor};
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

        assert_eq!(load_lints(&dir.0).expect("no lints is not an error"), None);
    }

    #[test]
    fn lints_load_by_file_stem_and_validate_like_review_classifiers() {
        let dir = TempDir::new("lints");
        let lints_dir = dir.0.join(".agents/lints");
        fs::create_dir_all(&lints_dir).expect("mkdir lints");
        fs::write(lints_dir.join("comments.yml"), LINT_YAML).expect("write lint");
        fs::write(lints_dir.join("README.md"), "not a lint").expect("write readme");

        let lints = load_lints(&dir.0).expect("lints load").expect("lints directory exists");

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
        let lints = load_lints(&dir.0).expect("lints load").expect("lints directory exists");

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
            min_probability: None,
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
            ReviewClassifier {
                instructions: "How far does `diff` depart? Details follow.".to_owned(),
                criteria: BTreeMap::from([
                    ("trivial".to_owned(), "No behavior change.".to_owned()),
                    ("same_intent".to_owned(), "Keeps intent.".to_owned()),
                    ("different".to_owned(), "Changes something else.".to_owned()),
                ]),
                merges_on: vec!["trivial".to_owned(), "same_intent".to_owned()],
            },
        );

        let floor = ProbabilityFloor::new(0.8).expect("valid floor");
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

        let scores = score_review_answers(&review_classifiers, &split_pass, floor);
        assert_eq!(scores.len(), 1);
        assert_eq!(scores[0].question, "How far does `diff` depart?");
        assert!(scores[0].allowed);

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
                min_probability: None,
            },
        );

        let low_issue = BTreeMap::from([(
            "scope".to_owned(),
            ClassifierAnswer {
                choice: "bounded".to_owned(),
                probabilities: BTreeMap::from([("bounded".to_owned(), 0.72), ("unbounded".to_owned(), 0.28)]),
            },
        )]);
        let refusals = score_issue_answers(&issue_classifiers, &low_issue, floor, "Jev");
        assert_eq!(refusals.len(), 1);
        assert_eq!(refusals[0].classifier, "scope");
        assert!(refusals[0].reason.starts_with("scope: "));
        assert!(refusals[0].reason.contains("0.72"));
        assert!(refusals[0].reason.contains("unbounded"));
        assert!(refusals[0].reason.contains("Missing bounds."));
    }

    #[test]
    fn issue_classifier_floor_overrides_the_project_floor() {
        let classifier = |min_probability| IssueClassifier {
            instructions: "Is anything open?".to_owned(),
            criteria: BTreeMap::from([
                ("no".to_owned(), "Settled.".to_owned()),
                ("yes".to_owned(), "Open.".to_owned()),
            ]),
            starts_on: vec!["no".to_owned()],
            min_probability,
        };
        let project_floor = ProbabilityFloor::new(0.8).expect("valid floor");
        let answers = BTreeMap::from([(
            "open_questions".to_owned(),
            ClassifierAnswer {
                choice: "no".to_owned(),
                probabilities: BTreeMap::from([("no".to_owned(), 0.75), ("yes".to_owned(), 0.25)]),
            },
        )]);
        let lowered = BTreeMap::from([("open_questions".to_owned(), classifier(ProbabilityFloor::new(0.7).ok()))]);
        let inherited = BTreeMap::from([("open_questions".to_owned(), classifier(None))]);

        assert!(score_issue_answers(&lowered, &answers, project_floor, "Jev").is_empty());
        assert_eq!(score_issue_answers(&inherited, &answers, project_floor, "Jev").len(), 1);
    }
}
