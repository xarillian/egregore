use egregore_factory_rules::adversarial_review::{
    AgentModel, ClaimedChange, FindingAnswer, FindingId, ReportedFinding, ReviewCase, ReviewId, ReviewQuestion,
    ReviewState,
};
use egregore_factory_rules::config::TrackerKind;
use egregore_factory_rules::ports::{
    ChangeReviewStore as _, CommittedChange, IssueId, RepoId, ReviewRequest, UnreportedEnd,
};

use super::SqliteLedger;

fn change(episode: u64) -> ClaimedChange {
    ClaimedChange { repo: RepoId::parse("acme/app").expect("repo"), issue: IssueId::GitHub(7), episode }
}

fn id(number: u32) -> ReviewId {
    ReviewId { change: change(0), number }
}

fn agent(harness: &str, model: &str) -> AgentModel {
    AgentModel { harness: harness.to_owned(), model: Some(model.to_owned()) }
}

fn request(id: ReviewId) -> ReviewRequest {
    ReviewRequest {
        id,
        change: CommittedChange {
            branch: "egregore/issue-7".to_owned(),
            commit: "abc123".to_owned(),
            author: agent("claude", "opus"),
        },
    }
}

fn reported(title: &str) -> ReportedFinding {
    ReportedFinding { title: title.to_owned(), text: "src/lib.rs:4".to_owned() }
}

/// Returns a ledger in which review 1 runs in terminal `t1`.
fn reviewing() -> SqliteLedger {
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    ledger.request_review(&request(id(1)), 10).expect("request");
    ledger.record_reviewer_start(&id(1), &agent("antigravity", "gemini"), "t1", 20).expect("start");
    ledger
}

#[test]
fn a_review_stores_the_harness_and_model_of_its_author_and_its_reviewer() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    ledger.request_review(&request(id(1)), 10).expect("request");
    let requested = ledger.reviews_of(&change(0)).expect("reviews");

    // Execute
    ledger.record_reviewer_start(&id(1), &agent("antigravity", "gemini"), "t1", 20).expect("start");

    // Assert
    let started = ledger.reviews_of(&change(0)).expect("reviews");
    assert_eq!((requested[0].state, &requested[0].reviewer), (ReviewState::Requested, &None));
    assert_eq!((started[0].state, started[0].terminal.as_deref()), (ReviewState::Running, Some("t1")));
    assert_eq!(started[0].author, agent("claude", "opus"));
    assert_eq!(started[0].reviewer, Some(agent("antigravity", "gemini")));
    assert_eq!((started[0].branch.as_str(), started[0].commit.as_str()), ("egregore/issue-7", "abc123"));
}

#[test]
fn only_a_running_review_takes_a_report() {
    // Setup
    let ledger = reviewing();
    ledger.record_report(&id(1), &[reported("Off by one"), reported("No test")], 30).expect("report");

    // Execute
    let again = ledger.record_report(&id(1), &[], 31).expect_err("a second report").to_string();

    // Assert
    let review = ledger.reviews_of(&change(0)).expect("reviews").remove(0);
    let findings: Vec<(String, &str)> =
        review.findings.iter().map(|finding| (finding.id.to_string(), finding.reported.title.as_str())).collect();
    assert!(again.contains("no longer open"), "{again}");
    assert_eq!(review.state, ReviewState::Reported);
    assert_eq!(findings, [("1.1".to_owned(), "Off by one"), ("1.2".to_owned(), "No test")]);
}

#[test]
fn a_later_answer_replaces_the_first_and_an_unknown_finding_takes_none() {
    // Setup
    let ledger = reviewing();
    ledger.record_report(&id(1), &[reported("Off by one")], 30).expect("report");
    let first = FindingId { review: 1, number: 1 };
    ledger.answer_finding(&change(0), first, &FindingAnswer::ActedOn).expect("first answer");
    let declined = FindingAnswer::Declined { reason: "The limit counts from 1.".to_owned() };

    // Execute
    ledger.answer_finding(&change(0), first, &declined).expect("second answer");
    let unknown = ledger.answer_finding(&change(0), FindingId { review: 1, number: 2 }, &declined);

    // Assert
    let review = ledger.reviews_of(&change(0)).expect("reviews").remove(0);
    assert_eq!(review.findings[0].answer, Some(declined));
    assert!(unknown.expect_err("no such finding").to_string().contains("no finding 1.2"));
}

#[test]
fn a_requested_review_is_not_requested_again_until_it_is_withdrawn() {
    // Setup
    let ledger = reviewing();
    let mut later = request(id(1));
    later.change.commit = "def456".to_owned();
    let refused = ledger.request_review(&later, 30).expect_err("an open review").to_string();
    ledger.end_review(&id(1), UnreportedEnd::Withdrawn, 40).expect("withdraw");

    // Execute
    ledger.request_review(&later, 50).expect("request");

    // Assert
    let review = ledger.reviews_of(&change(0)).expect("reviews").remove(0);
    assert!(refused.contains("already requested"), "{refused}");
    assert_eq!((review.state, review.commit.as_str(), review.terminal), (ReviewState::Requested, "def456", None));
}

#[test]
fn a_question_stays_with_its_review_until_it_is_closed_and_a_new_reviewer_clears_its_answer() {
    // Setup
    let ledger = reviewing();
    let question = ReviewQuestion { thread: "thr-1".to_owned(), case: ReviewCase::UsageLimit };
    let read = || {
        let review = ledger.reviews_of(&change(0)).expect("reviews").remove(0);
        (review.question, review.answered_case)
    };
    ledger.record_review_question(&id(1), &question).expect("ask");
    let asked = read();
    ledger.close_review_question(&id(1), Some(ReviewCase::UsageLimit)).expect("answer");
    let answered = read();

    // Execute
    ledger.record_reviewer_start(&id(1), &agent("pi", "kimi"), "t2", 60).expect("start");

    // Assert
    assert_eq!(asked, (Some(question), None));
    assert_eq!(answered, (None, Some(ReviewCase::UsageLimit)));
    assert_eq!(read(), (None, None));
}

#[test]
fn a_restarted_review_has_no_reviewer_no_failed_start_and_no_question() {
    // Setup
    let ledger = reviewing();
    ledger.record_failed_reviewer_start(&id(1)).expect("failed start");
    let question = ReviewQuestion { thread: "thr-1".to_owned(), case: ReviewCase::DidNotStart };
    ledger.record_review_question(&id(1), &question).expect("ask");
    let failed_starts = ledger.reviews_of(&change(0)).expect("reviews")[0].failed_starts;

    // Execute
    ledger.restart_review(&id(1)).expect("restart");

    // Assert
    let review = ledger.reviews_of(&change(0)).expect("reviews").remove(0);
    assert_eq!((failed_starts, review.failed_starts, review.state), (1, 0, ReviewState::Requested));
    assert_eq!((review.reviewer, review.terminal, review.question), (None, None, None));
}

#[test]
fn a_change_is_unfinished_until_each_of_its_reviews_is_delivered_and_its_reviewer_closed() {
    // Setup
    let ledger = reviewing();
    ledger.record_report(&id(1), &[], 30).expect("report");
    ledger.request_review(&request(ReviewId { change: change(1), number: 1 }), 40).expect("the next claim");
    let repo = change(0).repo;
    let unfinished = || {
        let reviews = ledger.unfinished_reviews(&repo, TrackerKind::GitHub).expect("reviews");
        reviews.iter().map(|review| review.id.change.episode).collect::<Vec<_>>()
    };
    let reported = unfinished();
    ledger.record_review_delivery(&id(1), 50).expect("deliver");
    let delivered = unfinished();

    // Execute
    ledger.record_reviewer_closed(&id(1), 60).expect("close");

    // Assert
    let review = ledger.reviews_of(&change(0)).expect("reviews").remove(0);
    assert_eq!((reported, delivered, unfinished()), (vec![0, 1], vec![0, 1], vec![1]));
    assert_eq!((review.delivered_at, review.closed_at), (Some(50), Some(60)));
}
