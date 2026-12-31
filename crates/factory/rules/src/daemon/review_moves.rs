//! What the daemon does about a review, and what it tells the operator and the implementing agent.

use egregore_contracts::time::rfc3339_utc;

use crate::adversarial_review::{
    AgentModel, ChangeReview, ClaimedChange, Finding, FindingAnswer, ReviewCase, ReviewState, ReviewsState,
    SKIP_REVIEW, next_review, render_findings, reviews_state,
};
use crate::config::{AdversarialReviewConfig, Reviewer};
use crate::daemon::world::WorldView;
use crate::ports::{ReviewInquiry, UnreportedEnd};
use crate::template::fill;

/// A step that takes a review further, planned from `review` as the pass read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewMove {
    pub review: ChangeReview,
    pub step: ReviewStep,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewStep {
    Ask(ReviewInquiry),
    /// Closes the open question with `why`, because its case is over.
    WithdrawQuestion {
        why: &'static str,
    },
    /// Closes the open question, because the operator lets the review wait until its case is over.
    KeepWaiting(ReviewCase),
    /// Closes what is left of the reviewer, so that a later pass starts another one on the same commit.
    Restart,
    End {
        end: UnreportedEnd,
        why: &'static str,
        hearing: Hearing,
    },
    /// Closes the terminal of the reviewer and removes its copy, once the review has ended.
    CloseReviewer,
    /// Records that no agent needs to hear how the review ended.
    Settle,
}

/// Whether the implementing agent hears that a review ended without a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hearing {
    Owed,
    NotNeeded,
}

/// How a review ended, for the implementing agent that waits for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewOutcome {
    pub review: ChangeReview,
    /// The number of the review that follows once every finding has an answer.
    pub next: Option<u32>,
}

impl ReviewOutcome {
    /// Returns the message that tells the agent what the review found and what to do next.
    #[must_use]
    pub fn message(&self) -> String {
        let Self { review, next } = self;
        let ClaimedChange { repo, issue, .. } = &review.id.change;
        let (repo, issue_id) = (repo.to_string(), issue.to_string());
        let issue_arg = issue_id.trim_start_matches('#');
        let number = review.id.number.to_string();
        if !review.findings.is_empty() {
            let values = [
                ("number", number.as_str()),
                ("repo", &repo),
                ("issue_id", &issue_id),
                ("issue_arg", issue_arg),
                ("reviewer", &reviewed_by(review)),
                ("commit", &review.commit),
                ("next_step", &after_answers(issue_arg, *next)),
                ("findings", &render_findings(&review.findings)),
            ];
            return fill(REVIEW_REPORT_MESSAGE, &values);
        }
        let outcome = match review.state {
            ReviewState::Skipped => {
                "The operator skipped it, and with it every later review of this change.".to_owned()
            }
            ReviewState::Withdrawn => "The project no longer asks for it.".to_owned(),
            ReviewState::Reported | ReviewState::Requested | ReviewState::Running => {
                format!("{} read commit {} and found no problem.", reviewed_by(review), review.commit)
            }
        };
        let next_step = next.map_or_else(
            || "Open the pull request with `egregore pr open`.".to_owned(),
            |number| request_step(issue_arg, number),
        );
        let values = [
            ("number", number.as_str()),
            ("repo", &repo),
            ("issue_id", &issue_id),
            ("outcome", &outcome),
            ("next_step", &next_step),
        ];
        fill(REVIEW_OVER_MESSAGE, &values)
    }
}

const REVIEW_REPORT_MESSAGE: &str = include_str!("prompts/review_report_message.md").trim_ascii_end();
const REVIEW_OVER_MESSAGE: &str = include_str!("prompts/review_over_message.md").trim_ascii_end();

fn after_answers(issue_arg: &str, next: Option<u32>) -> String {
    format!("Once every finding has an answer, {}", step_after_answers(issue_arg, next))
}

/// Returns what the implementing agent of `issue_arg` does after its last answer to a finding, when review `next` follows.
#[must_use]
pub fn step_after_answers(issue_arg: &str, next: Option<u32>) -> String {
    next.map_or_else(
        || {
            "rerun the project's verification if you changed anything, and open the pull request with `egregore pr open`."
                .to_owned()
        },
        |number| {
            format!("commit your changes, run `egregore review request {issue_arg}` for review {number}, and end your turn.")
        },
    )
}

/// Returns the reviews of a change for an implementing agent that takes it over, with what it does next under `settings`, or
/// `None` when the change has none or the project no longer asks for any.
#[must_use]
pub fn reviews_so_far(settings: &AdversarialReviewConfig, reviews: &[ChangeReview]) -> Option<ReviewsSoFar> {
    let issue = reviews.first().filter(|_| settings.enabled)?.id.change.issue.to_string();
    let issue_arg = issue.trim_start_matches('#');
    let next_step = match reviews_state(reviews, settings.reviews) {
        ReviewsState::AwaitsReport { number } => {
            format!("Review {number} has no report yet. End your turn, and egregore messages you when the review ends.")
        }
        ReviewsState::AwaitsAnswers { .. } => after_answers(issue_arg, next_review(reviews, settings.reviews)),
        ReviewsState::AwaitsRequest { number } => {
            format!("Finish and commit the change. {}", request_step(issue_arg, number))
        }
        ReviewsState::Ended => "The reviews have ended, so finish the change and open its pull request.".to_owned(),
    };
    let findings = reviews.iter().flat_map(|review| &review.findings).map(with_answer).collect::<Vec<_>>().join("\n\n");
    Some(ReviewsSoFar { next_step, findings })
}

/// What an implementing agent that takes a change over learns of its reviews.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewsSoFar {
    pub next_step: String,
    /// Every finding with its answer, as Markdown below a second-level heading.
    pub findings: String,
}

fn with_answer(finding: &Finding) -> String {
    let answer = match &finding.answer {
        None => "no answer yet".to_owned(),
        Some(FindingAnswer::ActedOn) => "acted on".to_owned(),
        Some(FindingAnswer::Declined { reason }) => format!("declined: {reason}"),
    };
    let Finding { id, reported, .. } = finding;
    format!("### {id} {}\n\nAnswer: {answer}\n\n{}", reported.title, reported.text)
}

/// Returns how the implementing agent of `issue_arg` gets review `number`.
#[must_use]
pub fn request_step(issue_arg: &str, number: u32) -> String {
    format!("Run `egregore review request {issue_arg}` for review {number}, and end your turn.")
}

fn reviewed_by(review: &ChangeReview) -> String {
    review.reviewer.as_ref().map_or_else(|| "The reviewer".to_owned(), ToString::to_string)
}

/// Returns why a question about `case` closes when the case is over.
pub(crate) const fn case_over(case: ReviewCase) -> &'static str {
    match case {
        ReviewCase::Stalled | ReviewCase::ClosedWithoutReport | ReviewCase::DidNotStart => {
            "The review no longer waits for this answer."
        }
        ReviewCase::UsageLimit => "The reviewer is no longer at a usage limit, so the review goes on.",
        ReviewCase::NoSlots => "The settings now name a reviewer whose harness has slots, so the review goes on.",
    }
}

/// Builds the question that asks the operator how `review` goes on in `case`.
pub(crate) fn review_inquiry(world: &WorldView<'_>, review: &ChangeReview, case: ReviewCase) -> ReviewInquiry {
    let ClaimedChange { repo, issue, .. } = &review.id.change;
    let number = review.id.number;
    let reviewer = reviewer_name(world, review);
    let (held, first) = match case {
        ReviewCase::Stalled => (
            format!(
                "{reviewer} stopped making progress. egregore nudged it once, and stopped it when that did not help."
            ),
            NEW_REVIEWER,
        ),
        ReviewCase::ClosedWithoutReport => {
            (format!("The terminal of {reviewer} closed before it submitted a report."), NEW_REVIEWER)
        }
        ReviewCase::DidNotStart => (
            format!(
                "{reviewer} did not start in {} passes in a row. The daemon log has the errors.",
                review.failed_starts
            ),
            NEW_REVIEWER,
        ),
        ReviewCase::UsageLimit => {
            let until = limit_ends_at(world, review).map_or_else(String::new, |at| format!(" until {at}"));
            (format!("{reviewer} is at its usage limit{until}."), WAIT)
        }
        ReviewCase::NoSlots => {
            let missing = without_slots(world, review);
            (format!("{missing} Give it slots in the machine config, or name another reviewer in the settings."), WAIT)
        }
    };
    ReviewInquiry {
        id: review.id.clone(),
        case,
        title: format!("Review {number} of {repo} {issue}: {}", headline(case)),
        body: format!(
            "{held} The change for {issue} waits, and its pull request opens only after the review.\n\n\
             **Answers:**\n\n\
             - `{}` {first} An answer in your own words does the same.\n\
             - `{SKIP_REVIEW}` ends this review and every later one of the change. The pull request then says that you \
             skipped it.",
            case.first_option()
        ),
    }
}

const NEW_REVIEWER: &str = "lets another reviewer read the same commit.";
const WAIT: &str = "changes nothing now. The review goes on by itself, also without an answer.";

const fn headline(case: ReviewCase) -> &'static str {
    match case {
        ReviewCase::Stalled => "the reviewer stalled",
        ReviewCase::ClosedWithoutReport => "the reviewer ended without a report",
        ReviewCase::DidNotStart => "the reviewer does not start",
        ReviewCase::UsageLimit => "the reviewer is at its usage limit",
        ReviewCase::NoSlots => "the reviewer has no slots",
    }
}

/// Names the reviewer that started, or else the one that the settings pick.
fn reviewer_name(world: &WorldView<'_>, review: &ChangeReview) -> String {
    let chosen = || {
        let entry = world.chosen_reviewer(review)?;
        Some(AgentModel { harness: entry.harness, model: Some(entry.model) })
    };
    let named = review.reviewer.clone().or_else(chosen);
    named.map_or_else(|| "The reviewer".to_owned(), |reviewer| format!("The reviewer {reviewer}"))
}

fn limit_ends_at(world: &WorldView<'_>, review: &ChangeReview) -> Option<String> {
    let shown = || world.reviewer_of(review)?.activity.usage_limit.as_ref()?.resets_at;
    let cooling = || {
        let started = review.reviewer.as_ref().map(|reviewer| world.harness_cooling_until(&reviewer.harness));
        started.unwrap_or_else(|| world.cooling_until(&world.chosen_reviewer(review)?))
    };
    rfc3339_utc(shown().or_else(cooling)?).ok()
}

/// Says which reviewer of the settings has no slots.
fn without_slots(world: &WorldView<'_>, review: &ChangeReview) -> String {
    let author = &review.author.harness;
    let settings = world.project(&review.id.change.repo).map(|project| &project.adversarial_review);
    match settings.map(|settings: &AdversarialReviewConfig| settings.reviewer_of(author)) {
        Some(Reviewer::Pair(pair)) => format!(
            "The settings name {} as the reviewer of changes by {author}, and that harness has no slots by day or by night.",
            pair.harness
        ),
        Some(Reviewer::Random) | None => {
            "No harness that the settings let review this change has slots by day or by night.".to_owned()
        }
    }
}
