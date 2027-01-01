//! What a pull request's `Lints` status makes a pass tell the agent, put before the operator, and merge.

use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

use egregore_factory_rules::config::LintResult;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    BlockingRequest, BoardStore, HeadCi, HoldPost, IssueAnswer, IssueQuestion, Letter, LintHold, Mention,
    OpenIssueQuestion, OpenRequest, ReviewAnswer, ReviewInquiry, SpecOnBoard, StallAnswer, StallQuestion,
};
use egregore_factory_rules::triage::lints::{LintVerdict, lint_report};
use egregore_factory_workflows::daemon::{DaemonDeps, PassContext, run_pass};

use crate::world::{Factory, TestResult, open_for_review_under};

const MANIFEST: &str =
    "[ci]\nmax_repair_attempts = 1\nrepair_delay_minutes = 0\n[review]\nruns = \"ci\"\nauto_merge = \"squash\"\n";
const HEAD: &str = "abc1234";
const CI_TOKEN: &str = "github-actions[bot]";

fn verdict(name: &str, result: LintResult) -> LintVerdict {
    LintVerdict {
        name: name.to_owned(),
        answer: "restates".to_owned(),
        confidence: 0.3,
        passes_at: Some(0.8),
        result,
        instructions: format!("Judge the {name}."),
    }
}

fn two_failed_lints() -> String {
    lint_report(HEAD, &[verdict("comments", LintResult::Fail), verdict("names", LintResult::Fail)])
}

/// Opens a factory whose agent on #42 has opened pull request 7 with passing CI, and returns the agent's name.
fn open_for_review() -> TestResult<(Factory, String)> {
    open_for_review_under(MANIFEST)
}

fn triage_passed(factory: &Factory) {
    factory.app.forge.pass_review_triage(CI_TOKEN);
}

/// Board that keeps the lint holds put on it.
#[derive(Default)]
struct HoldBoard(Mutex<Vec<LintHold>>);

impl HoldBoard {
    /// Runs one pass of `factory` at `now` with this board.
    fn pass(&self, factory: &Factory, now: u64) -> Result<()> {
        let deps = DaemonDeps { board: self, ..factory.deps() };
        run_pass(&factory.config, &factory.projects(), &deps, 14, now, &PassContext::default())?;
        Ok(())
    }

    fn holds(&self) -> Result<Vec<LintHold>> {
        Ok(self.0.lock().map_err(|err| Error::Database(err.to_string()))?.clone())
    }
}

impl BoardStore for HoldBoard {
    fn open_requests(&self) -> Result<Vec<OpenRequest>> {
        Ok(Vec::new())
    }

    fn letters_to(&self, _: &str) -> Result<Vec<Letter>> {
        Ok(Vec::new())
    }

    fn mentions(&self) -> Result<Vec<Mention>> {
        Ok(Vec::new())
    }

    fn post_mention_notice(&self, _: &str, _: &str, _: &str, _: u64) -> Result<()> {
        Ok(())
    }

    fn post_lint_hold(&self, hold: &LintHold, _: u64) -> Result<HoldPost> {
        self.0.lock().map_err(|err| Error::Database(err.to_string()))?.push(hold.clone());
        Ok(HoldPost::Posted)
    }

    fn record_blocking_requests(&self, _: &[BlockingRequest], _: u64) -> Result<()> {
        Ok(())
    }

    fn ask_about_issue(&self, _: &IssueQuestion, _: u64) -> Result<String> {
        Ok("thr-1".to_owned())
    }

    fn open_issue_questions(&self) -> Result<Vec<OpenIssueQuestion>> {
        Ok(Vec::new())
    }

    fn issue_answer(&self, _: &str) -> Result<IssueAnswer> {
        Ok(IssueAnswer::Withdrawn)
    }

    fn ask_about_stall(&self, _: &StallQuestion, _: u64) -> Result<String> {
        Ok("thr-2".to_owned())
    }
    fn stall_answer(&self, _: &str) -> Result<StallAnswer> {
        Ok(StallAnswer::Unanswered)
    }
    fn ask_about_review(&self, _: &ReviewInquiry, _: u64) -> Result<String> {
        Ok("thr-3".to_owned())
    }
    fn review_answer(&self, _: &str) -> Result<ReviewAnswer> {
        Ok(ReviewAnswer::Unanswered)
    }
    fn withdraw_question(&self, _: &str, _: &str, _: u64) -> Result<()> {
        Ok(())
    }

    fn specs_on_board(&self) -> Result<Vec<SpecOnBoard>> {
        Ok(Vec::new())
    }

    fn withdraw_spec(&self, _: &str, _: &str, _: u64) -> Result<()> {
        Ok(())
    }
}

fn asked_to_merge(factory: &Factory) -> bool {
    factory.writes().iter().any(|write| write == "merge_pull_request")
}

#[test]
fn failed_lints_reach_the_running_agent_once_with_what_the_report_says_of_each() -> TestResult {
    // Setup
    let (factory, agent) = open_for_review()?;
    factory.app.forge.comment(CI_TOKEN, &two_failed_lints());
    factory.app.forge.post_lints("failure", "Lints failed: comments, names", CI_TOKEN, 900);
    factory.herdr.turn(&agent, "idle");

    // Execute
    factory.pass(1_060)?;
    let first = factory.herdr.take_sent(&agent);
    factory.pass(1_120)?;
    let second = factory.herdr.take_sent(&agent);

    // Assert
    assert_eq!(first.len(), 1, "{first:?}");
    for said in ["comments", "Judge the comments.", "names", "Judge the names.", "restates", "Confidence: 0.30"] {
        assert!(first[0].contains(said), "{said} missing from {}", first[0]);
    }
    assert!(second.is_empty(), "{second:?}");
    Ok(())
}

#[test]
fn failed_lints_with_no_agent_on_the_branch_launch_one_with_the_report() -> TestResult {
    // Setup
    let (factory, agent) = open_for_review()?;
    factory.herdr.close(&agent);
    factory.app.forge.comment(CI_TOKEN, &two_failed_lints());
    factory.app.forge.post_lints("failure", "Lints failed: comments, names", CI_TOKEN, 900);

    // Execute
    factory.pass(1_060)?;

    // Assert
    let prompts = factory.herdr.prompts();
    let [_implementation, repair] = prompts.as_slice() else { return Err(format!("{prompts:?}").into()) };
    assert!(repair.contains("Judge the comments.") && repair.contains("Judge the names."), "{repair}");
    Ok(())
}

#[test]
fn report_on_another_head_or_by_another_author_is_left_out_of_the_repair() -> TestResult {
    // Setup
    let (factory, agent) = open_for_review()?;
    factory.app.forge.comment(CI_TOKEN, &lint_report("0ld0000", &[verdict("comments", LintResult::Fail)]));
    factory.app.forge.comment("stranger", &two_failed_lints());
    factory.app.forge.post_lints("failure", "Lints failed: comments, names", CI_TOKEN, 900);
    factory.herdr.turn(&agent, "idle");

    // Execute
    factory.pass(1_060)?;

    // Assert
    let sent = factory.herdr.take_sent(&agent);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("egregore lint") && !sent[0].contains("Judge the"), "{}", sent[0]);
    Ok(())
}

#[test]
fn status_anyone_but_ci_posted_starts_no_repair() -> TestResult {
    // Setup
    let (factory, agent) = open_for_review()?;
    factory.app.forge.post_lints("failure", "Lints failed: comments", "stranger", 900);
    factory.herdr.turn(&agent, "idle");

    // Execute
    factory.pass(1_060)?;

    // Assert
    assert_eq!(factory.herdr.take_sent(&agent), Vec::<String>::new());
    Ok(())
}

#[test]
fn held_change_reaches_the_board_once_and_waits_to_merge_until_approval() -> TestResult {
    // Setup
    let (factory, _agent) = open_for_review()?;
    triage_passed(&factory);
    factory.app.forge.comment(CI_TOKEN, &lint_report(HEAD, &[verdict("comments", LintResult::Hold)]));
    factory.app.forge.post_lints("pending", "Held for the operator: comments", CI_TOKEN, 900);

    let board = HoldBoard::default();

    // Execute
    board.pass(&factory, 1_060)?;
    board.pass(&factory, 1_120)?;
    let held = (board.holds()?, asked_to_merge(&factory));
    factory.app.forge.approve_all();
    board.pass(&factory, 1_180)?;

    // Assert
    let (holds, merged_while_held) = held;
    assert_eq!(holds.len(), 1, "{holds:?}");
    assert_eq!(holds[0].pr_number, 7);
    assert_eq!(holds[0].url, "https://forge.example/acme/app/pull/7");
    assert!(holds[0].report.as_deref().is_some_and(|report| report.contains("Judge the comments.")));
    assert!(!merged_while_held);
    assert_eq!(factory.log.with("put on the board").len(), 1);
    assert!(asked_to_merge(&factory), "{:?}", factory.writes());
    Ok(())
}

#[test]
fn lint_hold_stays_recorded_as_blocking_while_ci_repeats_on_its_head() -> TestResult {
    // Setup
    let (factory, _agent) = open_for_review()?;
    triage_passed(&factory);
    factory.app.forge.post_lints("pending", "Held for the operator: comments", CI_TOKEN, 900);
    let before = factory.recorded_blocking().len();

    // Execute
    for (now, ci) in [(1_060, HeadCi::Passed), (1_120, HeadCi::Unfinished), (1_180, HeadCi::Passed)] {
        factory.app.forge.finish_ci(&ci);
        factory.pass(now)?;
    }

    // Assert
    let recorded = factory.recorded_blocking().split_off(before);
    let hold = [BlockingRequest::LintHold { repo: factory.app.repo.clone(), pull_request: 7 }];
    assert_eq!(recorded, [hold.clone(), hold.clone(), hold]);
    Ok(())
}

#[test]
fn warned_lints_let_the_change_merge() -> TestResult {
    // Setup
    let (factory, _agent) = open_for_review()?;
    triage_passed(&factory);
    factory.app.forge.post_lints("success", "Lints pass with warnings: comments", CI_TOKEN, 900);

    // Execute
    factory.pass(1_060)?;

    // Assert
    assert!(asked_to_merge(&factory), "{:?}", factory.writes());
    Ok(())
}

#[test]
fn model_that_could_not_answer_blocks_the_merge_and_starts_nothing() -> TestResult {
    // Setup
    let (factory, agent) = open_for_review()?;
    triage_passed(&factory);
    factory.app.forge.post_lints("failure", "The decision model could not answer: timed out", CI_TOKEN, 900);
    factory.herdr.turn(&agent, "idle");
    let board = HoldBoard::default();

    // Execute
    board.pass(&factory, 1_060)?;
    board.pass(&factory, 1_120)?;

    // Assert
    assert_eq!(factory.herdr.take_sent(&agent), Vec::<String>::new());
    assert!(board.holds()?.is_empty());
    assert!(!asked_to_merge(&factory), "{:?}", factory.writes());
    Ok(())
}

/// A checkout holding one lint, removed when dropped.
struct LintedCheckout(PathBuf);

impl LintedCheckout {
    fn new(name: &str) -> TestResult<Self> {
        let path = std::env::temp_dir().join(format!("egregore-pass-lints-{name}-{}", std::process::id()));
        fs::create_dir_all(path.join(".agents/lints"))?;
        fs::write(
            path.join(".agents/lints/comments.yml"),
            "instructions: Restated?\ncriteria:\n  clean: No.\n  restates: Yes.\nmerges_on: [clean]\n",
        )?;
        Ok(Self(path))
    }
}

impl Drop for LintedCheckout {
    fn drop(&mut self) {
        let removed = fs::remove_dir_all(&self.0);
        assert!(removed.is_ok(), "remove the checkout: {removed:?}");
    }
}

#[test]
fn project_with_lints_waits_for_their_status_before_merging() -> TestResult {
    // Setup
    let checkout = LintedCheckout::new("waits")?;
    let (mut factory, _agent) = open_for_review()?;
    factory.app.path = checkout.0.clone();
    triage_passed(&factory);

    // Execute
    factory.pass(1_060)?;
    let merged_without_a_status = asked_to_merge(&factory);
    factory.app.forge.post_lints("success", "Lints pass", CI_TOKEN, 1_100);
    factory.pass(1_120)?;

    // Assert
    assert!(!merged_without_a_status);
    assert!(asked_to_merge(&factory), "{:?}", factory.writes());
    Ok(())
}

#[test]
fn lints_the_manifest_runs_in_ci_are_waited_for_whatever_this_machine_defaults_to() -> TestResult {
    // Setup
    let checkout = LintedCheckout::new("defaults")?;
    let (mut factory, _agent) = open_for_review_under(&format!("{MANIFEST}[lint]\nrun = \"before\"\n"))?;
    factory.app.path = checkout.0.clone();
    triage_passed(&factory);

    // Execute
    factory.pass(1_060)?;

    // Assert
    assert!(!asked_to_merge(&factory), "{:?}", factory.writes());
    Ok(())
}

#[test]
fn project_without_lints_merges_with_no_status() -> TestResult {
    // Setup
    let (factory, _agent) = open_for_review()?;
    triage_passed(&factory);

    // Execute
    factory.pass(1_060)?;

    // Assert
    assert!(asked_to_merge(&factory), "{:?}", factory.writes());
    Ok(())
}

#[test]
fn failed_lints_use_up_all_repair_attempts_even_when_ci_passes() -> TestResult {
    // Setup
    let manifest =
        "[ci]\nmax_repair_attempts = 2\nrepair_delay_minutes = 0\n[review]\nruns = \"ci\"\nauto_merge = \"squash\"\n";
    let (factory, agent) = open_for_review_under(manifest)?;
    factory.app.forge.comment(CI_TOKEN, &two_failed_lints());
    factory.app.forge.post_lints("failure", "Lints failed: comments, names", CI_TOKEN, 900);

    // Execute
    let mut sent = Vec::new();
    for now in [1_060, 1_120, 1_180] {
        factory.herdr.turn(&agent, "idle");
        factory.pass(now)?;
        sent.push(factory.herdr.take_sent(&agent).len());
    }

    // Assert
    assert_eq!(sent, [1, 1, 0]);
    Ok(())
}
