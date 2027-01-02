//! What a pass publishes of the pull requests and issues that wait for the operator.

use egregore_contracts::DaemonPollingState;
use egregore_contracts::work::{LinesChanged, OperatorAsk, PullRequestHold, WorkForOperator};
use egregore_factory_rules::ports::{
    ChosenIssues, FeedbackVerdict, HeadCi, IssueAction, IssueChoiceStore as _, IssueId, IssueReadiness,
    IssueTriageGate, LedgerStore as _, PullRequestChanges, RepoId, SentBackBy, SlotGate, Stage, StartChoice,
    StatusSource, StatusVerdict, TriageFeedback, TriageVerdict, TriageVerdictRecord, UndoTime,
};
use egregore_factory_rules::triage::review_rules::CheckConclusion;
use egregore_factory_workflows::daemon::{PassContext, ReadPolicy};

use crate::daemon_loop::driven_with;
use crate::published::Published;
use crate::world::{Factory, Inhibitor, TestResult, lock};

const SIZE: LinesChanged = LinesChanged { added: 1_204, removed: 86 };

fn listed(published: &Published) -> TestResult<Vec<WorkForOperator>> {
    Ok(published.work.for_operator(&ChosenIssues::new(), &PullRequestChanges::new()).ok_or("nothing was published")?)
}

fn listed_ids(published: &Published) -> TestResult<Vec<String>> {
    Ok(listed(published)?.into_iter().map(|work| work.id).collect())
}

/// Stores that triage judged issue `number` to be at `readiness` for `reasons`.
fn judge(factory: &Factory, number: u64, readiness: IssueReadiness, reasons: &[&str]) -> TestResult {
    Ok(factory.ledger.record_triage_verdict(&TriageVerdictRecord {
        repo: factory.app.repo.clone(),
        verdict: TriageVerdict::Issue { number, readiness },
        reasons: reasons.iter().map(|reason| (*reason).to_owned()).collect(),
        classifiers: Vec::new(),
    })?)
}

/// Returns a factory that triages in the queue and sent #42 back.
fn sent_back() -> TestResult<Factory> {
    let mut factory = Factory::new("", "")?;
    factory.app.triage_in_the_queue();
    factory.app.file(42, "Load the manifest");
    factory.app.tracker.change(42, |issue| issue.stage = Stage::UnderSpecified);
    judge(&factory, 42, IssueReadiness::NotReady, &["No criteria", "Two features"])?;
    Ok(factory)
}

fn held_verdict() -> StatusVerdict {
    StatusVerdict {
        state: "failure".to_owned(),
        description: "Requires maintainer review: Classifier held diff".to_owned(),
        source: StatusSource::Forge(Some("github-actions[bot]".to_owned())),
    }
}

/// Stores that review triage held pull request `number` of `repo` for `reasons`.
fn hold(factory: &Factory, repo: &RepoId, number: u64, reasons: &[&str]) -> TestResult {
    Ok(factory.ledger.record_triage_verdict(&TriageVerdictRecord {
        repo: repo.clone(),
        verdict: TriageVerdict::Review {
            number,
            head_sha: "abc1234".to_owned(),
            conclusion: CheckConclusion::ActionRequired,
            description: held_verdict().description,
        },
        reasons: reasons.iter().map(|reason| (*reason).to_owned()).collect(),
        classifiers: Vec::new(),
    })?)
}

/// Passes CI on every open pull request and holds it.
fn hold_all(factory: &Factory) {
    factory.app.forge.finish_ci(&HeadCi::Passed);
    factory.app.forge.show_review_triage(Some(&held_verdict()));
}

/// Returns a factory whose review triage runs in CI and held pull request 7, which names no issue.
fn held() -> TestResult<Factory> {
    let factory = Factory::new("", "[review]\nruns = \"ci\"\n")?;
    factory.app.open_pull_request(7, 41);
    factory.app.rewrite_all("typo", "");
    hold_all(&factory);
    factory.app.forge.measure(Ok(Some(SIZE)));
    Ok(factory)
}

#[test]
fn an_issue_that_triage_sent_back_is_published_with_its_reasons_and_link() -> TestResult {
    // Setup
    let factory = sent_back()?;
    let published = Published::new("ask-issue");

    // Execute
    factory.pass_with(1_000, &published.context())?;

    // Assert
    let [work] = listed(&published)?.try_into().map_err(|listed| format!("one item, got {listed:?}"))?;
    assert_eq!((work.id.as_str(), work.project.as_str(), work.key.as_str()), ("issue:acme/app#42", "acme/app", "#42"));
    assert_eq!((work.title.as_str(), work.ask), ("Load the manifest", OperatorAsk::UnderSpecifiedIssue));
    assert_eq!(work.url.as_deref(), Some("https://tracker.example/acme/app/#42"));
    assert_eq!(work.reasons, ["No criteria", "Two features"]);
    Ok(())
}

#[test]
fn an_issue_that_triage_sent_back_leaves_once_it_is_ready_started_or_closed() -> TestResult {
    for stage in [Stage::Ready, Stage::InProgress, Stage::Closed] {
        // Setup
        let factory = sent_back()?;
        let published = Published::new("ask-left");
        factory.pass_with(1_000, &published.context())?;
        let before = listed_ids(&published)?;
        factory.app.tracker.change(42, |issue| issue.stage = stage);

        // Execute
        factory.pass_with(1_060, &published.context())?;

        // Assert
        assert_eq!((before.len(), listed_ids(&published)?), (1, Vec::new()), "{stage:?}");
    }
    Ok(())
}

#[test]
fn an_issue_that_triage_sent_back_leaves_once_the_operator_removes_or_starts_it() -> TestResult {
    let start = StartChoice { triage: IssueTriageGate::Respected, slots: SlotGate::Respected, at: 1_010 };
    for action in [IssueAction::RemoveFromQueue, IssueAction::Start(start)] {
        // Setup
        let factory = sent_back()?;
        let published = Published::new("ask-answered");
        factory.pass_with(1_000, &published.context())?;
        let before = listed_ids(&published)?;
        let undo = UndoTime { from_ms: 1_010_000, length_ms: 1_000_000 };
        factory.ledger.change_issue(&factory.app.repo, &IssueId::GitHub(42), action, undo)?;

        // Execute: immediate read before the next pass, then after the pass.
        let chosen = factory.ledger.chosen_issues()?;
        let immediate: Vec<String> = published
            .work
            .for_operator(&chosen, &PullRequestChanges::new())
            .ok_or("nothing was published")?
            .into_iter()
            .map(|work| work.id)
            .collect();
        factory.pass_with(1_060, &published.context())?;

        // Assert
        assert_eq!((before.len(), immediate, listed_ids(&published)?), (1, Vec::new(), Vec::new()), "{action:?}");
    }
    Ok(())
}

#[test]
fn an_issue_that_triage_sent_back_is_not_published_while_an_agent_works_on_it() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    let published = Published::new("ask-agent");
    factory.pass_with(1_000, &published.context())?;
    let launched = factory.herdr.launched_issues().len();

    // Execute
    judge(&factory, 42, IssueReadiness::NotReady, &["No criteria"])?;
    factory.app.tracker.change(42, |issue| issue.stage = Stage::UnderSpecified);
    factory.pass_with(1_060, &published.context())?;

    // Assert
    assert_eq!((launched, listed_ids(&published)?), (1, Vec::new()));
    Ok(())
}

#[test]
fn an_under_specified_issue_that_issue_triage_did_not_send_back_is_not_published() -> TestResult {
    // Setup: triage never judged #42, and passed #43 before the spec agent sent it back.
    let mut factory = Factory::new("", "")?;
    factory.app.triage_in_the_queue();
    for number in [42, 43] {
        factory.app.file(number, "Load the manifest");
        factory.app.tracker.change(number, |issue| issue.stage = Stage::UnderSpecified);
    }
    judge(&factory, 43, IssueReadiness::Ready, &[])?;
    let published = Published::new("ask-unjudged");

    // Execute
    factory.pass_with(1_000, &published.context())?;

    // Assert
    assert_eq!(listed_ids(&published)?, Vec::<String>::new());
    Ok(())
}

#[test]
fn an_issue_that_triage_only_commented_on_is_published_while_it_keeps_its_label() -> TestResult {
    // Setup
    let mut factory = Factory::new("", "[triage]\non_fail = \"comment\"\n")?;
    factory.app.triage_in_the_queue();
    factory.app.offer(42, "Load the manifest");
    factory.app.tracker.change(42, |issue| issue.labels.push("egregore:under-specified".to_owned()));
    judge(&factory, 42, IssueReadiness::NotReady, &["No criteria"])?;
    let published = Published::new("ask-comment");

    // Execute
    factory.pass_with(1_000, &published.context())?;
    let labelled = listed_ids(&published)?;
    factory.app.tracker.change(42, |issue| issue.labels.clear());
    factory.pass_with(1_060, &published.context())?;

    // Assert
    assert_eq!((labelled, listed_ids(&published)?), (vec!["issue:acme/app#42".to_owned()], Vec::new()));
    Ok(())
}

/// Returns the feedback with which `by` sent an issue back at `at`.
fn sent_back_by(by: SentBackBy, reasons: &[&str], at: u64) -> TriageFeedback {
    let reasons = reasons.iter().map(|reason| (*reason).to_owned()).collect();
    TriageFeedback { verdict: FeedbackVerdict::SentBack { by, reasons }, at }
}

#[test]
fn the_feedback_of_issue_triage_gives_the_reasons_where_triage_runs_in_ci() -> TestResult {
    for (by, reasons) in [(SentBackBy::IssueTriage, vec!["No criteria".to_owned()]), (SentBackBy::SpecAgent, vec![])] {
        // Setup
        let factory = Factory::new("", "")?;
        factory.app.file(42, "Load the manifest");
        factory.app.tracker.change(42, |issue| issue.stage = Stage::UnderSpecified);
        let feedback = sent_back_by(by, &["No criteria"], 900);
        *lock(&factory.app.tracker.triage_feedback) = Some(Ok(feedback));
        let published = Published::new("ask-feedback");

        // Execute
        factory.pass_with(1_000, &published.context())?;

        // Assert
        let read: Vec<String> = listed(&published)?.into_iter().flat_map(|work| work.reasons).collect();
        assert_eq!(read, reasons, "{by:?}");
    }
    Ok(())
}

#[test]
fn feedback_that_cannot_be_read_is_logged_and_read_again_on_the_next_pass() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    factory.app.tracker.change(42, |issue| issue.stage = Stage::UnderSpecified);
    *lock(&factory.app.tracker.triage_feedback) = Some(Err("HTTP 502".to_owned()));
    let published = Published::new("ask-feedback-down");

    // Execute
    factory.pass_with(1_000, &published.context())?;
    let without = listed_ids(&published)?;
    let feedback = sent_back_by(SentBackBy::IssueTriage, &[], 900);
    *lock(&factory.app.tracker.triage_feedback) = Some(Ok(feedback));
    factory.pass_with(1_060, &published.context())?;

    // Assert
    assert_eq!((without, listed_ids(&published)?), (Vec::new(), vec!["issue:acme/app#42".to_owned()]));
    assert_eq!(factory.log.with("HTTP 502").len(), 1);
    Ok(())
}

#[test]
fn the_tracker_is_asked_for_feedback_once_an_hour_and_its_last_answer_stands_when_it_fails() -> TestResult {
    // Setup
    let factory = Factory::new("", "")?;
    factory.app.file(42, "Load the manifest");
    factory.app.tracker.change(42, |issue| issue.stage = Stage::UnderSpecified);
    let published = Published::new("ask-feedback-again");
    let answer = |answer| *lock(&factory.app.tracker.triage_feedback) = answer;
    let sent_back = |at| Some(Ok(sent_back_by(SentBackBy::IssueTriage, &[], at)));
    let after = |now| -> TestResult<(Vec<String>, usize)> {
        factory.pass_with(now, &published.context())?;
        let revisions = listed(&published)?.into_iter().map(|work| work.revision).collect();
        Ok((revisions, factory.app.tracker.feedback_reads()))
    };

    // Execute
    let without = after(1_000)?;
    answer(sent_back(1_500));
    let within_the_hour = after(4_599)?;
    let first = after(4_600)?;
    answer(sent_back(5_000));
    let kept = after(8_199)?;
    let judged_again = after(8_200)?;
    answer(Some(Err("HTTP 502".to_owned())));
    let failed = after(11_800)?;

    // Assert
    let revision = |at: &str| vec![at.to_owned()];
    assert_eq!([without, within_the_hour], [(Vec::new(), 1), (Vec::new(), 1)]);
    assert_eq!([first, kept], [(revision("1500"), 2), (revision("1500"), 2)]);
    assert_eq!([judged_again, failed], [(revision("5000"), 3), (revision("5000"), 4)]);
    Ok(())
}

#[test]
fn the_newer_of_the_stored_verdict_and_the_comment_counts_where_triage_runs_in_ci() -> TestResult {
    let newer = u64::MAX;
    let written = |by, at| sent_back_by(by, &["Written"], at);
    let passed = |at| TriageFeedback { verdict: FeedbackVerdict::Passed, at };
    for (feedback, reasons) in [
        (written(SentBackBy::IssueTriage, 0), vec!["Stored"]),
        (written(SentBackBy::IssueTriage, newer), vec!["Written"]),
        (written(SentBackBy::SpecAgent, newer), vec![]),
        (passed(0), vec!["Stored"]),
        (passed(newer), vec![]),
    ] {
        // Setup
        let factory = Factory::new("", "")?;
        factory.app.file(42, "Load the manifest");
        factory.app.tracker.change(42, |issue| issue.stage = Stage::UnderSpecified);
        judge(&factory, 42, IssueReadiness::NotReady, &["Stored"])?;
        *lock(&factory.app.tracker.triage_feedback) = Some(Ok(feedback.clone()));
        let published = Published::new("ask-newer");

        // Execute
        factory.pass_with(1_000, &published.context())?;

        // Assert
        let read: Vec<String> = listed(&published)?.into_iter().flat_map(|work| work.reasons).collect();
        assert_eq!(read, reasons, "{feedback:?}");
    }
    Ok(())
}

#[test]
fn a_size_that_the_forge_does_not_say_is_asked_for_once_per_head() -> TestResult {
    // Setup
    let factory = held()?;
    factory.app.forge.measure(Ok(None));
    let published = Published::new("ask-unknown-size");

    // Execute
    for now in [1_000, 1_060] {
        factory.pass_with(now, &published.context())?;
    }

    // Assert
    let asks: Vec<OperatorAsk> = listed(&published)?.iter().map(|work| work.ask).collect();
    assert_eq!(asks, [OperatorAsk::HeldPullRequest { hold: PullRequestHold::ReviewTriage, size: None }]);
    assert_eq!(factory.app.forge.size_reads(), 1);
    Ok(())
}

#[test]
fn a_held_pull_request_is_published_with_its_hold_size_and_link() -> TestResult {
    // Setup
    let factory = held()?;
    let published = Published::new("ask-held");

    // Execute
    factory.pass_with(1_000, &published.context())?;

    // Assert
    let [work] = listed(&published)?.try_into().map_err(|listed| format!("one item, got {listed:?}"))?;
    assert_eq!((work.id.as_str(), work.key.as_str()), ("pull_request:acme/app#7", "#7"));
    assert_eq!(work.ask, OperatorAsk::HeldPullRequest { hold: PullRequestHold::ReviewTriage, size: Some(SIZE) });
    assert_eq!(work.url.as_deref(), Some("https://forge.example/acme/app/pull/7"));
    assert_eq!(work.reasons, ["Requires maintainer review: Classifier held diff"]);
    assert_eq!(work.revision, "abc1234");
    Ok(())
}

#[test]
fn a_hold_whose_status_has_no_text_is_published_without_reasons() -> TestResult {
    // Setup
    let factory = held()?;
    factory.app.forge.show_review_triage(Some(&StatusVerdict { description: String::new(), ..held_verdict() }));
    let published = Published::new("ask-no-reasons");

    // Execute
    factory.pass_with(1_000, &published.context())?;

    // Assert
    let read: Vec<Vec<String>> = listed(&published)?.into_iter().map(|work| work.reasons).collect();
    assert_eq!(read, [Vec::<String>::new()]);
    Ok(())
}

#[test]
fn the_reasons_of_a_stored_verdict_take_the_place_of_the_shortened_status_text() -> TestResult {
    // Setup
    let factory = held()?;
    hold(&factory, &factory.app.repo, 7, &["Classifier held diff", "Touches a guardrail"])?;
    let published = Published::new("ask-reasons");

    // Execute
    factory.pass_with(1_000, &published.context())?;

    // Assert
    let read: Vec<Vec<String>> = listed(&published)?.into_iter().map(|work| work.reasons).collect();
    assert_eq!(read, [["Classifier held diff", "Touches a guardrail"]]);
    Ok(())
}

#[test]
fn a_held_pull_request_leaves_once_it_merges_closes_is_approved_or_gets_a_new_head() -> TestResult {
    type Change = fn(&Factory);
    let changes: [(&str, Change); 4] = [
        ("merged", |factory| factory.app.merge_all(1_030)),
        ("closed", |factory| factory.app.abandon_all(1_030)),
        ("approved", |factory| factory.app.forge.pass_review_triage("github-actions[bot]")),
        ("pushed", |factory| factory.app.forge.push("def5678")),
    ];
    for (change, make) in changes {
        // Setup
        let factory = held()?;
        let published = Published::new("ask-held-left");
        factory.pass_with(1_000, &published.context())?;
        let before = listed_ids(&published)?;
        make(&factory);

        // Execute
        factory.pass_with(1_060, &published.context())?;

        // Assert
        assert_eq!((before.len(), listed_ids(&published)?), (1, Vec::new()), "{change}");
    }
    Ok(())
}

#[test]
fn an_observation_of_a_paused_daemon_drops_a_pull_request_that_merged() -> TestResult {
    // Setup
    let factory = held()?;
    let published = Published::new("ask-paused");
    let mut inhibitor = Inhibitor::default();
    let (mut before, mut after) = (Ok(Vec::new()), Ok(Vec::new()));

    // Execute
    driven_with(&factory, &published.context(), |controller| {
        controller.polling_changed(DaemonPollingState::Paused, &mut inhibitor);
        controller.stand_by();
        before = listed_ids(&published);
        factory.app.merge_all(1_030);
        controller.stand_by();
        after = listed_ids(&published);
    })?;

    // Assert
    assert_eq!((before?, after?), (vec!["pull_request:acme/app#7".to_owned()], Vec::new()));
    Ok(())
}

#[test]
fn the_size_of_a_held_pull_request_is_read_once_per_head_and_again_after_a_failure() -> TestResult {
    // Setup
    let factory = held()?;
    factory.app.forge.measure(Err("HTTP 502"));
    let published = Published::new("ask-size");
    let sizes = || -> TestResult<Vec<OperatorAsk>> { Ok(listed(&published)?.iter().map(|work| work.ask).collect()) };

    // Execute
    factory.pass_with(1_000, &published.context())?;
    let failed = sizes()?;
    factory.app.forge.measure(Ok(Some(SIZE)));
    for now in [1_060, 1_120, 1_180] {
        factory.pass_with(now, &published.context())?;
    }
    let read = (sizes()?, factory.app.forge.size_reads());
    factory.app.forge.push("def5678");
    hold_all(&factory);
    factory.pass_with(1_240, &published.context())?;

    // Assert
    let ask = |size| vec![OperatorAsk::HeldPullRequest { hold: PullRequestHold::ReviewTriage, size }];
    assert_eq!(failed, ask(None));
    assert_eq!(factory.log.with("HTTP 502").len(), 1);
    assert_eq!(read, (ask(Some(SIZE)), 2));
    assert_eq!(factory.app.forge.size_reads(), 3);
    Ok(())
}

#[test]
fn a_project_that_cannot_be_read_in_full_keeps_what_waits_for_the_operator() -> TestResult {
    // Setup
    let factory = held()?;
    let published = Published::new("ask-unread");
    let context = PassContext { policy: ReadPolicy::BestEffort, ..published.context() };
    factory.pass_with(1_000, &context)?;
    factory.app.forge.fail_with(Some("HTTP 502"));

    // Execute
    factory.pass_with(1_060, &context)?;

    // Assert
    assert_eq!(listed_ids(&published)?, ["pull_request:acme/app#7"]);
    Ok(())
}

#[test]
fn a_held_pull_request_is_found_by_its_id_among_several_once_a_pass_published_them() -> TestResult {
    // Setup
    let factory = sent_back()?;
    for number in [12, 9] {
        factory.other().open_pull_request(number, number);
        hold(&factory, &factory.other().repo, number, &["Classifier held diff"])?;
    }
    factory.other().forge.finish_ci(&HeadCi::Passed);
    let published = Published::new("ask-found");
    let ids =
        ["pull_request:acme/other#9", "pull_request:acme/other#12", "pull_request:acme/other#7", "issue:acme/app#42"];
    let find = || ids.map(|id| published.work.held_pull_request(id).map(|held| held.map(|held| held.shown.number)));

    // Execute
    let unread = find();
    factory.pass_with(1_000, &published.context())?;

    // Assert
    assert_eq!(unread, [None; 4]);
    assert_eq!(find(), [Some(Some(9)), Some(Some(12)), Some(None), Some(None)]);
    Ok(())
}

#[test]
fn pull_requests_of_every_project_come_before_issues() -> TestResult {
    // Setup
    let factory = sent_back()?;
    for number in [12, 9] {
        factory.other().open_pull_request(number, number);
        hold(&factory, &factory.other().repo, number, &["Classifier held diff"])?;
    }
    factory.other().forge.finish_ci(&HeadCi::Passed);
    let published = Published::new("ask-order");

    // Execute
    factory.pass_with(1_000, &published.context())?;

    // Assert
    let expected = ["pull_request:acme/other#9", "pull_request:acme/other#12", "issue:acme/app#42"];
    assert_eq!(listed_ids(&published)?, expected);
    Ok(())
}
