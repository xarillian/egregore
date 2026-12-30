//! What issue triage and review triage decide at each confidence.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{ThresholdResult, Thresholds};

/// What issue triage does with an issue. Later variants are stricter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum IssueResult {
    /// Starts the issue.
    Pass,
    /// Asks the operator on the board whether the issue starts.
    Ask,
    /// Sends the issue back, as `[triage] on_fail` says.
    Fail,
}

impl ThresholdResult for IssueResult {
    const PASS: Self = Self::Pass;
    const BELOW_PASS: Self = Self::Fail;
}

/// Thresholds issue triage judges each rule by.
pub type IssueThresholds = Thresholds<IssueResult>;

/// What review triage does with a change. Later variants are stricter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewResult {
    Pass,
    /// Sends the change back to its agent.
    Fix,
    /// Waits for the operator.
    Hold,
}

impl ThresholdResult for ReviewResult {
    const PASS: Self = Self::Pass;
    const BELOW_PASS: Self = Self::Hold;
}

/// Thresholds review triage judges each rule by.
pub type ReviewThresholds = Thresholds<ReviewResult>;
