//! Runs `egregore state` over a database holding what a daemon records, and checks that one statement answers each
//! question the aeon has asked of the log.

use crate::isolated;
use std::error::Error;
use std::fs;
use std::path::PathBuf;

use egregore_divining_domain::{NewQuestion, NewSpec};
use egregore_divining_store::DiviningStore;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::config::TriageOnFail;
use egregore_factory_rules::daemon::work_state::{Step, WaitsOn};
use egregore_factory_rules::daemon_log::{DaemonEvent, DaemonLog, LedgerLog};
use egregore_factory_rules::ports::{
    AgentObservation, AgentStage, ClosedObservation, IssueId, PullRequestEnding, PullRequestObservation, RepoId,
    RunWork, StateStore as _, StepObservation, UsageLimitObservation, WaitObservation,
};
use egregore_factory_rules::triage::IssueTriageOutcome;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const NINE: u64 = 1_766_394_000; // 2025-12-22T09:00:00Z
const HOUR: u64 = 3_600;

/// A log that prints nothing, since only the database is under test.
struct NoLog;

impl DaemonLog for NoLog {
    fn record(&self, _event: &DaemonEvent<'_>) -> egregore_factory_rules::error::Result<()> {
        Ok(())
    }

    fn local_time(&self, epoch_secs: u64) -> String {
        epoch_secs.to_string()
    }
}

/// A scratch home whose database holds one morning of factory work, removed on drop.
struct Factory(PathBuf);

impl Factory {
    fn new(name: &str) -> TestResult<Self> {
        let home = std::env::temp_dir().join(format!("egregore-state-{name}-{}", std::process::id()));
        if home.exists() {
            fs::remove_dir_all(&home)?;
        }
        fs::create_dir_all(&home)?;
        let factory = Self(home);
        factory.work_a_morning()?;
        Ok(factory)
    }

    fn database(&self) -> PathBuf {
        self.0.join("egregore.db")
    }

    fn work_a_morning(&self) -> TestResult {
        let repo = RepoId::parse("acme/app")?;
        let ledger = SqliteLedger::open(&self.database())?;
        let divining = DiviningStore::open(&self.database())?;

        ledger.record_run_start(&agent(&repo, 200, AgentStage::Spec, "ldthmrgp"), NINE)?;
        ledger.end_run("t-200", "spec handed over", NINE + HOUR)?;
        ledger.record_run_start(&agent(&repo, 175, AgentStage::Implement, "qwrtzpsd"), NINE)?;
        ledger.end_run("t-175", "stopped: idle with no open pull request", NINE + 2 * HOUR)?;
        ledger.record_run_start(&agent(&repo, 202, AgentStage::Implement, "bcdfghjk"), NINE + 2 * HOUR)?;

        ledger.observe_pull_requests(&repo, &[pull_request(206)], &[], NINE)?;
        let merged = ClosedObservation {
            number: 206,
            ending: PullRequestEnding::Merged,
            title: "Load the manifest".to_owned(),
            url: "https://github.com/acme/app/pull/206".to_owned(),
            ended_at: NINE + HOUR,
        };
        ledger.observe_pull_requests(&repo, &[], &[merged], NINE + HOUR)?;

        let waits = [WaitObservation {
            work: "#300".to_owned(),
            condition: "spec_with_aeon".to_owned(),
            waits_on: WaitsOn::Aeon,
            reason: "its spec waits for the aeon's review".to_owned(),
            until: None,
        }];
        ledger.observe_waits(&repo, &waits, NINE + HOUR)?;
        ledger.record_fault(Some(&repo), "list open issues", "HTTP 401", NINE)?;
        for (step, waits_on, at) in
            [(Step::Spec, Some(WaitsOn::Aeon), NINE), (Step::Implementation, Some(WaitsOn::Agent), NINE + HOUR)]
        {
            let seen = StepObservation { issue: "#300".to_owned(), step, waits_on };
            ledger.observe_steps(&repo, &[seen], at)?;
        }
        ledger.record_usage_limit(
            &UsageLimitObservation { harness: "claude".to_owned(), resets_at: Some(NINE + 3 * HOUR) },
            NINE,
        )?;

        let log = LedgerLog::new(&ledger, &NoLog, NINE);
        for (issue, reasons) in
            [(418, vec!["No acceptance criteria.".to_owned()]), (419, vec!["Too broad.".to_owned()])]
        {
            let (issue_id, outcome) = (IssueId::GitHub(issue), IssueTriageOutcome::NotReady(reasons));
            let on_fail = TriageOnFail::default();
            log.record(&DaemonEvent::IssueTriaged { repo: &repo, issue_id: &issue_id, outcome: &outcome, on_fail })?;
        }

        divining.save_spec(&NewSpec {
            repo: repo.to_string(),
            issue: "#300".to_owned(),
            episode: 0,
            commit_sha: "abc123".to_owned(),
            author_id: "spec-#300".to_owned(),
            body: "1. Plan.".to_owned(),
            created_at: NINE + HOUR,
        })?;
        divining.ask(&NewQuestion {
            at: NINE,
            agent: "bcdfghjk".to_owned(),
            repo: repo.to_string(),
            issue: "#202".to_owned(),
            question: "Which store holds it?".to_owned(),
            why: "Both fit.".to_owned(),
        })?;
        Ok(())
    }

    /// Runs `egregore state` with `args` and returns the lines it prints.
    fn state(&self, args: &[&str]) -> TestResult<Vec<String>> {
        let output =
            isolated::egregore(&self.0).arg("state").args(args).arg("--ledger").arg(self.database()).output()?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).into());
        }
        Ok(String::from_utf8(output.stdout)?.lines().map(str::to_owned).collect())
    }

    /// Runs `egregore state --new` as the agent whose socket is `socket` and returns what it prints.
    fn new_for(&self, socket: &str) -> TestResult<String> {
        let output = isolated::egregore(&self.0)
            .args(["state", "--new", "--ledger"])
            .arg(self.database())
            .env("EGREGORE_BOARD_SOCKET", self.0.join(socket))
            .output()?;
        Ok(String::from_utf8(output.stdout)?)
    }

    /// Returns the rows `sql` answers with, without the column names.
    fn answer(&self, sql: &str) -> TestResult<Vec<String>> {
        Ok(self.state(&[sql])?.split_off(1))
    }
}

impl Drop for Factory {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.0));
    }
}

fn agent(repo: &RepoId, issue: u64, stage: AgentStage, sigil: &str) -> AgentObservation {
    AgentObservation {
        repo: repo.clone(),
        work: RunWork::Issue(format!("#{issue}")),
        stage,
        agent: sigil.to_owned(),
        terminal: format!("t-{issue}"),
        harness: "claude".to_owned(),
        model: None,
        effort: None,
        worktree: format!("/w/issue-{issue}"),
        branch: None,
        state: "working".to_owned(),
        status_message: None,
        fingerprint: None,
        session: None,
    }
}

fn pull_request(number: u64) -> PullRequestObservation {
    PullRequestObservation {
        opened_at: None,
        title: "Load the manifest".to_owned(),
        number,
        issue: None,
        head_sha: "abc123".to_owned(),
        ci: "passed".to_owned(),
        ci_run: None,
        review: None,
    }
}

#[test]
fn one_statement_answers_each_question_the_aeon_asked_of_the_log() -> TestResult {
    // Setup
    let factory = Factory::new("ten-questions")?;

    // Execute
    let changed = factory.answer("SELECT subject, new FROM changes WHERE at >= '2025-12-22T11:00:00Z' ORDER BY id")?;
    let running = factory.answer("SELECT issue, agent, stage, state FROM runs WHERE ended_at IS NULL")?;
    let specs = factory.answer("SELECT work, reason FROM waits WHERE condition = 'spec_with_aeon'")?;
    let implementer = factory.answer("SELECT agent, outcome FROM runs WHERE issue = '#175'")?;
    let handed_over = factory.answer("SELECT outcome FROM runs WHERE issue = '#200' AND stage = 'spec'")?;
    let merged = factory.answer("SELECT state FROM pull_requests WHERE number = 206")?;
    let sent_back = factory.answer("SELECT reason FROM changes WHERE subject = '#418' AND field = 'issue triage'")?;
    let how_often =
        factory.answer("SELECT COUNT(*) FROM changes WHERE field = 'issue triage' AND new = 'sent back'")?;
    let unanswered = factory.answer("SELECT agent, question FROM questions WHERE answered_at IS NULL")?;
    let stuck = factory.answer("SELECT call, error, first_seen FROM faults WHERE cleared_at IS NULL")?;

    // Assert
    assert_eq!(changed.len(), 2, "#175 ended and #202 started: {changed:?}");
    assert_eq!(running, ["#202\tbcdfghjk\timplement\tworking"]);
    assert_eq!(specs, ["#300\tits spec waits for the aeon's review"]);
    assert_eq!(implementer, ["qwrtzpsd\tstopped: idle with no open pull request"]);
    assert_eq!(handed_over, ["spec handed over"]);
    assert_eq!(merged, ["merged"]);
    assert_eq!(sent_back, ["No acceptance criteria."]);
    assert_eq!(how_often, ["2"]);
    assert_eq!(unanswered, ["bcdfghjk\tWhich store holds it?"]);
    assert_eq!(stuck, ["list open issues\tHTTP 401\t2025-12-22T09:00:00Z"]);
    Ok(())
}

#[test]
fn the_steps_of_each_issue_and_each_usage_limit_answer_through_a_statement() -> TestResult {
    // Setup
    let factory = Factory::new("metrics")?;

    // Execute
    let current = factory.answer("SELECT issue, step, waits_on, since FROM issue_steps")?;
    let left = factory.answer("SELECT old, new, waited_on, at FROM step_changes WHERE old IS NOT NULL")?;
    let limits = factory.answer("SELECT harness, resets_at FROM usage_limits")?;

    // Assert
    assert_eq!(current, ["#300\timplementation\tagent\t2025-12-22T10:00:00Z"]);
    assert_eq!(left, ["spec\timplementation\taeon\t2025-12-22T10:00:00Z"]);
    assert_eq!(limits, ["claude\t2025-12-22T12:00:00Z"]);
    Ok(())
}

#[test]
fn new_lists_each_change_once() -> TestResult {
    // Setup
    let factory = Factory::new("new")?;

    // Execute
    let first = factory.state(&["--new"])?;
    let second = factory.state(&["--new"])?;

    // Assert
    assert!(first.iter().any(|line| line.contains("PR 206") && line.contains("merged")), "{first:?}");
    assert_eq!(second, ["Nothing changed since the last read."]);
    Ok(())
}

#[test]
fn each_agent_and_the_operator_read_new_changes_on_their_own() -> TestResult {
    // Setup
    let factory = Factory::new("readers")?;

    // Execute
    let aeon = factory.new_for("agents/aeon.sock")?;
    let servitor = factory.new_for("agents/ldthmrgp.sock")?;
    let operator = factory.state(&["--new"])?.join("\n");
    let aeon_again = factory.new_for("agents/aeon.sock")?;

    // Assert
    for read in [&aeon, &servitor, &operator] {
        assert!(read.contains("PR 206"), "{read}");
    }
    assert_eq!(aeon_again, "Nothing changed since the last read.\n");
    Ok(())
}

#[test]
fn two_processes_that_read_and_mark_changes_at_once_wait_for_each_other() {
    // Setup
    let factory = Factory::new("two-readers").expect("factory");
    let open = || SqliteLedger::open(&factory.database()).expect("ledger");
    let ledgers = [open(), open()];

    // Execute
    let failures: Vec<String> = std::thread::scope(|scope| {
        let workers = ledgers.into_iter().enumerate().map(|(reader, ledger)| {
            scope.spawn(move || {
                let reader = format!("reader {reader}");
                let round = |at| {
                    ledger.record_fault(None, &format!("{reader} call {at}"), "HTTP 502", at)?;
                    ledger.take_new_changes(&reader)
                };
                (0..200).filter_map(|at| round(at).err()).map(|error| error.to_string()).collect::<Vec<_>>()
            })
        });
        let workers: Vec<_> = workers.collect();
        workers.into_iter().flat_map(|worker| worker.join().expect("worker")).collect()
    });

    // Assert
    assert_eq!(failures, Vec::<String>::new());
}
