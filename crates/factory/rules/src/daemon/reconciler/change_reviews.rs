//! Takes each review of a change from its request to the agent that asked for it.

use egregore_contracts::is_blocked_status;

use crate::adversarial_review::{ChangeReview, ReviewCase, ReviewState, next_review};
use crate::daemon::effect::{Effect, Intent, LaunchIntent, MessagePurpose, ReviewLaunch};
use crate::daemon::review_moves::{Hearing, ReviewMove, ReviewOutcome, ReviewStep, case_over, review_inquiry};
use crate::daemon::slots::{BranchHandover, MissingCheckout, Slots};
use crate::daemon::stall::UsageLimitPause;
use crate::daemon::world::{ISSUE_LABEL, ProjectWorld, REPO_LABEL, WorldView, is_reviewer};
use crate::daemon::{DispatchPlan, QueuedIssue};
use crate::ports::{OpenPullRequest, PullRequestOrigin, ReviewAnswer, StalledRun, TerminalInfo, UnreportedEnd};

use super::Reconciler;

#[cfg(test)]
mod tests;

/// The passes in a row in which a reviewer may fail to start before the operator is asked.
const FAILED_STARTS: u32 = 2;

/// Starts a reviewer for each requested review, tells the implementing agent how the review ended, and asks the operator
/// when it cannot go on. Ends a review that its change no longer needs.
///
/// Each review takes one step in a pass, because the ledger that the pass read does not show the step.
#[derive(Debug, Clone, Copy, Default)]
pub struct ChangeReviews;

impl Reconciler for ChangeReviews {
    fn name(&self) -> &'static str {
        "change reviews"
    }

    fn reconcile(&self, world: &WorldView<'_>) -> Vec<Intent> {
        let mut slots = Slots::from_world(world);
        let mut intents: Vec<Intent> = Vec::new();
        for project in &world.snapshot.projects {
            intents.extend(leftover_stalls(world, project));
            intents.extend(stray_reviewers(world, project));
            for review in reviews_of(world, project) {
                intents.extend(advance(world, project, review, &mut slots));
            }
        }
        intents
    }
}

fn reviews_of<'a>(world: &WorldView<'a>, project: &ProjectWorld) -> impl Iterator<Item = &'a ChangeReview> {
    let of_project = world.ledger.change_reviews.iter().filter(|review| review.id.change.repo == project.repo);
    of_project.filter(|review| !world.was_review_advanced(review))
}

/// Ends the stalls of reviewers whose review no longer runs in their terminal.
fn leftover_stalls(world: &WorldView<'_>, project: &ProjectWorld) -> impl Iterator<Item = Intent> {
    let of_project = world.stalled_reviewers().filter(|stalled| stalled.run.repo == project.repo);
    of_project
        .filter(|stalled| world.review_in(&stalled.run.terminal).is_none())
        .map(|stalled| Intent::follow_stall(stalled, Effect::EndStall(Box::new(stalled.clone()))))
}

/// Closes the reviewers that no review names, such as one whose start the daemon did not record before it ended.
fn stray_reviewers(world: &WorldView<'_>, project: &ProjectWorld) -> impl Iterator<Item = Intent> {
    let repo = project.repo.to_string();
    let named = |terminal: &TerminalInfo| {
        let mut reviews = world.ledger.change_reviews.iter().filter(|review| review.closed_at.is_none());
        reviews.any(|review| review.terminal.as_ref() == Some(&terminal.address))
    };
    let of_project = world.active_terminals().filter(move |terminal| {
        is_reviewer(terminal)
            && terminal.labels.contains_key(ISSUE_LABEL)
            && terminal.labels.get(REPO_LABEL) == Some(&repo)
            && !world.was_launched_this_pass(&terminal.address)
    });
    of_project
        .filter(move |terminal| !named(terminal))
        .map(|terminal| Intent::close_stray_reviewer(project.repo.clone(), terminal.address.clone()))
}

fn advance(world: &WorldView<'_>, project: &ProjectWorld, review: &ChangeReview, slots: &mut Slots) -> Vec<Intent> {
    let move_on = |step| Intent::advance_review(ReviewMove { review: review.clone(), step });
    if review.state.is_open() {
        let next = match next_of_open(world, project, review) {
            Some(OpenReviewStep::Move(step)) => Some(move_on(step)),
            Some(OpenReviewStep::Start) => start(world, project, review, slots),
            None => None,
        };
        return next.into_iter().collect();
    }
    if let Some(question) = &review.question {
        return vec![move_on(ReviewStep::WithdrawQuestion { why: case_over(question.case) })];
    }
    // One that waits for a person has reported already, so nobody needs to answer it.
    let is_working =
        |reviewer: &TerminalInfo| world.is_terminal_mid_turn(reviewer) && !is_blocked_status(&reviewer.status_state);
    let has_rested = !world.reviewer_of(review).is_some_and(is_working);
    let closing = (review.closed_at.is_none() && has_rested).then(|| move_on(ReviewStep::CloseReviewer));
    let telling = if review.holds_change() { tell(world, project, review, slots) } else { None };
    closing.into_iter().chain(telling).collect()
}

/// What an open review needs next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OpenReviewStep {
    Move(ReviewStep),
    /// A reviewer can start once it has a slot.
    Start,
}

/// Returns what the open `review` needs next, or `None` while it runs or waits, or while a listing that decides it was not
/// freshly read.
pub(crate) fn next_of_open(
    world: &WorldView<'_>,
    project: &ProjectWorld,
    review: &ChangeReview,
) -> Option<OpenReviewStep> {
    let withdrawn = |why, hearing| ReviewStep::End { end: UnreportedEnd::Withdrawn, why, hearing };
    let need = need(world, project, review)?;
    if let Need::Over(why) = need {
        return Some(OpenReviewStep::Move(withdrawn(why, Hearing::NotNeeded)));
    }
    if review.terminal.as_ref().is_some_and(|terminal| world.overlay.killed_terminals.contains(terminal)) {
        // The stall watch stopped the reviewer in this pass, and the next pass reads the stall.
        return None;
    }
    let case = case_of(world, review);
    if world.is_paused(&project.repo, &review.id.change.issue) {
        // The operator closed it, so a resume starts another reviewer and asks nothing.
        let closed = case == Some(ReviewCase::ClosedWithoutReport) && review.question.is_none();
        return closed.then_some(OpenReviewStep::Move(ReviewStep::Restart));
    }
    if let Need::Dropped(why) = need {
        return Some(OpenReviewStep::Move(withdrawn(why, Hearing::Owed)));
    }
    if let Some(question) = &review.question {
        let step = match world.review_answer(question) {
            ReviewAnswer::Skip => {
                ReviewStep::End { end: UnreportedEnd::Skipped, why: "The operator skipped it.", hearing: Hearing::Owed }
            }
            ReviewAnswer::GoOn if question.case.ends_by_itself() => ReviewStep::KeepWaiting(question.case),
            ReviewAnswer::GoOn => ReviewStep::Restart,
            ReviewAnswer::Unanswered if case == Some(question.case) => return None,
            ReviewAnswer::Unanswered | ReviewAnswer::Withdrawn => {
                ReviewStep::WithdrawQuestion { why: case_over(question.case) }
            }
        };
        return Some(OpenReviewStep::Move(step));
    }
    match case {
        Some(case) if review.answered_case == Some(case) => None,
        Some(case) => Some(OpenReviewStep::Move(ReviewStep::Ask(review_inquiry(world, review, case)))),
        None => (review.state == ReviewState::Requested).then_some(OpenReviewStep::Start),
    }
}

/// Whether a change still needs its review.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Need {
    Kept,
    /// The settings no longer ask for it, and the implementing agent waits to hear so.
    Dropped(&'static str),
    /// No agent waits for it any more.
    Over(&'static str),
}

/// Returns whether the change of `review` still needs it, or `None` while the issues or the pull requests were not freshly read.
fn need(world: &WorldView<'_>, project: &ProjectWorld, review: &ChangeReview) -> Option<Need> {
    let change = &review.id.change;
    let open_prs = project.open_prs.as_ref()?;
    let is_current = world.latest_claim_episode(&change.repo, &change.issue) == Some(change.episode);
    let settings = &project.adversarial_review;
    Some(if claimed_issue(project, review)?.is_none() || !is_current {
        Need::Over("The issue closed or lost its claim, so its change needs no review.")
    } else if open_prs.iter().any(|pr| is_of_change(pr, review)) {
        Need::Over("The change has a pull request, so it needs no review before one.")
    } else if !settings.enabled {
        Need::Dropped("The project turned the adversarial review off.")
    } else if review.id.number > settings.reviews.get() {
        Need::Dropped("The project now asks for fewer reviews of each change.")
    } else {
        Need::Kept
    })
}

/// Returns whether `pr` proposes the change of `review`. Another pull request for the same issue does not: `egregore pr open`
/// still asks the implementing agent for its reviews.
pub(crate) fn is_of_change(pr: &OpenPullRequest, review: &ChangeReview) -> bool {
    pr.origin == PullRequestOrigin::SameRepository && pr.head_ref == review.branch
}

/// Returns the issue of `review` while it is claimed. The outer `None` says that the issues were not freshly read.
fn claimed_issue<'a>(project: &'a ProjectWorld, review: &ChangeReview) -> Option<Option<&'a QueuedIssue>> {
    let mut listed = project.issues.as_ref()?.iter();
    Some(listed.find(|issue| issue.issue_id == review.id.change.issue && issue.stage.is_claimed()))
}

/// Returns why the open `review` cannot go on, or `None` when it can.
fn case_of(world: &WorldView<'_>, review: &ChangeReview) -> Option<ReviewCase> {
    if review.state == ReviewState::Requested {
        if review.failed_starts >= FAILED_STARTS {
            return Some(ReviewCase::DidNotStart);
        }
        let Some(entry) = world.chosen_reviewer(review) else { return Some(ReviewCase::NoSlots) };
        return world.cooling_until(&entry).map(|_| ReviewCase::UsageLimit);
    }
    let ran_here = |stalled: &StalledRun| Some(&stalled.run.terminal) == review.terminal.as_ref();
    if world.stalled_reviewers().any(ran_here) {
        return Some(ReviewCase::Stalled);
    }
    match world.reviewer_of(review) {
        None => Some(ReviewCase::ClosedWithoutReport),
        Some(reviewer) => UsageLimitPause::paused(world, reviewer).map(|_| ReviewCase::UsageLimit),
    }
}

fn start(world: &WorldView<'_>, project: &ProjectWorld, review: &ChangeReview, slots: &mut Slots) -> Option<Intent> {
    let issue = claimed_issue(project, review)??;
    let entry = world.chosen_reviewer(review)?;
    slots.take_for_reviewer(world, &project.repo, &entry).ok()?;
    let launch = ReviewLaunch { review: review.clone(), title: issue.title.clone(), entry };
    Some(Intent::launch_reviewer(launch))
}

/// Tells the implementing agent how `review` ended, through a new agent when none is alive.
fn tell(world: &WorldView<'_>, project: &ProjectWorld, review: &ChangeReview, slots: &mut Slots) -> Option<Intent> {
    let change = &review.id.change;
    if let Need::Over(_) = need(world, project, review)? {
        return Some(Intent::advance_review(ReviewMove { review: review.clone(), step: ReviewStep::Settle }));
    }
    if world.is_paused(&change.repo, &change.issue) {
        return None;
    }
    let fingerprint = world.issue_fingerprint(&change.repo, &change.issue)?;
    match slots.hand_over(world, &change.repo, fingerprint, &review.branch, MissingCheckout::Opens)? {
        BranchHandover::Deliver(terminal) => {
            let outcome = ReviewOutcome { review: review.clone(), next: next_after(world, project, review) };
            Some(slots.deliver(world, terminal, MessagePurpose::ReviewOutcome(Box::new(outcome))))
        }
        BranchHandover::Mail(_) => None,
        BranchHandover::Launch(_, entry) => {
            let issue = claimed_issue(project, review)??.clone();
            let plan = DispatchPlan { issue, entry, fingerprint: fingerprint.clone() };
            Some(Intent {
                repo: change.repo.clone(),
                key: None,
                effect: Effect::LaunchAgent(Box::new(LaunchIntent::AfterReview { plan, review: review.id.clone() })),
            })
        }
    }
}

/// Returns the number of the review that follows `review`, or `None` when the reviews of its change have ended.
fn next_after(world: &WorldView<'_>, project: &ProjectWorld, review: &ChangeReview) -> Option<u32> {
    let of_change = world.ledger.change_reviews.iter().filter(|other| other.id.change == review.id.change);
    let reviews: Vec<ChangeReview> = of_change.cloned().collect();
    next_review(&reviews, &project.adversarial_review)
}
