//! Issues that issue triage leaves to the operator, from the question on the board to its answer.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use egregore_factory_rules::config::ProjectConfig;
use egregore_factory_rules::error::Result;
use egregore_factory_rules::ports::*;
use egregore_factory_rules::triage::IssueTriageOutcome;
use egregore_factory_workflows::daemon::{DaemonDeps, InMemoryMirrorStore, PassContext, run_pass};
use egregore_factory_workflows::triage::issue::{TriagedProject, run_issue_triage};
use egregore_factory_workflows::triage::operator_questions::TriageStores;
use egregore_test_support::git::TempRepo;

use crate::published::Published;
use crate::world::{Factory, TestResult, lock};

const MANIFEST: &str = "[triage]\nthresholds = [\n  { at_least = 0.8, result = \"pass\" },\n  { at_least = 0.4, \
                        result = \"ask\" },\n  { at_least = 0, result = \"fail\" },\n]\n";
const SCOPE: &str =
    "instructions: Is scope bounded?\ncriteria:\n  bounded: Yes.\n  unbounded: No.\nstarts_on: [bounded]\n";
/// Thresholds under which a rule fails what the manifest's thresholds would ask about.
const PASS_OR_FAIL: &str = "thresholds:\n  - {at_least: 0.8, result: pass}\n  - {at_least: 0, result: fail}\n";

/// A decision model that puts 0.6 on the starting answers of an issue whose title starts with `Doubtful`, and 0.95 on
/// those of any other.
struct Judge {
    asked: Arc<AtomicUsize>,
}

impl ClassifierBackend for Judge {
    fn label(&self) -> &str {
        "Judge"
    }

    fn evaluate(&self, request: &ClassificationRequest) -> Result<ClassificationResponse> {
        self.asked.fetch_add(1, Ordering::Relaxed);
        let doubtful = request.state["issue"]["title"].as_str().is_some_and(|title| title.starts_with("Doubtful"));
        let bounded = if doubtful { 0.6 } else { 0.95 };
        let probabilities = BTreeMap::from([("bounded".to_owned(), bounded), ("unbounded".to_owned(), 1.0 - bounded)]);
        let answer = ClassifierAnswer { choice: "bounded".to_owned(), probabilities };
        Ok(ClassificationResponse {
            model: "judge".to_owned(),
            usage: ClassifierUsage::default(),
            answers: request.questions.keys().map(|name| (name.clone(), answer.clone())).collect(),
        })
    }
}

/// A factory that triages issues in the queue with one rule and a [`Judge`].
struct Bench {
    factory: Factory,
    checkout: TempRepo,
    asked: Arc<AtomicUsize>,
}

impl Bench {
    fn new(name: &str) -> TestResult<Self> {
        let mut factory = Factory::new("", MANIFEST)?;
        let checkout = TempRepo::new(name)?;
        checkout.write(".agents/classifiers/issues/scope.yml", SCOPE)?;
        factory.app.path.clone_from(&checkout.path);
        factory.app.triage_in_the_queue();
        Ok(Self { factory, checkout, asked: Arc::default() })
    }

    /// Runs a pass of a daemon that just started, which has only the database to remember by.
    fn pass(&self, now: u64) -> Result<()> {
        self.pass_with(now, &PassContext::default())
    }

    fn pass_with(&self, now: u64, context: &PassContext<'_>) -> Result<()> {
        let mirrors = InMemoryMirrorStore::new();
        let model = |_: &ProjectConfig| -> Result<Option<Box<dyn ClassifierBackend>>> {
            Ok(Some(Box::new(Judge { asked: Arc::clone(&self.asked) })))
        };
        let deps = DaemonDeps { mirrors: &mirrors, decision_model: &model, ..self.factory.deps() };
        run_pass(&self.factory.config, &self.factory.projects(), &deps, 14, now, context).map(drop)
    }

    /// Returns how many times the decision model judged an issue.
    fn judged(&self) -> usize {
        self.asked.load(Ordering::Relaxed)
    }

    /// Returns the threads of the questions the operator has yet to answer.
    fn open_questions(&self) -> Result<Vec<String>> {
        Ok(self.factory.specs.open_issue_questions()?.into_iter().map(|question| question.thread).collect())
    }

    fn launched(&self) -> Vec<Option<String>> {
        self.factory.herdr.launched_issues()
    }

    fn sent_back(&self) -> Vec<String> {
        self.factory.writes().into_iter().filter(|write| write.starts_with("mark_not_ready")).collect()
    }
}

#[test]
fn an_issue_waits_for_the_operator_without_a_slot_and_is_asked_about_once_across_restarts() -> TestResult {
    // Setup
    let bench = Bench::new("ask-once")?;
    bench.factory.app.offer(42, "Doubtful manifest");
    bench.factory.app.offer(43, "Load the manifest");
    bench.factory.app.offer(44, "Save the manifest");

    // Execute
    bench.pass(1_000)?;
    let judged_first = bench.judged();
    bench.pass(1_060)?;
    bench.pass(1_120)?;

    // Assert
    assert_eq!(bench.launched(), [Some("#43".to_owned()), Some("#44".to_owned())], "both slots go to other issues");
    assert_eq!((judged_first, bench.judged()), (3, 3));
    assert_eq!(bench.open_questions()?, ["thr-1"]);
    let waits = bench.factory.ledger.waits(&bench.factory.app.repo)?;
    let waits: Vec<_> = waits.iter().map(|wait| (wait.work.as_str(), wait.condition.as_str())).collect();
    assert_eq!(waits, [("#42", "start_with_operator")]);
    assert_eq!(bench.factory.log.with("asked the operator in thr-1").len(), 1);
    Ok(())
}

#[test]
fn a_verdict_on_an_issue_that_the_operator_removed_meanwhile_is_dropped() -> TestResult {
    // Setup
    let bench = Bench::new("ask-removed")?;
    bench.factory.app.offer(42, "Doubtful manifest");
    let Factory { app, ledger, .. } = &bench.factory;
    // The pass takes the model once it decided to judge the issue.
    let model = |_: &ProjectConfig| -> Result<Option<Box<dyn ClassifierBackend>>> {
        let undo = UndoTime { from_ms: 1_000_000, length_ms: 0 };
        ledger.change_issue(&app.repo, &IssueId::GitHub(42), IssueAction::RemoveFromQueue, undo)?;
        Ok(Some(Box::new(Judge { asked: Arc::clone(&bench.asked) })))
    };
    let deps = DaemonDeps { decision_model: &model, ..bench.factory.deps() };

    // Execute
    run_pass(&bench.factory.config, &bench.factory.projects(), &deps, 14, 1_000, &PassContext::default())?;

    // Assert
    assert_eq!(bench.judged(), 1);
    assert_eq!((bench.open_questions()?, bench.sent_back()), (Vec::new(), Vec::new()));
    assert_eq!(bench.launched(), []);
    Ok(())
}

#[test]
fn an_answer_to_start_launches_the_issue_without_judging_it_again() -> TestResult {
    // Setup
    let bench = Bench::new("ask-start")?;
    bench.factory.app.offer(42, "Doubtful manifest");
    bench.pass(1_000)?;

    // Execute
    bench.factory.specs.answer_issue_question("thr-1", &IssueAnswer::Start)?;
    bench.pass(1_060)?;

    // Assert
    assert_eq!(bench.launched(), [Some("#42".to_owned())]);
    assert_eq!(bench.judged(), 1);
    Ok(())
}

#[test]
fn an_answer_to_send_back_returns_the_issue_with_the_note_and_the_same_text_is_asked_about_when_offered_again()
-> TestResult {
    // Setup
    let bench = Bench::new("ask-send-back")?;
    bench.factory.app.offer(42, "Doubtful manifest");
    bench.pass(1_000)?;

    // Execute
    let note = "Name the file.".to_owned();
    bench.factory.specs.answer_issue_question("thr-1", &IssueAnswer::SendBack { note })?;
    bench.pass(1_060)?;
    let judged = bench.judged();
    bench.pass(1_120)?;

    // Assert
    assert_eq!(bench.sent_back(), ["mark_not_ready #42: The operator sent it back: Name the file."]);
    assert_eq!((judged, bench.judged()), (1, 2));
    assert_eq!(bench.open_questions()?, ["thr-2"]);
    assert_eq!(bench.launched(), []);
    Ok(())
}

#[test]
fn an_issue_that_the_operator_sent_back_waits_for_them_again_only_once_triage_sends_it_back() -> TestResult {
    // Setup
    let bench = Bench::new("ask-inbox")?;
    let published = Published::new("ask-inbox");
    let park = || bench.factory.app.tracker.change(42, |issue| issue.stage = Stage::UnderSpecified);
    let waiting =
        || published.work.for_operator(&Default::default(), &PullRequestChanges::new()).map(|work| work.len());
    bench.factory.app.offer(42, "Doubtful manifest");
    bench.pass(1_000)?;
    bench.factory.specs.answer_issue_question("thr-1", &IssueAnswer::SendBack { note: String::new() })?;
    bench.pass(1_060)?;

    // Execute
    park();
    bench.pass_with(1_120, &published.context())?;
    let after_the_operator = waiting();
    bench.checkout.write(".agents/classifiers/issues/strict.yml", &format!("{SCOPE}{PASS_OR_FAIL}"))?;
    bench.factory.app.tracker.change(42, |issue| issue.stage = Stage::Triage);
    bench.pass(1_180)?;
    park();
    bench.pass_with(1_240, &published.context())?;

    // Assert
    assert_eq!((after_the_operator, waiting()), (Some(0), Some(1)));
    Ok(())
}

#[test]
fn a_changed_issue_loses_its_question_and_is_judged_again_in_the_same_pass() -> TestResult {
    // Setup
    let bench = Bench::new("ask-changed")?;
    bench.factory.app.offer(42, "Doubtful manifest");
    bench.pass(1_000)?;

    // Execute
    bench.factory.app.tracker.change(42, |issue| issue.title = "Load the manifest".to_owned());
    bench.pass(1_060)?;

    // Assert
    assert_eq!(bench.open_questions()?, Vec::<String>::new());
    assert_eq!(bench.factory.specs.issue_answer("thr-1")?, IssueAnswer::Withdrawn);
    assert_eq!(bench.launched(), [Some("#42".to_owned())]);
    Ok(())
}

#[test]
fn a_comment_by_a_person_changes_what_the_question_was_about_and_one_by_a_bot_does_not() -> TestResult {
    // Setup
    let bench = Bench::new("ask-comment")?;
    bench.factory.app.offer(42, "Doubtful manifest");
    bench.pass(1_000)?;
    let comment = |author_kind: CommentAuthorKind| IssueComment {
        author: "ada".to_owned(),
        body: "Read it from the root.".to_owned(),
        created_at: "2026-12-07T00:00:00Z".to_owned(),
        author_kind,
    };

    // Execute
    lock(&bench.factory.app.tracker.comments).push(comment(CommentAuthorKind::Bot));
    bench.pass(1_060)?;
    let after_the_bot = bench.open_questions()?;
    lock(&bench.factory.app.tracker.comments).push(comment(CommentAuthorKind::Human));
    bench.pass(1_120)?;

    // Assert
    assert_eq!(after_the_bot, ["thr-1"]);
    assert_eq!(bench.open_questions()?, ["thr-2"]);
    Ok(())
}

#[test]
fn an_issue_judged_by_hand_after_it_changed_keeps_only_the_new_question() -> TestResult {
    // Setup
    let bench = Bench::new("ask-by-hand")?;
    bench.factory.app.offer(42, "Doubtful manifest");
    bench.pass(1_000)?;
    bench.factory.app.tracker.change(42, |issue| issue.title = "Doubtful manifest and more".to_owned());
    let [app, _] = bench.factory.projects();
    let project = TriagedProject { config: &app.config, path: &bench.checkout.path };
    let judge = Judge { asked: Arc::default() };
    let stores = TriageStores { ledger: &bench.factory.ledger, board: &bench.factory.specs, now_epoch_secs: 1_060 };

    // Execute
    run_issue_triage(app.tracker, Some(&judge), &app.repo, &IssueId::GitHub(42), project, Some(stores))?;

    // Assert
    assert_eq!(bench.factory.specs.issue_answer("thr-1")?, IssueAnswer::Withdrawn);
    assert_eq!(bench.open_questions()?, ["thr-2"]);
    Ok(())
}

#[test]
fn an_answer_that_arrives_after_the_issue_changed_starts_nothing_and_the_operator_is_asked_again() -> TestResult {
    // Setup
    let bench = Bench::new("ask-late")?;
    bench.factory.app.offer(42, "Doubtful manifest");
    bench.pass(1_000)?;

    // Execute
    bench.factory.app.tracker.change(42, |issue| issue.title = "Doubtful manifest and more".to_owned());
    bench.factory.specs.answer_issue_question("thr-1", &IssueAnswer::Start)?;
    bench.pass(1_060)?;

    // Assert
    assert_eq!(bench.launched(), []);
    assert_eq!(bench.open_questions()?, ["thr-2"]);
    Ok(())
}

#[test]
fn a_question_goes_when_its_issue_leaves_the_triage_stage_or_the_listing() -> TestResult {
    // Setup
    let bench = Bench::new("ask-left")?;
    for number in [42, 43] {
        bench.factory.app.offer(number, "Doubtful manifest");
    }
    bench.pass(1_000)?;
    let asked = bench.open_questions()?;

    // Execute
    bench.factory.app.tracker.change(42, |issue| issue.stage = Stage::UnderSpecified);
    bench.factory.app.tracker.remove(43);
    bench.pass(1_060)?;

    // Assert
    assert_eq!(asked, ["thr-1", "thr-2"]);
    assert_eq!(bench.open_questions()?, Vec::<String>::new());
    Ok(())
}

#[test]
fn a_rule_that_fails_an_issue_beats_one_that_asks_and_puts_no_question() -> TestResult {
    // Setup
    let bench = Bench::new("ask-fail")?;
    bench.checkout.write(".agents/classifiers/issues/strict.yml", &format!("{SCOPE}{PASS_OR_FAIL}"))?;
    bench.factory.app.offer(42, "Doubtful manifest");

    // Execute
    bench.pass(1_000)?;

    // Assert
    assert_eq!(bench.open_questions()?, Vec::<String>::new());
    let sent_back = bench.sent_back();
    assert_eq!(sent_back.len(), 1, "{sent_back:?}");
    assert!(sent_back[0].contains("scope:") && sent_back[0].contains("strict:"), "{sent_back:?}");
    Ok(())
}

#[test]
fn an_issue_that_passes_is_told_so_only_when_its_last_feedback_sent_it_back() -> TestResult {
    let sent_back = FeedbackVerdict::SentBack { by: SentBackBy::IssueTriage, reasons: vec!["No criteria".to_owned()] };
    for (last, note) in [
        (None, "no note"),
        (Some(FeedbackVerdict::Passed), "no note"),
        (Some(sent_back), "Issue triage passed this issue."),
    ] {
        // Setup
        let bench = Bench::new("pass-note")?;
        bench.factory.app.offer(42, "Load the manifest");
        *lock(&bench.factory.app.tracker.triage_feedback) = last.map(|verdict| Ok(TriageFeedback { verdict, at: 900 }));
        let [app, _] = bench.factory.projects();
        let project = TriagedProject { config: &app.config, path: &bench.checkout.path };
        let judge = Judge { asked: Arc::default() };

        // Execute
        run_issue_triage(app.tracker, Some(&judge), &app.repo, &IssueId::GitHub(42), project, None)?;

        // Assert
        let passed: Vec<String> =
            bench.factory.writes().into_iter().filter(|write| write.starts_with("mark_ready")).collect();
        assert_eq!(passed, [format!("mark_ready #42: {note}")]);
    }
    Ok(())
}

#[test]
fn a_triage_with_no_board_sends_the_issue_back_for_the_operator_to_decide() -> TestResult {
    // Setup
    let bench = Bench::new("ask-ci")?;
    bench.factory.app.offer(42, "Doubtful manifest");
    let [app, _] = bench.factory.projects();
    let project = TriagedProject { config: &app.config, path: &bench.checkout.path };
    let judge = Judge { asked: Arc::default() };

    // Execute
    let outcome = run_issue_triage(app.tracker, Some(&judge), &app.repo, &IssueId::GitHub(42), project, None)?;

    // Assert
    let IssueTriageOutcome::NotReady(reasons) = outcome else { return Err(format!("{outcome:?}").into()) };
    assert!(reasons.iter().any(|reason| reason.contains("The operator has to decide")), "{reasons:?}");
    assert_eq!(bench.sent_back().len(), 1);
    Ok(())
}
