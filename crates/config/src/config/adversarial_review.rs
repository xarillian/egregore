//! The review of a change by another agent before its pull request opens, from `[adversarial_review]`.

use std::num::NonZeroU32;

use schemars::JsonSchema;
use serde::Deserialize;

use super::parse::trimmed_name;
use super::review_passes::ReviewPasses;
use crate::error::{Error, Result};

pub(super) const TABLE: &str = "adversarial_review";
pub(super) const BY: &str = "by";
pub(super) const MODEL: &str = "model";
pub(super) const RANDOM: &str = "random";
const HARNESSES: [&str; 3] = [ReviewPasses::CLAUDE, ReviewPasses::ANTIGRAVITY, ReviewPasses::PI];
pub(super) const DEFAULT_REVIEWS: u32 = 1;

/// Settings of the step in which another agent reviews a change before its pull request opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdversarialReviewConfig {
    pub enabled: bool,
    /// The most reviews of one change. The reviews end earlier when one finds nothing.
    pub reviews: NonZeroU32,
    /// Instructions for the reviewer, in order.
    pub steps: Vec<String>,
    /// What [`Reviewer::Random`] picks from. An empty list stands for the default model of each harness with slots.
    pub random: Vec<ReviewerPair>,
    claude: Reviewer,
    antigravity: Reviewer,
    pi: Reviewer,
}

/// Who reviews the changes from one harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reviewer {
    Pair(ReviewerPair),
    /// Picks one of [`AdversarialReviewConfig::random`] for each review.
    Random,
}

/// A harness that reviews, and the model it runs.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReviewerPair {
    pub harness: String,
    /// `None` stands for the `default_model` of the harness.
    pub model: Option<String>,
}

impl AdversarialReviewConfig {
    /// Returns who reviews a change from `author`, the name of a harness. Changes from a harness without a table of its
    /// own are reviewed as those of `claude` are by default.
    #[must_use]
    pub fn reviewer_of(&self, author: &str) -> Reviewer {
        match author {
            ReviewPasses::CLAUDE => self.claude.clone(),
            ReviewPasses::ANTIGRAVITY => self.antigravity.clone(),
            ReviewPasses::PI => self.pi.clone(),
            other => default_reviewer(other),
        }
    }
}

impl Default for AdversarialReviewConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            reviews: NonZeroU32::MIN,
            steps: default_steps(),
            random: Vec::new(),
            claude: default_reviewer(ReviewPasses::CLAUDE),
            antigravity: default_reviewer(ReviewPasses::ANTIGRAVITY),
            pi: default_reviewer(ReviewPasses::PI),
        }
    }
}

/// Returns the harness that `[adversarial_review.<author>] by` defaults to.
pub(super) fn default_by(author: &str) -> &'static str {
    if author == ReviewPasses::CLAUDE { ReviewPasses::ANTIGRAVITY } else { ReviewPasses::CLAUDE }
}

fn default_reviewer(author: &str) -> Reviewer {
    Reviewer::Pair(ReviewerPair { harness: default_by(author).to_owned(), model: None })
}

/// Returns what `[adversarial_review] steps` defaults to.
pub(super) fn default_steps() -> Vec<String> {
    [
        "Assume that the change is wrong, and try to prove it.",
        "Look for bugs, acceptance criteria that it does not meet, missing tests, and security problems.",
        "Report each problem with its file, its line, and an example that fails.",
    ]
    .map(str::to_owned)
    .to_vec()
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct RawAdversarialReview {
    /// Has another agent review each change before its pull request opens. The implementing agent decides which findings it acts on.
    #[schemars(extend("default" = false))]
    enabled: Option<bool>,
    // Wider than `u32` so a negative value reaches `parse_reviews`, which names the key.
    /// The most reviews of one change, at least 1. The reviews end earlier when one finds nothing.
    #[schemars(extend("default" = DEFAULT_REVIEWS))]
    reviews: Option<i64>,
    /// Instructions for the reviewer, in order, whatever its harness. A list replaces the default.
    #[schemars(extend("default" = default_steps()))]
    steps: Option<Vec<String>>,
    /// What `by = "random"` picks from for each review, each written `<harness>:<model>`. `<harness>:` stands for the harness's `default_model`. An empty list stands for the `default_model` of each harness with slots.
    #[schemars(extend("default" = []))]
    random: Option<Vec<String>>,
    /// Who reviews the changes from Claude Code.
    claude: Option<RawReviewerOfClaude>,
    /// Who reviews the changes from Antigravity.
    antigravity: Option<RawReviewer>,
    /// Who reviews the changes from pi.
    pi: Option<RawReviewer>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawReviewerOfClaude {
    /// The harness that reviews, or `random` to pick one of `adversarial_review.random` for each review.
    #[schemars(extend("default" = ReviewPasses::ANTIGRAVITY))]
    by: Option<ReviewedBy>,
    /// The model that reviews. Without it, the reviewing harness's `default_model`. Not allowed with `by = "random"`.
    model: Option<String>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawReviewer {
    /// The harness that reviews, or `random` to pick one of `adversarial_review.random` for each review.
    #[schemars(extend("default" = ReviewPasses::CLAUDE))]
    by: Option<ReviewedBy>,
    /// The model that reviews. Without it, the reviewing harness's `default_model`. Not allowed with `by = "random"`.
    model: Option<String>,
}

impl From<RawReviewerOfClaude> for RawReviewer {
    fn from(raw: RawReviewerOfClaude) -> Self {
        Self { by: raw.by, model: raw.model }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum ReviewedBy {
    Claude,
    Antigravity,
    Pi,
    Random,
}

pub(super) fn parse_adversarial_review(raw: Option<RawAdversarialReview>) -> Result<AdversarialReviewConfig> {
    let raw = raw.unwrap_or_default();
    let random = raw.random.unwrap_or_default();
    Ok(AdversarialReviewConfig {
        enabled: raw.enabled.unwrap_or(false),
        reviews: parse_reviews(raw.reviews)?,
        steps: raw.steps.unwrap_or_else(default_steps),
        random: random.iter().map(|entry| parse_pair(entry)).collect::<Result<_>>()?,
        claude: parse_reviewer(ReviewPasses::CLAUDE, raw.claude.map(Into::into))?,
        antigravity: parse_reviewer(ReviewPasses::ANTIGRAVITY, raw.antigravity)?,
        pi: parse_reviewer(ReviewPasses::PI, raw.pi)?,
    })
}

fn parse_reviews(raw: Option<i64>) -> Result<NonZeroU32> {
    let reviews = raw.unwrap_or_else(|| DEFAULT_REVIEWS.into());
    u32::try_from(reviews).ok().and_then(NonZeroU32::new).ok_or_else(|| {
        Error::Config(format!("adversarial_review.reviews must be a number from 1 to {}, not {reviews}", u32::MAX))
    })
}

fn parse_reviewer(author: &str, raw: Option<RawReviewer>) -> Result<Reviewer> {
    let raw = raw.unwrap_or_default();
    let model = trimmed_name(raw.model, &format!("{TABLE}.{author}.{MODEL}"))?;
    let harness = match raw.by {
        Some(ReviewedBy::Random) if model.is_some() => {
            return Err(Error::Config(format!(
                "{TABLE}.{author}.{MODEL} is not allowed with {BY} = \"{RANDOM}\": write the model in {TABLE}.{RANDOM}, as \
                 \"<harness>:<model>\""
            )));
        }
        Some(ReviewedBy::Random) => return Ok(Reviewer::Random),
        Some(ReviewedBy::Claude) => ReviewPasses::CLAUDE,
        Some(ReviewedBy::Antigravity) => ReviewPasses::ANTIGRAVITY,
        Some(ReviewedBy::Pi) => ReviewPasses::PI,
        None => default_by(author),
    };
    Ok(Reviewer::Pair(ReviewerPair { harness: harness.to_owned(), model }))
}

/// Parses `<harness>:<model>`. The first colon separates them, because a model name can contain one.
fn parse_pair(entry: &str) -> Result<ReviewerPair> {
    let refusal = |reason: &str| Error::Config(format!("{TABLE}.{RANDOM} lists \"{entry}\", {reason}"));
    let (harness, model) = entry.split_once(':').ok_or_else(|| {
        refusal("which has no colon: write \"<harness>:<model>\", or \"<harness>:\" for the harness's default model")
    })?;
    let harness = harness.trim();
    if !HARNESSES.contains(&harness) {
        return Err(refusal(&format!("whose harness is not one of {}", HARNESSES.join(", "))));
    }
    let model = Some(model.trim()).filter(|model| !model.is_empty()).map(str::to_owned);
    Ok(ReviewerPair { harness: harness.to_owned(), model })
}
