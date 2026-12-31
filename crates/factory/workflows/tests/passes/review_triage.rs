//! Review triage that the daemon runs, for a project that has no review workflow.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use egregore_factory_rules::config::{ForgeKind, ProjectConfig};
use egregore_factory_rules::diff::ChangeDiff;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::*;
use egregore_factory_rules::triage::review_rules::HoldReason;
use egregore_factory_workflows::daemon::{DaemonDeps, PassContext, ReviewTools, run_pass};
use egregore_factory_workflows::status::collect_status;

use crate::world::{AutoMerge, Factory, TestResult, open_for_review_under, project_lines, red};

const MANIFEST: &str = "[review]\nauto_merge = \"squash\"\n";
const HEAD: &str = "abc1234";
const MAINTAINER: &str = "acme";
const SERVITOR: &str = "egregore-servitor[bot]";
const PASSED: &str = "May merge on its own";
const MISSING_KEY: &str = "TYPESAFE_API_KEY is not set: add it to secrets.env";
const HELD: &str = "Requires maintainer review: Classifier held diff";

/// What the decision model answers about a change.
#[derive(Debug, Clone, Copy)]
enum Answer {
    Passes,
    Holds,
    Fails,
    /// The daemon cannot make the model.
    LacksItsKey,
}

/// The daemon's tools for review triage: a clone of the default branch's rules, git, and a model that counts what it is
/// asked.
struct Bench {
    clones: PathBuf,
    answer: Mutex<Answer>,
    asked: Arc<AtomicUsize>,
}

impl Bench {
    fn new(name: &str, answer: Answer) -> TestResult<Self> {
        let clones = std::env::temp_dir().join(format!("egregore-pass-review-{name}-{}", std::process::id()));
        let agents = clones.join("acme__app/.agents");
        fs::create_dir_all(agents.join("classifiers/review"))?;
        fs::write(agents.join("egregore.toml"), "[tracker]\nkind = \"gitlab\"\n")?;
        fs::write(
            agents.join("classifiers/review/diff.yml"),
            "instructions: Same intent?\ncriteria:\n  same: Yes.\n  other: No.\nmerges_on: [same]\n",
        )?;
        Ok(Self { clones, answer: Mutex::new(answer), asked: Arc::default() })
    }

    fn answer_with(&self, answer: Answer) {
        *self.answer.lock().unwrap_or_else(PoisonError::into_inner) = answer;
    }

    fn asked(&self) -> usize {
        self.asked.load(Ordering::Relaxed)
    }

    fn pass(&self, factory: &Factory, now: u64) -> Result<()> {
        let answer = *self.answer.lock().unwrap_or_else(PoisonError::into_inner);
        let model = |_: &ProjectConfig| -> Result<Option<Box<dyn ClassifierBackend>>> {
            if matches!(answer, Answer::LacksItsKey) {
                return Err(Error::Config(MISSING_KEY.to_owned()));
            }
            Ok(Some(Box::new(CountingModel { answer, asked: Arc::clone(&self.asked) })))
        };
        let git = |_: ForgeKind| -> Box<dyn GitInspector> { Box::new(OneChange) };
        let review = ReviewTools { clones: &self.clones, git: &git, rules: &NoRules };
        let deps = DaemonDeps { decision_model: &model, review: Some(review), ..factory.deps() };
        run_pass(&factory.config, &factory.projects(), &deps, 14, now, &PassContext::default()).map(drop)
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        let removed = fs::remove_dir_all(&self.clones);
        assert!(removed.is_ok(), "remove the clones: {removed:?}");
    }
}

struct CountingModel {
    answer: Answer,
    asked: Arc<AtomicUsize>,
}

impl ClassifierBackend for CountingModel {
    fn label(&self) -> &str {
        "counting"
    }

    fn evaluate(&self, _: &ClassificationRequest) -> Result<ClassificationResponse> {
        self.asked.fetch_add(1, Ordering::Relaxed);
        let choice = match self.answer {
            Answer::Passes => "same",
            Answer::Holds => "other",
            Answer::Fails | Answer::LacksItsKey => return Err(Error::Classifier("the model is down".to_owned())),
        };
        let answer =
            ClassifierAnswer { choice: choice.to_owned(), probabilities: BTreeMap::from([(choice.to_owned(), 1.0)]) };
        Ok(ClassificationResponse {
            model: "counting".to_owned(),
            usage: ClassifierUsage::default(),
            answers: BTreeMap::from([("diff".to_owned(), answer)]),
        })
    }
}

/// Git in which every pull request changes one source file.
struct OneChange;

impl GitInspector for OneChange {
    fn check_out_tip(&self, _: &Path, _: &Path, _: &str, _: &str) -> Result<()> {
        Ok(())
    }

    fn fetch_pr_refs(&self, _: &Path, _: &str, _: u64) -> Result<()> {
        Ok(())
    }

    fn merge_base(&self, _: &Path, base: &str, _: &str) -> Result<String> {
        Ok(base.to_owned())
    }

    fn changed_paths(&self, _: &Path, _: &str, _: &str) -> Result<Vec<PathBuf>> {
        Ok(vec![PathBuf::from("src/lib.rs")])
    }

    fn commit_messages(&self, _: &Path, _: &str, _: &str) -> Result<Vec<CommitMessage>> {
        Ok(Vec::new())
    }

    fn diff(&self, _: &Path, _: &str, _: &str) -> Result<ChangeDiff> {
        Ok(ChangeDiff { authored: "+pub fn ok() {}\n".to_owned(), generated: Vec::new() })
    }

    fn working_tree_diff(&self, _: &Path, _: &str) -> Result<ChangeDiff> {
        Err(Error::Git("the daemon judges no working tree".to_owned()))
    }

    fn snapshot_working_tree(&self, _: &Path) -> Result<String> {
        Err(Error::Git("the daemon judges no working tree".to_owned()))
    }
}

struct NoRules;

impl RuleRunner for NoRules {
    fn run_review_rules(&self, _: &Path, _: &[String], _: &str, _: &str) -> Result<Vec<HoldReason>> {
        Ok(Vec::new())
    }
}

/// Opens a factory where pull request 7 closes #42, its CI passed, and the servitor can post statuses.
fn open_for_review() -> TestResult<Factory> {
    let factory = Factory::new("", MANIFEST)?;
    factory.app.file(42, "Load the manifest");
    factory.app.open_pull_request(7, 42);
    factory.app.forge.finish_ci(&HeadCi::Passed);
    factory.app.forge.take_statuses(Ok(SERVITOR));
    Ok(factory)
}

fn merges_asked(factory: &Factory) -> usize {
    factory.writes().iter().filter(|write| *write == "merge_pull_request").count()
}

fn posts(factory: &Factory) -> usize {
    factory.writes().iter().filter(|write| *write == "create_commit_status").count()
}

/// Returns the outcome and description of the verdict stored for pull request 7 at `head_sha`.
fn stored(factory: &Factory, head_sha: &str) -> Result<Option<(bool, String)>> {
    let verdicts = factory.ledger.review_verdicts(&factory.app.repo)?;
    let verdict = verdicts.get(&(7, head_sha.to_owned())).map(|stored| stored.status().verdict);
    Ok(verdict.map(|verdict| (verdict.passed(), verdict.description)))
}

fn shown(factory: &Factory) -> Option<(String, String, StatusSource)> {
    factory.app.forge.shown_review_triage(7)
}

fn posted_by_servitor(state: &str, description: &str) -> Option<(String, String, StatusSource)> {
    Some((state.to_owned(), description.to_owned(), StatusSource::Forge(Some(SERVITOR.to_owned()))))
}

#[test]
fn a_project_without_a_workflow_gets_a_stored_verdict_a_status_and_then_a_merge() -> TestResult {
    // Setup
    let factory = open_for_review()?;
    let bench = Bench::new("merge", Answer::Passes)?;

    // Execute
    bench.pass(&factory, 1_000)?;
    let after_judging = (stored(&factory, HEAD)?, merges_asked(&factory));
    bench.pass(&factory, 1_060)?;

    // Assert
    assert_eq!(after_judging, (Some((true, PASSED.to_owned())), 0));
    assert_eq!(shown(&factory), posted_by_servitor("success", PASSED));
    assert_eq!(merges_asked(&factory), 1, "{:?}", factory.writes());
    Ok(())
}

#[test]
fn a_project_with_lints_and_no_workflow_merges_without_a_lints_status() -> TestResult {
    // Setup
    let mut factory = open_for_review()?;
    let bench = Bench::new("lints", Answer::Passes)?;
    factory.app.path = bench.clones.join("checkout");
    fs::create_dir_all(factory.app.path.join(".agents/lints"))?;
    fs::write(
        factory.app.path.join(".agents/lints/comments.yml"),
        "instructions: Restated?\ncriteria:\n  clean: No.\n  restates: Yes.\nmerges_on: [clean]\n",
    )?;

    // Execute
    bench.pass(&factory, 1_000)?;
    bench.pass(&factory, 1_060)?;

    // Assert
    assert_eq!(merges_asked(&factory), 1, "{:?}", factory.writes());
    Ok(())
}

#[test]
fn a_passing_status_from_someone_else_merges_nothing_and_gives_way_to_the_stored_hold() -> TestResult {
    // Setup
    let factory = open_for_review()?;
    let bench = Bench::new("forged", Answer::Holds)?;
    let forged = StatusVerdict {
        state: "success".to_owned(),
        description: PASSED.to_owned(),
        source: StatusSource::Forge(Some("github-actions[bot]".to_owned())),
    };
    factory.app.forge.finish_ci(&HeadCi::Unfinished);
    factory.app.forge.show_review_triage(Some(&forged));

    // Execute
    bench.pass(&factory, 1_000)?;
    let unjudged = (bench.asked(), merges_asked(&factory));
    factory.app.forge.finish_ci(&HeadCi::Passed);
    bench.pass(&factory, 1_060)?;
    factory.app.forge.show_review_triage(Some(&forged));
    bench.pass(&factory, 1_120)?;

    // Assert
    assert_eq!(unjudged, (0, 0));
    assert_eq!(shown(&factory), posted_by_servitor("failure", HELD));
    assert_eq!(merges_asked(&factory), 0, "{:?}", factory.writes());
    Ok(())
}

#[test]
fn an_unresolved_thread_holds_the_merge_when_the_verdict_never_reached_the_forge() -> TestResult {
    // Setup
    let factory = open_for_review()?;
    let bench = Bench::new("threads", Answer::Passes)?;
    factory.app.forge.take_statuses(Err("HTTP 403"));
    factory.app.forge.open_unlisted_thread(7);

    // Execute
    bench.pass(&factory, 1_000)?;
    bench.pass(&factory, 1_060)?;
    let while_unresolved = merges_asked(&factory);
    factory.app.forge.resolve_unlisted_threads();
    bench.pass(&factory, 1_120)?;

    // Assert
    assert_eq!(while_unresolved, 0, "{:?}", factory.writes());
    assert_eq!(merges_asked(&factory), 1, "{:?}", factory.writes());
    Ok(())
}

#[test]
fn a_head_is_judged_once_and_a_new_head_is_judged_again() -> TestResult {
    // Setup
    let factory = open_for_review()?;
    let bench = Bench::new("once", Answer::Holds)?;

    // Execute
    bench.pass(&factory, 1_000)?;
    bench.pass(&factory, 1_060)?;
    let after_two_passes = (bench.asked(), posts(&factory));
    factory.app.forge.push("def5678");
    bench.pass(&factory, 1_120)?;
    let before_ci = bench.asked();
    factory.app.forge.finish_ci(&HeadCi::Passed);
    bench.pass(&factory, 1_180)?;

    // Assert
    assert_eq!(after_two_passes, (1, 1));
    assert_eq!(before_ci, 1, "CI has not passed on the new head");
    assert_eq!(bench.asked(), 2);
    assert_eq!(stored(&factory, "def5678")?, Some((false, HELD.to_owned())));
    Ok(())
}

#[test]
fn the_maintainers_approval_after_a_hold_passes_the_head_without_the_model_even_on_failed_ci() -> TestResult {
    // Setup
    let factory = open_for_review()?;
    let bench = Bench::new("approval", Answer::Holds)?;
    bench.pass(&factory, 1_000)?;
    factory.app.forge.finish_ci(&red());

    // Execute
    factory.app.forge.review_as("mallory", HEAD);
    bench.pass(&factory, 1_060)?;
    let after_a_stranger = stored(&factory, HEAD)?;
    factory.app.forge.review_as(MAINTAINER, HEAD);
    bench.pass(&factory, 1_120)?;

    // Assert
    assert_eq!(after_a_stranger, Some((false, HELD.to_owned())));
    let (passed, description) = stored(&factory, HEAD)?.ok_or("no verdict")?;
    assert!(passed, "{description}");
    assert_eq!(shown(&factory), posted_by_servitor("success", &description));
    assert_eq!(bench.asked(), 1);
    Ok(())
}

#[test]
fn a_change_that_the_operator_approved_in_the_window_merges_once_triage_read_the_review() -> TestResult {
    // Setup
    let factory = open_for_review()?;
    let bench = Bench::new("window-approval", Answer::Holds)?;
    bench.pass(&factory, 1_000)?;
    bench.pass(&factory, 1_030)?;
    let shown = ShownPullRequest {
        repo: factory.app.repo.clone(),
        number: 7,
        head_sha: HEAD.to_owned(),
        issue: Some(IssueId::GitLab(42)),
    };
    let undo = UndoTime { from_ms: 1_031_000, length_ms: 0 };

    // Execute
    let change = factory.ledger.change_pull_request(&shown, PullRequestAction::Approve, undo)?;
    bench.pass(&factory, 1_035)?;
    let while_undoable = merges_asked(&factory);
    factory.ledger.take_up_pull_request_change(change.id)?;
    factory.app.forge.review_as(MAINTAINER, HEAD);
    factory.ledger.conclude_pull_request_change(change.id, 1_040)?;
    for now in [1_060, 1_120] {
        bench.pass(&factory, now)?;
    }

    // Assert
    assert_eq!((while_undoable, merges_asked(&factory)), (0, 1), "{:?}", factory.writes());
    assert_eq!(stored(&factory, HEAD)?.map(|(passed, _)| passed), Some(true));
    Ok(())
}

#[test]
fn a_fork_head_is_judged_after_the_maintainers_label_and_after_nobody_elses() -> TestResult {
    // Setup
    let factory = open_for_review()?;
    let bench = Bench::new("fork", Answer::Passes)?;
    factory.app.forge.open_from_fork();

    // Execute
    bench.pass(&factory, 1_000)?;
    let (_, hold) = stored(&factory, HEAD)?.ok_or("no verdict")?;
    factory.app.forge.label_all("egregore:review", "mallory");
    bench.pass(&factory, 1_060)?;
    let after_a_stranger = (bench.asked(), stored(&factory, HEAD)?.map(|(passed, _)| passed));
    factory.app.forge.label_all("egregore:review", MAINTAINER);
    bench.pass(&factory, 1_120)?;

    // Assert
    assert_eq!(after_a_stranger, (0, Some(false)));
    assert!(hold.contains("add the `egregore:review` label"), "{hold}");
    assert_eq!(bench.asked(), 1);
    assert_eq!(stored(&factory, HEAD)?, Some((true, PASSED.to_owned())));
    Ok(())
}

#[test]
fn the_fork_label_releases_no_head_that_another_rule_holds() -> TestResult {
    // Setup
    let factory = open_for_review()?;
    let bench = Bench::new("label", Answer::Holds)?;
    bench.pass(&factory, 1_000)?;

    // Execute
    factory.app.forge.label_all("egregore:review", MAINTAINER);
    bench.pass(&factory, 1_060)?;

    // Assert
    assert_eq!(bench.asked(), 1);
    assert_eq!(stored(&factory, HEAD)?, Some((false, HELD.to_owned())));
    Ok(())
}

#[test]
fn the_waiting_agent_hears_the_stored_verdict_on_its_pull_request_once() -> TestResult {
    // Setup
    let factory = Factory::new("", MANIFEST)?;
    let bench = Bench::new("handover", Answer::Holds)?;
    factory.app.file(42, "Load the manifest");
    bench.pass(&factory, 1_000)?;
    let agent = factory.herdr.agent("implement").ok_or("no agent launched")?;
    let fingerprint = factory.herdr.fingerprint(&agent).ok_or("no fingerprint")?;
    factory.app.open_pull_request(7, 42);
    factory.app.mark_all(&fingerprint.marker());
    factory.app.forge.finish_ci(&HeadCi::Passed);
    factory.app.forge.take_statuses(Ok(SERVITOR));
    factory.herdr.turn(&agent, "idle");
    bench.pass(&factory, 1_060)?;
    factory.herdr.take_sent(&agent);

    // Execute
    bench.pass(&factory, 1_120)?;
    let heard = factory.herdr.take_sent(&agent);
    bench.pass(&factory, 1_180)?;

    // Assert
    assert!(matches!(heard.as_slice(), [verdict] if verdict.contains(HELD)), "{heard:?}");
    assert_eq!(factory.herdr.take_sent(&agent), Vec::<String>::new());
    Ok(())
}

#[test]
fn a_model_that_cannot_answer_stores_and_posts_nothing_and_is_asked_again() -> TestResult {
    // Setup
    let factory = open_for_review()?;
    let bench = Bench::new("model-down", Answer::Fails)?;

    // Execute
    bench.pass(&factory, 1_000)?;
    let while_down = (stored(&factory, HEAD)?, posts(&factory));
    bench.answer_with(Answer::Passes);
    bench.pass(&factory, 1_060)?;

    // Assert
    assert_eq!(while_down, (None, 0));
    assert_eq!(factory.log.with("the model is down").len(), 1);
    assert_eq!(stored(&factory, HEAD)?, Some((true, PASSED.to_owned())));
    Ok(())
}

/// Returns what `egregore status` says of the review triage that failed in `acme/app`.
fn failures_in_status(factory: &Factory, now: u64) -> Result<Vec<String>> {
    let lines = collect_status(&factory.config, &factory.projects(), &factory.deps(), 14, now)?.lines();
    Ok(project_lines(&lines, "acme/app").filter(|line| line.contains("Review triage failed")).cloned().collect())
}

#[test]
fn a_missing_key_is_named_in_the_log_and_in_status_until_the_head_is_judged() -> TestResult {
    // Setup
    let factory = open_for_review()?;
    let bench = Bench::new("missing-key", Answer::Fails)?;
    bench.pass(&factory, 1_000)?;

    // Execute
    bench.answer_with(Answer::LacksItsKey);
    bench.pass(&factory, 1_060)?;
    let without_the_key = failures_in_status(&factory, 1_090)?;
    bench.answer_with(Answer::Passes);
    bench.pass(&factory, 1_120)?;
    let with_the_key = failures_in_status(&factory, 1_150)?;

    // Assert
    let logged = factory.log.with(MISSING_KEY);
    assert!(matches!(logged.as_slice(), [line] if line.contains("[app]")), "{logged:?}");
    assert_eq!(without_the_key, [format!("  Review triage failed on #7: Configuration error: {MISSING_KEY}")]);
    assert_eq!(with_the_key, Vec::<String>::new());
    Ok(())
}

#[test]
fn a_failure_before_the_last_verdict_is_not_shown_when_the_maintainer_releases_the_hold() -> TestResult {
    // Setup
    let factory = open_for_review()?;
    let bench = Bench::new("released", Answer::LacksItsKey)?;
    bench.pass(&factory, 1_000)?;
    bench.answer_with(Answer::Holds);
    bench.pass(&factory, 1_060)?;

    // Execute
    factory.app.forge.review_as(MAINTAINER, HEAD);
    let failures = failures_in_status(&factory, 1_090)?;

    // Assert
    assert_eq!(stored(&factory, HEAD)?, Some((false, HELD.to_owned())));
    assert_eq!(failures, Vec::<String>::new());
    Ok(())
}

#[test]
fn a_missing_key_that_only_the_default_branch_needs_sends_the_operator_to_the_checkout() -> TestResult {
    // Setup
    let factory = open_for_review()?;
    let bench = Bench::new("stale-checkout", Answer::LacksItsKey)?;
    let default_branch = bench.clones.join("acme__app/.agents/egregore.toml");
    fs::write(default_branch, "[tracker]\nkind = \"gitlab\"\n[classifier]\nmodel = \"jev-next\"\n")?;

    // Execute
    bench.pass(&factory, 1_000)?;
    let failures = failures_in_status(&factory, 1_030)?;

    // Assert
    assert!(
        matches!(failures.as_slice(), [line] if line.contains(MISSING_KEY)
            && line.contains("First update the checkout at ")
            && line.ends_with("its [classifier] differs from the one on `main`.")),
        "{failures:?}"
    );
    Ok(())
}

#[test]
fn a_refused_status_is_posted_later_without_judging_again_and_its_reason_is_logged_once() -> TestResult {
    // Setup
    let factory = open_for_review()?;
    let bench = Bench::new("refused", Answer::Holds)?;
    factory.app.forge.take_statuses(Err("403 Resource not accessible by integration"));

    // Execute
    bench.pass(&factory, 1_000)?;
    bench.pass(&factory, 1_060)?;
    bench.pass(&factory, 1_120)?;
    let while_refused = (stored(&factory, HEAD)?, shown(&factory), factory.log.with("403").len());
    factory.app.forge.take_statuses(Ok(SERVITOR));
    bench.pass(&factory, 1_180)?;

    // Assert
    assert_eq!(while_refused, (Some((false, HELD.to_owned())), None, 1));
    assert_eq!(shown(&factory), posted_by_servitor("failure", HELD));
    assert_eq!(bench.asked(), 1);
    Ok(())
}

#[test]
fn a_hold_shows_only_once_auto_merge_is_off() -> TestResult {
    // Setup
    let factory = open_for_review()?;
    let bench = Bench::new("auto-merge", Answer::Holds)?;
    factory.app.forge.set_auto_merge(AutoMerge::Stuck);

    // Execute
    bench.pass(&factory, 1_000)?;
    let while_stuck = (stored(&factory, HEAD)?, shown(&factory));
    factory.app.forge.set_auto_merge(AutoMerge::On);
    bench.pass(&factory, 1_060)?;

    // Assert
    assert_eq!(while_stuck, (Some((false, HELD.to_owned())), None));
    assert_eq!(shown(&factory), posted_by_servitor("failure", HELD));
    assert_eq!(factory.writes().iter().filter(|write| *write == "disable_auto_merge").count(), 2);
    Ok(())
}

#[test]
fn a_pull_request_that_cannot_be_judged_lets_the_next_one_be_judged_on_the_next_pass() -> TestResult {
    // Setup
    let factory = open_for_review()?;
    let bench = Bench::new("unjudgeable", Answer::Passes)?;
    let missing_issue = 99_999;
    factory.app.open_pull_request(5, missing_issue);
    factory.app.forge.finish_ci(&HeadCi::Passed);

    // Execute
    bench.pass(&factory, 1_000)?;
    let after_one = stored(&factory, HEAD)?;
    bench.pass(&factory, 1_060)?;

    // Assert
    assert_eq!(after_one, None);
    assert_eq!(stored(&factory, HEAD)?, Some((true, PASSED.to_owned())));
    assert_eq!(factory.log.with("no issue #99999").len(), 1);
    Ok(())
}

#[test]
fn a_paused_daemon_judges_nothing() -> TestResult {
    // Setup
    let factory = open_for_review()?;
    let bench = Bench::new("paused", Answer::Passes)?;
    factory.ledger.set_daemon_polling_state(DaemonPollingState::Paused, 990)?;

    // Execute
    bench.pass(&factory, 1_000)?;

    // Assert
    assert_eq!((bench.asked(), stored(&factory, HEAD)?, posts(&factory)), (0, None, 0));
    Ok(())
}

/// Thresholds that send every change the rule does not pass back to its agent.
const FIX: &str = "thresholds:\n  - {at_least: 0.8, result: pass}\n  - {at_least: 0, result: fix}\n";

#[test]
fn a_change_the_daemon_sends_back_reaches_its_agent_once_and_merges_nothing() -> TestResult {
    // Setup
    let (factory, agent) = open_for_review_under(MANIFEST)?;
    factory.herdr.turn(&agent, "idle");
    factory.app.forge.take_statuses(Ok(SERVITOR));
    let bench = Bench::new("fix", Answer::Holds)?;
    let rule = bench.clones.join("acme__app/.agents/classifiers/review/diff.yml");
    fs::write(&rule, format!("{}{FIX}", fs::read_to_string(&rule)?))?;

    // Execute
    for now in [1_060, 1_120, 1_180, 1_240] {
        bench.pass(&factory, now)?;
    }
    let sent = factory.herdr.take_sent(&agent);

    // Assert
    assert_eq!(shown(&factory), posted_by_servitor("failure", "Sent back to the agent: diff (other)"));
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        sent[0].contains("sent acme/app pull request #7 back to you") && sent[0].contains("diff (other)"),
        "{sent:?}"
    );
    assert_eq!(merges_asked(&factory), 0, "{:?}", factory.writes());
    Ok(())
}

#[test]
fn a_change_ci_sends_back_launches_an_agent_when_none_is_on_the_branch() -> TestResult {
    // Setup
    let (factory, agent) = open_for_review_under("[review]\nruns = \"ci\"\nauto_merge = \"squash\"\n")?;
    factory.herdr.close(&agent);
    factory.app.forge.show_review_triage(Some(&StatusVerdict {
        state: "failure".to_owned(),
        description: "Sent back to the agent: diff (other)".to_owned(),
        source: StatusSource::Forge(Some("github-actions[bot]".to_owned())),
    }));

    // Execute
    factory.pass(1_060)?;

    // Assert
    let prompts = factory.herdr.prompts();
    let [_implementation, answer] = prompts.as_slice() else { return Err(format!("{prompts:?}").into()) };
    assert!(answer.contains("# Answer Review Triage on PR") && answer.contains("diff (other)"), "{answer}");
    assert_eq!(merges_asked(&factory), 0, "{:?}", factory.writes());
    Ok(())
}
