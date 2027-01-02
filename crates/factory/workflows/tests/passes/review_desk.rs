//! What `egregore review` and `egregore pr open` store and tell an agent, on the ledger that the passes read.

use egregore_factory_rules::adversarial_review::{AgentModel, FindingAnswer, FindingId, ReviewState};
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::{CommittedChange, IssueId};
use egregore_factory_workflows::change_review::{PullRequestReviews, ReviewDesk};

use crate::adversarial_review::{ANTIGRAVITY, Reviewing};
use crate::world::{Factory, TestResult};

const REPORT: &str = "## The empty manifest panics\n\nIn lib.rs:7.\n\n## No test\n\nIn lib.rs:9.\n";
const END_TURN: &str = "End your turn: egregore messages you when the review ends.";

/// Has `work` done at the desk for the change of #42, while `open` is the pull request on its branch.
fn at_desk<T>(factory: &Factory, open: Option<u64>, work: impl FnOnce(&ReviewDesk<'_>) -> Result<T>) -> Result<T> {
    work(&ReviewDesk {
        repo: &factory.app.repo,
        issue: &IssueId::GitLab(42),
        ledger: &factory.ledger,
        log: &factory.log,
        settings: &factory.app.config.adversarial_review,
        open_pull_request: &|_| Ok(open),
    })
}

fn request(reviewing: &Reviewing, open: Option<u64>) -> Result<String> {
    let committed = CommittedChange {
        branch: "egregore/issue-42".to_owned(),
        commit: "c1".to_owned(),
        author: AgentModel { harness: "claude".to_owned(), model: None },
    };
    at_desk(&reviewing.factory, open, |desk| desk.request(|| Ok(committed), reviewing.now))
}

fn submit(reviewing: &Reviewing, terminal: &str, report: Option<&str>) -> Result<String> {
    at_desk(&reviewing.factory, None, |desk| desk.submit(terminal, report, reviewing.now))
}

fn answer(reviewing: &Reviewing, number: u32, answer: &FindingAnswer, open: Option<u64>) -> Result<String> {
    at_desk(&reviewing.factory, open, |desk| desk.answer(FindingId { review: 1, number }, answer))
}

/// Returns what the pull request still waits for, or `None` once the reviews have ended.
fn missing(reviewing: &Reviewing) -> TestResult<Option<String>> {
    Ok(match at_desk(&reviewing.factory, None, |desk| desk.for_pull_request())? {
        PullRequestReviews::Open { missing } => Some(missing),
        PullRequestReviews::Ended { .. } => None,
    })
}

fn refusal(outcome: Result<String>) -> TestResult<String> {
    match outcome {
        Ok(told) => Err(format!("accepted: {told}").into()),
        Err(refused) => Ok(refused.to_string()),
    }
}

/// Returns a factory whose first of `reviews` reviews was requested at the desk and runs in the returned terminal.
fn under_review(reviews: u32) -> TestResult<(Reviewing, String)> {
    let mut reviewing = Reviewing::new(ANTIGRAVITY, reviews)?;
    request(&reviewing, None)?;
    reviewing.factory.herdr.turn(&reviewing.author, "done");
    reviewing.pass()?;
    let terminal = reviewing.reviews()?.remove(0).terminal.ok_or("no reviewer started")?;
    Ok((reviewing, terminal))
}

#[test]
fn a_request_stores_one_review_of_the_commit_and_a_second_request_stores_none() -> TestResult {
    // Setup
    let reviewing = Reviewing::new(ANTIGRAVITY, 1)?;

    // Execute
    let told = [request(&reviewing, None)?, request(&reviewing, None)?];

    // Assert
    let expected = [
        format!("Requested review 1 of #42 at commit c1. {END_TURN}"),
        format!("Review 1 of #42 is already open, so this request stored nothing. {END_TURN}"),
    ];
    assert_eq!(told, expected);
    let stored: Vec<(String, ReviewState)> =
        reviewing.reviews()?.into_iter().map(|review| (review.commit, review.state)).collect();
    assert_eq!(stored, [("c1".to_owned(), ReviewState::Requested)]);
    assert_eq!(reviewing.factory.log.with("commit c1").len(), 1);
    Ok(())
}

#[test]
fn a_request_is_refused_with_the_step_off_or_a_pull_request_open() -> TestResult {
    // Setup
    let on = Reviewing::new(ANTIGRAVITY, 1)?;
    let mut off = Reviewing::new(ANTIGRAVITY, 1)?;
    off.factory.app.config.adversarial_review.enabled = false;

    // Execute
    let refusals = [refusal(request(&off, None))?, refusal(request(&on, Some(9)))?];

    // Assert
    assert!(refusals[0].contains("this project has no adversarial review"), "{}", refusals[0]);
    assert!(refusals[1].contains("#42 has pull request #9"), "{}", refusals[1]);
    assert!(on.reviews()?.is_empty() && off.reviews()?.is_empty());
    Ok(())
}

#[test]
fn only_the_reviewer_of_the_open_review_can_submit_its_report() -> TestResult {
    // Setup
    let (reviewing, terminal) = under_review(1)?;

    // Execute
    let from_another = refusal(submit(&reviewing, "t-another", Some(REPORT)))?;
    let told = submit(&reviewing, &terminal, Some(REPORT))?;
    let again = refusal(submit(&reviewing, &terminal, None))?;

    // Assert
    assert_eq!(told, "Stored review 1 of #42 with 2 findings. Stop here: egregore closes this terminal.");
    for refused in [from_another, again] {
        assert!(refused.contains("the review of #42 is no longer open"), "{refused}");
    }
    assert_eq!(reviewing.reviews()?[0].findings.len(), 2);
    assert_eq!(reviewing.factory.log.with("2 findings").len(), 1);
    Ok(())
}

#[test]
fn each_answer_tells_the_agent_what_is_left_to_do() -> TestResult {
    // Setup
    let (reviewing, terminal) = under_review(2)?;
    submit(&reviewing, &terminal, Some(REPORT))?;
    let declined = FindingAnswer::Declined { reason: "The parser has a test.".to_owned() };

    // Execute
    let told = [answer(&reviewing, 1, &FindingAnswer::ActedOn, None)?, answer(&reviewing, 2, &declined, None)?];

    // Assert
    let expected = [
        "Stored your answer to finding 1.1. Answer the rest too: 1.2.",
        "Stored your answer to finding 1.2. Every finding has an answer now, so commit your changes, run `egregore review \
         request 42` for review 2, and end your turn.",
    ];
    assert_eq!(told, expected);
    let stored: Vec<Option<FindingAnswer>> =
        reviewing.reviews()?.remove(0).findings.into_iter().map(|finding| finding.answer).collect();
    assert_eq!(stored, [Some(FindingAnswer::ActedOn), Some(declined)]);
    assert_eq!(reviewing.factory.log.with("The parser has a test.").len(), 1);
    Ok(())
}

#[test]
fn an_answer_without_a_reason_to_an_unknown_finding_or_after_the_pull_request_opened_is_refused() -> TestResult {
    // Setup
    let (reviewing, terminal) = under_review(1)?;
    submit(&reviewing, &terminal, Some(REPORT))?;
    answer(&reviewing, 1, &FindingAnswer::ActedOn, None)?;
    let without_reason = FindingAnswer::Declined { reason: " ".to_owned() };

    // Execute
    let refusals = [
        refusal(answer(&reviewing, 2, &without_reason, None))?,
        refusal(answer(&reviewing, 3, &FindingAnswer::ActedOn, None))?,
        refusal(answer(&reviewing, 1, &FindingAnswer::ActedOn, Some(9)))?,
    ];

    // Assert
    let reasons = ["--declined needs a reason", "have no finding 1.3", "the answer that pull request #9 shows"];
    for (refused, reason) in refusals.iter().zip(reasons) {
        assert!(refused.contains(reason), "{reason} in {refused}");
    }
    Ok(())
}

#[test]
fn the_pull_request_waits_for_the_request_the_report_and_the_answers() -> TestResult {
    // Setup
    let unrequested = Reviewing::new(ANTIGRAVITY, 1)?;
    let (reviewing, terminal) = under_review(1)?;

    // Execute
    let mut waits = vec![missing(&unrequested)?, missing(&reviewing)?];
    submit(&reviewing, &terminal, Some(REPORT))?;
    waits.push(missing(&reviewing)?);
    for number in [1, 2] {
        answer(&reviewing, number, &FindingAnswer::ActedOn, None)?;
    }
    let ended = missing(&reviewing)?;

    // Assert
    let steps = [
        "Run `egregore review request 42` for review 1, and end your turn.",
        END_TURN,
        "Answer each with `egregore review answer 42 --finding <id>`.",
    ];
    for (wait, step) in waits.iter().zip(steps) {
        assert!(wait.as_ref().is_some_and(|wait| wait.ends_with(step)), "{step} in {wait:?}");
    }
    assert_eq!(ended, None);
    Ok(())
}

#[test]
fn a_pull_request_waits_for_no_review_with_the_step_off() -> TestResult {
    // Setup
    let mut reviewing = Reviewing::new(ANTIGRAVITY, 1)?;
    reviewing.factory.app.config.adversarial_review.enabled = false;

    // Execute
    let reviews = at_desk(&reviewing.factory, None, |desk| desk.for_pull_request())?;

    // Assert
    assert_eq!(reviews, PullRequestReviews::Ended { section: None });
    Ok(())
}

#[test]
fn the_implementing_agent_is_told_to_request_a_review_only_with_the_step_on() -> TestResult {
    let told_to_request = |manifest| -> TestResult<bool> {
        // Setup
        let factory = Factory::new(ANTIGRAVITY, manifest)?;
        factory.app.file(42, "Load the manifest");

        // Execute
        factory.pass(1_000)?;

        // Assert
        Ok(factory.herdr.prompts().iter().any(|prompt| prompt.contains("egregore review request 42")))
    };

    assert!(told_to_request("[adversarial_review]\nenabled = true\n")?);
    assert!(!told_to_request("")?);
    Ok(())
}
