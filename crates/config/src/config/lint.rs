//! `[lint]`: the thresholds a lint is judged by, the files it judges, where lints run, and the model that judges them.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{ClassifierConfig, DEFAULT_MIN_PROBABILITY};
use crate::error::{Error, Result};

/// What a lint does with a change. Later variants are worse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LintResult {
    Pass,
    /// Passes, and the `Lints` status names the lint.
    Warn,
    /// Waits for the operator.
    Hold,
    /// Fails the `Lints` status, which an agent repairs.
    Fail,
}

impl LintResult {
    /// Returns the result as the manifest spells it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Warn => "warn",
            Self::Hold => "hold",
            Self::Fail => "fail",
        }
    }
}

/// One entry of `thresholds`: the lowest confidence that gets `result`.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LintThreshold {
    /// Lowest summed probability of a lint's `merges_on` choices that gets `result`, from 0 to 1.
    pub at_least: f64,
    pub result: LintResult,
}

/// Thresholds that give every confidence from 0 to 1 exactly one [`LintResult`].
#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema, Serialize)]
#[serde(try_from = "Vec<LintThreshold>", into = "Vec<LintThreshold>")]
pub struct LintThresholds {
    /// Thresholds above 0, highest first.
    above_zero: Vec<LintThreshold>,
    at_zero: LintResult,
}

impl LintThresholds {
    /// Reads `thresholds` as a list from the highest `at_least` down to 0.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when the list is empty, a value is outside 0 to 1, the values do not strictly descend,
    /// or the last one is not 0.
    pub fn new(mut thresholds: Vec<LintThreshold>) -> Result<Self> {
        let refuse = |problem: String| Err(Error::Config(format!("lint thresholds {problem}")));
        if let Some(out_of_range) = thresholds.iter().find(|threshold| !(0.0..=1.0).contains(&threshold.at_least)) {
            return refuse(format!("need each at_least from 0 to 1, got {}", out_of_range.at_least));
        }
        if thresholds.windows(2).any(|pair| matches!(pair, [higher, lower] if higher.at_least <= lower.at_least)) {
            return refuse("must list at_least from the highest down, each lower than the one before".to_owned());
        }
        match thresholds.pop() {
            Some(last) if last.at_least == 0.0 => Ok(Self { above_zero: thresholds, at_zero: last.result }),
            Some(last) => refuse(format!("must end at at_least = 0, not {}", last.at_least)),
            None => refuse("must not be empty".to_owned()),
        }
    }

    /// Returns the result of the first threshold `confidence` reaches, reading from the highest down.
    #[must_use]
    pub fn judge(&self, confidence: f64) -> LintResult {
        self.above_zero
            .iter()
            .find(|threshold| confidence >= threshold.at_least)
            .map_or(self.at_zero, |threshold| threshold.result)
    }

    /// Returns the lowest confidence that passes, or `None` when no threshold passes.
    #[must_use]
    pub fn passes_at(&self) -> Option<f64> {
        if self.at_zero == LintResult::Pass {
            return Some(0.0);
        }
        self.above_zero
            .iter()
            .rev()
            .find(|threshold| threshold.result == LintResult::Pass)
            .map(|threshold| threshold.at_least)
    }
}

impl Default for LintThresholds {
    fn default() -> Self {
        Self {
            above_zero: vec![LintThreshold { at_least: DEFAULT_MIN_PROBABILITY, result: LintResult::Pass }],
            at_zero: LintResult::Fail,
        }
    }
}

impl TryFrom<Vec<LintThreshold>> for LintThresholds {
    type Error = Error;

    fn try_from(thresholds: Vec<LintThreshold>) -> Result<Self> {
        Self::new(thresholds)
    }
}

impl From<LintThresholds> for Vec<LintThreshold> {
    fn from(thresholds: LintThresholds) -> Self {
        let LintThresholds { mut above_zero, at_zero } = thresholds;
        above_zero.push(LintThreshold { at_least: 0.0, result: at_zero });
        above_zero
    }
}

/// Where lints run, from `[lint] run`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum LintRun {
    /// Only before a pull request opens.
    Before,
    /// Only in CI, as the `Lints` status.
    Ci,
    #[default]
    Both,
}

impl LintRun {
    /// Returns whether preflight and `egregore pr open` run the lints.
    #[must_use]
    pub const fn runs_before(self) -> bool {
        matches!(self, Self::Before | Self::Both)
    }

    /// Returns whether CI posts a `Lints` status.
    #[must_use]
    pub const fn runs_in_ci(self) -> bool {
        matches!(self, Self::Ci | Self::Both)
    }
}

/// Model that judges a project's lints when its own decision model cannot be built or fails a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum LintFallback {
    /// Leaves the lints unable to run.
    #[default]
    None,
    /// Falls back to the machine's `[decision].default` local model, when the machine names one.
    Local,
}

/// Decision-model lint configuration from `[lint]` in `.agents/egregore.toml`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LintConfig {
    /// Thresholds of every lint whose file sets none.
    pub thresholds: LintThresholds,
    /// Path patterns, in `.agents/guardrails` syntax, that no lint judges.
    pub exclude: Vec<String>,
    pub run: LintRun,
    /// The lints' own judge, when `[lint]` names a backend.
    pub(super) judge: Option<ClassifierConfig>,
    pub fallback: LintFallback,
}

impl LintConfig {
    /// Returns the judge of the lints: the one `[lint] backend` names, or else `classifier`.
    #[must_use]
    pub fn judge<'a>(&'a self, classifier: &'a ClassifierConfig) -> &'a ClassifierConfig {
        self.judge.as_ref().unwrap_or(classifier)
    }
}
