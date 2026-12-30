//! The thresholds that lints, issue triage, and review triage share: a list that gives every confidence one result.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::DEFAULT_PASSING_CONFIDENCE;
use crate::error::{Error, Result};

/// What a rule decides at a confidence. The variants order from the mildest to the strictest.
pub trait ThresholdResult: Copy + Ord {
    /// The result that lets the work through.
    const PASS: Self;
    /// What the default thresholds decide at a confidence too low to pass.
    const BELOW_PASS: Self;

    /// Returns the strictest of `results`, or [`Self::PASS`] when there are none.
    #[must_use]
    fn strictest(results: impl IntoIterator<Item = Self>) -> Self {
        results.into_iter().max().unwrap_or(Self::PASS)
    }
}

/// One entry of `thresholds`: the lowest confidence that gets `result`.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Threshold<R> {
    /// Lowest summed probability of a rule's passing choices that gets `result`, from 0 to 1.
    pub at_least: f64,
    pub result: R,
}

/// Thresholds that give every confidence from 0 to 1 exactly one result.
#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema, Serialize)]
#[serde(
    try_from = "Vec<Threshold<R>>",
    into = "Vec<Threshold<R>>",
    bound(deserialize = "R: ThresholdResult + Deserialize<'de>", serialize = "R: ThresholdResult + Serialize")
)]
pub struct Thresholds<R> {
    /// Thresholds above 0, highest first.
    above_zero: Vec<Threshold<R>>,
    at_zero: R,
}

impl<R: ThresholdResult> Thresholds<R> {
    /// Reads `thresholds` as a list from the highest `at_least` down to 0.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when the list is empty, a value is outside 0 to 1, the values do not strictly descend,
    /// or the last one is not 0.
    pub fn new(mut thresholds: Vec<Threshold<R>>) -> Result<Self> {
        let refuse = |problem: String| Err(Error::Config(format!("thresholds {problem}")));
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
    pub fn judge(&self, confidence: f64) -> R {
        self.above_zero
            .iter()
            .find(|threshold| confidence >= threshold.at_least)
            .map_or(self.at_zero, |threshold| threshold.result)
    }

    /// Returns the lowest confidence that passes, when `confidence` is under it. A list may pass a lower confidence than
    /// it refuses, so a refused confidence can have no floor to reach.
    #[must_use]
    pub fn unmet_floor(&self, confidence: f64) -> Option<f64> {
        self.passes_at().filter(|passes_at| confidence < *passes_at)
    }

    /// Returns the lowest confidence that passes, or `None` when no threshold passes.
    #[must_use]
    pub fn passes_at(&self) -> Option<f64> {
        if self.at_zero == R::PASS {
            return Some(0.0);
        }
        self.above_zero.iter().rev().find(|threshold| threshold.result == R::PASS).map(|threshold| threshold.at_least)
    }
}

impl<R: ThresholdResult> Default for Thresholds<R> {
    fn default() -> Self {
        Self {
            above_zero: vec![Threshold { at_least: DEFAULT_PASSING_CONFIDENCE, result: R::PASS }],
            at_zero: R::BELOW_PASS,
        }
    }
}

impl<R: ThresholdResult> TryFrom<Vec<Threshold<R>>> for Thresholds<R> {
    type Error = Error;

    fn try_from(thresholds: Vec<Threshold<R>>) -> Result<Self> {
        Self::new(thresholds)
    }
}

impl<R> From<Thresholds<R>> for Vec<Threshold<R>> {
    fn from(thresholds: Thresholds<R>) -> Self {
        let Thresholds { mut above_zero, at_zero } = thresholds;
        above_zero.push(Threshold { at_least: 0.0, result: at_zero });
        above_zero
    }
}
