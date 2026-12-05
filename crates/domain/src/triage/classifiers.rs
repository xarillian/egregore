//! YAML classifier loading, validation, and probability scoring for issue and review triage.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::ProbabilityFloor;
use crate::error::{Error, Result};
use crate::ports::ClassifierAnswer;

/// Issue readiness classifier loaded from `.agents/classifiers/issues/*.yml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct IssueClassifier {
    pub instructions: String,
    pub criteria: BTreeMap<String, String>,
    pub starts_on: Vec<String>,
}

/// Pull request review classifier loaded from `.agents/classifiers/review/*.yml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ReviewClassifier {
    pub instructions: String,
    pub criteria: BTreeMap<String, String>,
    pub merges_on: Vec<String>,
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

/// Evaluates classifier probabilities for issue triage and returns one refusal line per failing check.
#[must_use]
pub fn score_issue_answers(
    classifiers: &BTreeMap<String, IssueClassifier>,
    answers: &BTreeMap<String, ClassifierAnswer>,
    floor: ProbabilityFloor,
    backend_label: &str,
) -> Vec<String> {
    let mut refusals = Vec::new();
    let floor_value = floor.get();

    for (name, classifier) in classifiers {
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
        refusals.push(line);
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

fn sum_selected_probabilities(probabilities: Option<&BTreeMap<String, f64>>, passing_keys: &[String]) -> f64 {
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
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{
        IssueClassifier, ReviewClassifier, load_issue_classifiers, load_review_classifiers, score_issue_answers,
        score_review_answers,
    };
    use crate::config::ProbabilityFloor;
    use crate::ports::ClassifierAnswer;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let nanos = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
            let path = std::env::temp_dir().join(format!("egregore-{prefix}-{nanos}"));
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
        assert!(refusals[0].contains("0.72"));
        assert!(refusals[0].contains("unbounded"));
        assert!(refusals[0].contains("Missing bounds."));
    }
}
