use super::{ReviewOutcome, reviews_so_far};
use crate::adversarial_review::{
    AgentModel, ChangeReview, ClaimedChange, Finding, FindingAnswer, FindingId, ReportedFinding, ReviewId, ReviewState,
};
use crate::config::{AdversarialReviewConfig, ProjectConfig};
use crate::ports::{IssueId, RepoId};

fn review(state: ReviewState, answers: &[Option<FindingAnswer>]) -> ChangeReview {
    let change =
        ClaimedChange { repo: RepoId::parse("acme/app").expect("repo"), issue: IssueId::GitHub(7), episode: 0 };
    let finding = |(number, answer): (u32, &Option<FindingAnswer>)| Finding {
        id: FindingId { review: 1, number },
        reported: ReportedFinding { title: format!("Finding {number}"), text: "lib.rs:7".to_owned() },
        answer: answer.clone(),
    };
    ChangeReview {
        id: ReviewId { change, number: 1 },
        branch: "egregore/issue-7".to_owned(),
        commit: "abc1234".to_owned(),
        author: AgentModel { harness: "claude".to_owned(), model: None },
        reviewer: Some(AgentModel { harness: "antigravity".to_owned(), model: Some("gemini".to_owned()) }),
        terminal: Some("t1".to_owned()),
        state,
        failed_starts: 0,
        question: None,
        answered_case: None,
        delivered_at: None,
        closed_at: None,
        findings: (1..).zip(answers).map(finding).collect(),
    }
}

fn at_most(reviews: u32) -> AdversarialReviewConfig {
    let manifest = format!("[adversarial_review]\nenabled = true\nreviews = {reviews}\n");
    ProjectConfig::parse(&manifest).expect("manifest").adversarial_review
}

#[test]
fn a_report_with_findings_tells_the_agent_how_to_answer_them_and_what_follows() {
    // Setup
    let report = review(ReviewState::Reported, &[None]);

    // Execute
    let messages = [None, Some(2)].map(|next| ReviewOutcome { review: report.clone(), next }.message());

    // Assert
    let steps = [
        "Once every finding has an answer, rerun the project's verification if you changed anything, and open the pull \
         request with `egregore pr open`.",
        "Once every finding has an answer, commit your changes, run `egregore review request 7` for review 2, and end your \
         turn.",
    ];
    for (message, step) in messages.iter().zip(steps) {
        assert!(message.starts_with("Review 1 of your change for #7 in acme/app is done."), "{message}");
        assert!(message.contains("antigravity/gemini read commit abc1234"), "{message}");
        assert!(message.contains("egregore review answer 7 --finding <id> --acted-on"), "{message}");
        assert!(message.contains(step) && message.contains("## 1.1 Finding 1\n\nlib.rs:7"), "{message}");
    }
}

#[test]
fn a_review_without_findings_tells_the_agent_how_it_ended_and_what_follows() {
    // Setup
    let ended = |state, next| ReviewOutcome { review: review(state, &[]), next };
    let outcomes =
        [ended(ReviewState::Reported, None), ended(ReviewState::Skipped, None), ended(ReviewState::Withdrawn, Some(1))];

    // Execute
    let messages = outcomes.map(|outcome| outcome.message());

    // Assert
    let expected = [
        "antigravity/gemini read commit abc1234 and found no problem. Open the pull request with `egregore pr open`.",
        "The operator skipped it, and with it every later review of this change. Open the pull request with `egregore pr \
         open`.",
        "The project no longer asks for it. Run `egregore review request 7` for review 1, and end your turn.",
    ];
    assert_eq!(messages, expected.map(|said| format!("Review 1 of your change for #7 in acme/app is over. {said}")));
}

#[test]
fn an_agent_that_takes_a_change_over_learns_where_its_reviews_stand() {
    // Setup
    let declined = FindingAnswer::Declined { reason: "It cannot happen.".to_owned() };
    let answered = review(ReviewState::Reported, &[Some(FindingAnswer::ActedOn), Some(declined)]);
    let reviews = [
        (review(ReviewState::Running, &[]), 1),
        (review(ReviewState::Reported, &[None]), 1),
        (answered.clone(), 2),
        (answered, 1),
    ];

    // Execute
    let so_far = reviews.map(|(review, most)| reviews_so_far(&at_most(most), &[review]).expect("reviews"));

    // Assert
    let steps = [
        "Review 1 has no report yet. End your turn, and egregore messages you when the review ends.",
        "Once every finding has an answer, rerun the project's verification",
        "Finish and commit the change. Run `egregore review request 7` for review 2, and end your turn.",
        "The reviews have ended, so finish the change and open its pull request.",
    ];
    for (so_far, step) in so_far.iter().zip(steps) {
        assert!(so_far.next_step.starts_with(step), "{}", so_far.next_step);
    }
    let answers = "### 1.1 Finding 1\n\nAnswer: acted on\n\nlib.rs:7\n\n### 1.2 Finding 2\n\nAnswer: declined: It cannot \
                   happen.\n\nlib.rs:7";
    assert_eq!(so_far[2].findings, answers);
    assert!(so_far[1].findings.contains("Answer: no answer yet"));
}
