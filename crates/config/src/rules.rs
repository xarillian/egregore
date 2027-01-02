//! The rule files a project keeps under `.agents`: the classifiers of issue triage and review triage, and the lints.

mod edit;

use std::collections::BTreeMap;
use std::path::Path;

use egregore_contracts::guardrails::covers;
use serde::{Deserialize, Serialize};
use serde_yaml_ng::{Mapping, Value};

use crate::config::{
    ClassifierBackendKind, IssueResult, IssueThresholds, LintResult, LintThresholds, ProjectConfig, ReviewResult,
    ReviewThresholds, ThresholdResult, Thresholds,
};
use crate::error::{Error, Result};

pub use edit::with_rule_value;

/// Directory, relative to the repository root, holding the decision-model lints that `egregore lint` runs.
pub const LINTS_DIR: &str = ".agents/lints";

/// Extension of a rule file. egregore reads no other file in the rule directories.
pub const RULE_EXTENSION: &str = "yml";

/// What a rule file judges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleKind {
    /// An issue classifier.
    Issues,
    /// A review classifier.
    Review,
    /// A lint.
    Lints,
}

impl RuleKind {
    /// Every kind, in the order work meets them.
    pub const ALL: [Self; 3] = [Self::Issues, Self::Review, Self::Lints];

    /// Returns the directory of the kind's files, relative to the repository root.
    #[must_use]
    pub const fn dir(self) -> &'static str {
        match self {
            Self::Issues => ".agents/classifiers/issues",
            Self::Review => ".agents/classifiers/review",
            Self::Lints => LINTS_DIR,
        }
    }

    /// Returns the key that lists the answers that pass.
    #[must_use]
    pub const fn passing_key(self) -> &'static str {
        match self {
            Self::Issues => "starts_on",
            Self::Review | Self::Lints => "merges_on",
        }
    }

    /// Returns whether `config` has a judge that reads the kind's files.
    #[must_use]
    pub fn is_judged(self, config: &ProjectConfig) -> bool {
        match self {
            Self::Issues | Self::Review => config.classifier.backend != ClassifierBackendKind::None,
            Self::Lints => true,
        }
    }

    /// Checks the rule file `text` named `name` as egregore loads it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Classifier`] with the reason egregore would refuse the file.
    pub fn check(self, name: &str, text: &str) -> Result<()> {
        match self {
            Self::Issues => IssueClassifier::parse(name, text).map(drop),
            Self::Review => ReviewClassifier::parse(name, text).map(drop),
            Self::Lints => Lint::parse(name, text).map(drop),
        }
    }
}

/// Returns the error for a rule directory that holds no rule, which egregore refuses to judge by.
#[must_use]
pub fn no_rules_in(dir: &Path) -> Error {
    Error::Classifier(format!("no .yml classifiers found in {}", dir.display()))
}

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

impl IssueClassifier {
    /// Parses the issue classifier `raw` named `name`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Classifier`] if the YAML is invalid, a text is empty, a passing answer is not a criterion, or the
    /// file sets `min_probability`.
    pub fn parse(name: &str, raw: &str) -> Result<Self> {
        refuse_min_probability::<IssueResult>(name, raw)?;
        refuse_unknown_keys("issue classifier", name, raw, &["instructions", "criteria", "starts_on", "thresholds"])?;
        let parsed: Self = serde_yaml_ng::from_str(raw)
            .map_err(|err| Error::Classifier(format!("invalid issue classifier `{name}`: {err}")))?;
        validate_classifier(name, &parsed.instructions, &parsed.criteria, &parsed.starts_on, "starts_on")?;
        Ok(parsed)
    }
}

/// What a decision model is asked about a change, by a review classifier or a lint.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Rubric {
    pub instructions: String,
    pub criteria: BTreeMap<String, String>,
    pub merges_on: Vec<String>,
}

impl Rubric {
    fn validate(&self, name: &str) -> Result<()> {
        validate_classifier(name, &self.instructions, &self.criteria, &self.merges_on, "merges_on")
    }
}

/// Pull request review classifier loaded from `.agents/classifiers/review/*.yml`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ReviewClassifier {
    #[serde(flatten)]
    pub rubric: Rubric,
    /// Replaces the project's `[review] thresholds` for this classifier alone.
    #[serde(default)]
    pub thresholds: Option<ReviewThresholds>,
}

impl ReviewClassifier {
    /// Parses the review classifier `raw` named `name`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Classifier`] if the YAML is invalid, a text is empty, a passing answer is not a criterion, or the
    /// file sets `min_probability`.
    pub fn parse(name: &str, raw: &str) -> Result<Self> {
        refuse_min_probability::<ReviewResult>(name, raw)?;
        refuse_unknown_keys("review classifier", name, raw, &["instructions", "criteria", "merges_on", "thresholds"])?;
        let parsed: Self = serde_yaml_ng::from_str(raw)
            .map_err(|err| Error::Classifier(format!("invalid review classifier `{name}`: {err}")))?;
        parsed.rubric.validate(name)?;
        Ok(parsed)
    }
}

/// Decision-model lint loaded from `.agents/lints/*.yml`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Lint {
    #[serde(flatten)]
    pub rubric: Rubric,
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
    /// Parses the lint `raw` named `name`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Classifier`] if the YAML is invalid, a text is empty, a passing answer is not a criterion, or the
    /// file sets `min_probability`.
    pub fn parse(name: &str, raw: &str) -> Result<Self> {
        refuse_min_probability::<LintResult>(name, raw)?;
        refuse_unknown_keys(
            "lint",
            name,
            raw,
            &["instructions", "criteria", "merges_on", "enabled", "files", "thresholds"],
        )?;
        let lint: Self =
            serde_yaml_ng::from_str(raw).map_err(|err| Error::Classifier(format!("invalid lint `{name}`: {err}")))?;
        lint.rubric.validate(name)?;
        Ok(lint)
    }

    /// Returns whether the lint judges the file at `path`.
    #[must_use]
    pub fn judges(&self, path: &Path) -> bool {
        self.files.is_empty() || self.files.iter().any(|pattern| covers(pattern, path))
    }

    /// Returns whether the lint runs at all.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }
}

const fn lint_enabled() -> bool {
    true
}

/// Refuses any top-level key of `raw` outside `allowed`, so typos or keys for another rule kind do not load silently.
fn refuse_unknown_keys(kind: &str, name: &str, raw: &str, allowed: &[&str]) -> Result<()> {
    let Ok(rule) = mapping(raw) else {
        return Ok(());
    };
    for key in rule.keys() {
        let Some(field) = key.as_str() else {
            return Err(Error::Classifier(format!("invalid {kind} `{name}`: non-string field key")));
        };
        if !allowed.contains(&field) {
            return Err(Error::Classifier(format!("invalid {kind} `{name}`: unknown field `{field}`")));
        }
    }
    Ok(())
}

/// Refuses the rule file `raw` if it still sets `min_probability`, which a parse would otherwise ignore in favour of the
/// project's thresholds.
fn refuse_min_probability<R: ThresholdResult + Serialize>(name: &str, raw: &str) -> Result<()> {
    // Leave a file that is not a YAML mapping to the typed parse, whose error says what is wrong with it.
    if !mapping(raw).is_ok_and(|rule| rule.contains_key("min_probability")) {
        return Ok(());
    }
    let example = serde_json::to_string(&Thresholds::<R>::default())
        .map_err(|err| Error::Classifier(format!("cannot write example thresholds: {err}")))?;
    Err(Error::Classifier(format!(
        "`{name}` sets min_probability, which egregore no longer reads: write `thresholds: {example}` instead"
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

/// One answer a judge can give to a rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RuleAnswer {
    pub name: String,
    pub text: String,
    pub passes: bool,
}

/// A rule file as a person reads it, with its answers in the order of the file.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RuleText {
    pub question: String,
    pub answers: Vec<RuleAnswer>,
    /// The keys that a file may leave out, such as `files` or `thresholds`, as the file writes them.
    pub options: BTreeMap<String, serde_json::Value>,
}

impl RuleText {
    /// Reads the rule file `text` of `kind`, named `name`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Classifier`] with the reason egregore would refuse the file.
    pub fn parse(kind: RuleKind, name: &str, text: &str) -> Result<Self> {
        kind.check(name, text)?;
        let file = mapping(text)?;
        let passing = file.get(kind.passing_key()).and_then(Value::as_sequence);
        let passes = |answer: &Value| passing.is_some_and(|passing| passing.contains(answer));
        let string = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let answers = file
            .get("criteria")
            .and_then(Value::as_mapping)
            .into_iter()
            .flatten()
            .map(|(name, text)| RuleAnswer { name: string(name), text: string(text), passes: passes(name) })
            .collect();
        let options = ["enabled", "files", "thresholds"]
            .into_iter()
            .filter_map(|key| Some((key.to_owned(), serde_json::to_value(file.get(key)?).ok()?)))
            .collect();
        Ok(Self { question: file.get("instructions").map(string).unwrap_or_default(), answers, options })
    }
}

/// Returns the keys of the rule file `text`. An empty file has none.
fn mapping(text: &str) -> Result<Mapping> {
    let parsed: Option<Mapping> =
        serde_yaml_ng::from_str(text).map_err(|err| Error::Classifier(format!("the file is not valid YAML: {err}")))?;
    Ok(parsed.unwrap_or_default())
}

#[cfg(test)]
mod tests;
