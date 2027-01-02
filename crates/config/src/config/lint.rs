//! `[lint]`: the thresholds a lint is judged by, the files it judges, where lints run, and the model that judges them.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{ClassifierConfig, ThresholdResult, Thresholds};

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

impl ThresholdResult for LintResult {
    const PASS: Self = Self::Pass;
    const BELOW_PASS: Self = Self::Fail;
}

/// Thresholds a lint is judged by.
pub type LintThresholds = Thresholds<LintResult>;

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
