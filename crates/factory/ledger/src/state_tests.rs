use std::collections::BTreeMap;

use egregore_factory_rules::daemon::work_state::{Step, WaitsOn};
use egregore_factory_rules::ports::{
    AgentObservation, AgentStage, Change, ChangeEntry, ClosedObservation, FinishedTerminal, IssueId, IssueState,
    ObservedModels, PullRequestEnding, PullRequestObservation, RecordedPullRequest, RepoId, RunWork, StateStore as _,
    StepObservation, TrackedIssue, UsageLimitObservation, WaitObservation,
};
use egregore_test_support::TempDatabase;
use rusqlite::Connection;

use super::SqliteLedger;
use super::schema::init_schema;

/// 2026-12-22T20:00:00Z.
pub(crate) const T0: u64 = 1_797_969_600;

fn repo() -> RepoId {
    RepoId::parse("acme/app").expect("repo")
}

pub(crate) fn agent(terminal: &str, state: &str) -> AgentObservation {
    AgentObservation {
        repo: repo(),
        work: RunWork::Issue("#42".to_owned()),
        stage: AgentStage::Implement,
        agent: "ldthmrgp".to_owned(),
        terminal: terminal.to_owned(),
        harness: "claude".to_owned(),
        model: Some("opus".to_owned()),
        effort: Some("medium".to_owned()),
        worktree: "/tmp/issue-42".to_owned(),
        branch: Some("egregore/issue-42".to_owned()),
        state: state.to_owned(),
        status_message: None,
        fingerprint: None,
        session: None,
    }
}

fn pull_request(head_sha: &str, ci: &str) -> PullRequestObservation {
    PullRequestObservation {
        opened_at: None,
        title: "Load the manifest".to_owned(),
        number: 51,
        issue: Some(IssueId::GitHub(42)),
        head_sha: head_sha.to_owned(),
        ci: ci.to_owned(),
        ci_run: None,
        review: None,
    }
}

fn wait(work: &str, reason: &str) -> WaitObservation {
    WaitObservation {
        work: work.to_owned(),
        condition: "no_free_slot".to_owned(),
        waits_on: WaitsOn::Egregore,
        reason: reason.to_owned(),
        until: None,
    }
}

/// Renders changes as `subject field old>new`, with `-` for a missing value.
fn lines(changes: &[Change]) -> Vec<String> {
    let text = |value: &Option<String>| value.clone().unwrap_or_else(|| "-".to_owned());
    changes
        .iter()
        .map(|Change { entry, .. }| {
            format!("{} {} {}>{}", entry.subject, entry.field, text(&entry.old), text(&entry.new))
        })
        .collect()
}

fn column(ledger: &SqliteLedger, sql: &str) -> Vec<Option<String>> {
    let mut stmt = ledger.conn.prepare(sql).expect("stmt");
    stmt.query_map([], |row| row.get(0)).expect("rows").map(|row| row.expect("value")).collect()
}

/// Returns what `write` returns when it starts while another connection holds the write lock of `database`.
fn while_another_connection_writes<T>(database: &TempDatabase, write: impl FnOnce() -> T) -> T {
    let other = Connection::open(database).expect("other connection");
    other.execute_batch("BEGIN IMMEDIATE").expect("take the write lock");
    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        other.execute_batch("COMMIT").expect("release the write lock");
    });
    let written = write();
    release.join().expect("release");
    written
}

#[test]
fn a_wait_observed_while_another_connection_writes_is_recorded_after_it() {
    // Setup
    let database = TempDatabase::new("busy-waits").expect("directory");
    let ledger = SqliteLedger::open(&database).expect("ledger");
    let observed = [wait("#42", "every slot is taken")];

    // Execute
    let changes = while_another_connection_writes(&database, || ledger.observe_waits(&repo(), &observed, T0));

    // Assert
    assert_eq!(changes.expect("changes").len(), 1);
    assert_eq!(ledger.waits(&repo()).expect("waits"), observed);
}

#[test]
fn changes_read_while_another_connection_writes_are_marked_read_after_it() {
    // Setup
    let database = TempDatabase::new("busy-changes").expect("directory");
    let ledger = SqliteLedger::open(&database).expect("ledger");
    drop(ledger.observe_waits(&repo(), &[wait("#42", "every slot is taken")], T0).expect("wait"));

    // Execute
    let taken = while_another_connection_writes(&database, || ledger.take_new_changes("aeon"));
    let anchored = while_another_connection_writes(&database, || ledger.take_new_changes_from_tail("watcher"));

    // Assert
    assert_eq!(taken.expect("changes").len(), 1);
    assert_eq!(ledger.take_new_changes("aeon").expect("changes"), []);
    assert_eq!(anchored.expect("anchor"), []);
}

#[test]
fn a_run_holds_each_state_its_agent_reaches_and_then_its_outcome() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");

    // Execute
    let launched = ledger.record_run_start(&agent("t1", "working"), T0).expect("launch");
    let unchanged =
        ledger.observe_agents(&[agent("t1", "working")], &[], &ObservedModels::new(), T0 + 60).expect("same");
    let idle = ledger.observe_agents(&[agent("t1", "idle")], &[], &ObservedModels::new(), T0 + 120).expect("idle");
    let since = column(&ledger, "SELECT state_since FROM runs");
    let ended = ledger.end_run("t1", "merged", T0 + 180).expect("end").expect("an open run");
    let again = ledger.end_run("t1", "merged", T0 + 240).expect("already ended");

    // Assert
    assert_eq!(lines(&[launched]), ["#42/ldthmrgp implement ->working"]);
    assert_eq!(unchanged, []);
    assert_eq!(lines(&idle), ["#42/ldthmrgp state working>idle"]);
    assert_eq!(since, [Some("2026-12-22T20:02:00Z".to_owned())]);
    assert_eq!(lines(&[ended]), ["#42/ldthmrgp outcome ->merged"]);
    assert_eq!(again, None);
    assert_eq!(
        column(&ledger, "SELECT ended_at || ' ' || outcome FROM runs"),
        [Some("2026-12-22T20:03:00Z merged".to_owned())]
    );
}

#[test]
fn a_run_keeps_each_model_that_answered_it_once_and_none_from_before_it_or_after_its_end() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    ledger.record_run_start(&agent("t1", "working"), T0).expect("launch");
    let models = |pairs: &[(&str, u64)]| {
        ObservedModels::from([(
            "ldthmrgp".to_owned(),
            pairs.iter().map(|(model, at)| ((*model).to_owned(), *at)).collect::<BTreeMap<_, _>>(),
        )])
    };

    // Execute
    let live = [agent("t1", "working")];
    ledger
        .observe_agents(
            &live,
            &[],
            &models(&[("claude-haiku-5-5", T0 - 1), ("claude-opus-5-6", T0), ("claude-sonnet-5-6", T0 + 120)]),
            T0 + 120,
        )
        .expect("record");
    ledger.observe_agents(&live, &[], &models(&[("claude-opus-5-6", T0 + 150)]), T0 + 150).expect("repeat");
    ledger.end_run("t1", "merged", T0 + 180).expect("end");
    ledger.observe_agents(&[], &[], &models(&[("claude-fable-5-2", T0 + 240)]), T0 + 240).expect("after end");

    // Assert
    assert_eq!(
        column(&ledger, "SELECT run || ' ' || model FROM run_models ORDER BY model"),
        [Some("1 claude-opus-5-6".to_owned()), Some("1 claude-sonnet-5-6".to_owned())]
    );
}

#[test]
fn a_gone_run_records_models_that_answered_before_it_finished_and_not_after() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    ledger.record_run_start(&agent("t1", "working"), T0).expect("launch");
    let models = ObservedModels::from([(
        "ldthmrgp".to_owned(),
        BTreeMap::from([
            ("before-start".to_owned(), T0 - 1),
            ("claude-opus-5-6".to_owned(), T0 + 15),
            ("after-finish".to_owned(), T0 + 31),
        ]),
    )]);
    let finished = [FinishedTerminal { terminal: "t1".to_owned(), finished_at: T0 + 30 }];

    // Execute
    ledger.observe_agents(&[], &finished, &models, T0 + 60).expect("observe gone");

    // Assert
    assert_eq!(column(&ledger, "SELECT model FROM run_models"), [Some("claude-opus-5-6".to_owned())]);
}

#[test]
fn upgrading_a_version_13_ledger_records_the_models_of_a_run_that_is_still_open() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    ledger.record_run_start(&agent("t1", "working"), T0).expect("launch");
    ledger
        .conn
        .execute_batch(
            "DROP TABLE run_models;
             DELETE FROM schema_migrations WHERE component = 'ledger' AND version = 14;",
        )
        .expect("version 13");
    let models =
        ObservedModels::from([("ldthmrgp".to_owned(), BTreeMap::from([("claude-opus-5-6".to_owned(), T0 + 60)]))]);

    // Execute
    init_schema(&ledger.conn).expect("upgrade");
    ledger.observe_agents(&[agent("t1", "working")], &[], &models, T0 + 60).expect("record");

    // Assert
    assert_eq!(column(&ledger, "SELECT model FROM run_models"), [Some("claude-opus-5-6".to_owned())]);
}

#[test]
fn an_agent_whose_terminal_closed_is_gone_and_one_the_daemon_never_launched_gets_a_run() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    ledger.record_run_start(&agent("t1", "working"), T0).expect("launch");
    let repair = AgentObservation { work: RunWork::PullRequest(51), model: None, ..agent("t2", "working") };

    // Execute
    let changes = ledger.observe_agents(&[repair], &[], &ObservedModels::new(), T0 + 60).expect("observe");

    // Assert
    assert_eq!(lines(&changes), ["#42/ldthmrgp outcome ->gone", "PR 51/ldthmrgp implement ->working"]);
    assert_eq!(column(&ledger, "SELECT terminal FROM runs WHERE ended_at IS NULL"), [Some("t2".to_owned())]);
}

#[test]
fn a_run_ends_at_the_pass_time_when_its_finish_time_is_missing_or_outside_the_run() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    for terminal in ["t1", "t2", "t3", "t4"] {
        ledger.record_run_start(&agent(terminal, "working"), T0).expect("launch");
    }
    let finished = |terminal: &str, finished_at| FinishedTerminal { terminal: terminal.to_owned(), finished_at };
    let times = [finished("t1", T0 + 30), finished("t2", T0 - 1), finished("t3", T0 + 61)];

    // Execute
    ledger.observe_agents(&[], &times, &ObservedModels::new(), T0 + 60).expect("observe");

    // Assert
    let pass = Some("2026-12-22T20:01:00Z".to_owned());
    assert_eq!(
        column(&ledger, "SELECT ended_at FROM runs ORDER BY terminal"),
        [Some("2026-12-22T20:00:30Z".to_owned()), pass.clone(), pass.clone(), pass]
    );
    assert_eq!(column(&ledger, "SELECT DISTINCT at FROM changes WHERE field = 'outcome'").len(), 1);
}

#[test]
fn a_step_change_names_who_the_issue_waited_on_last_in_the_step_it_left() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let see = |step, waits_on, at| {
        let seen = StepObservation { issue: "#42".to_owned(), step, waits_on };
        ledger.observe_steps(&repo(), &[seen], at).expect("observe");
    };

    // Execute
    see(Step::Implementation, Some(WaitsOn::Agent), T0);
    see(Step::Implementation, Some(WaitsOn::Operator), T0 + 60);
    ledger.observe_steps(&repo(), &[], T0 + 120).expect("no state this pass");
    see(Step::PullRequest, None, T0 + 180);
    see(Step::Merged, None, T0 + 240);

    // Assert
    let rows = "SELECT at || ' ' || COALESCE(old, '-') || '>' || new || ' ' || COALESCE(waited_on, '-')
                FROM step_changes ORDER BY id";
    assert_eq!(
        column(&ledger, rows).into_iter().flatten().collect::<Vec<_>>(),
        [
            "2026-12-22T20:00:00Z ->implementation -",
            "2026-12-22T20:03:00Z implementation>pull request operator",
            "2026-12-22T20:04:00Z pull request>merged -",
        ]
    );
    assert_eq!(column(&ledger, "SELECT since FROM issue_steps"), [Some("2026-12-22T20:04:00Z".to_owned())]);
}

#[test]
fn only_the_terminals_of_runs_that_have_not_ended_are_listed() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    ledger.record_run_start(&agent("t1", "working"), T0).expect("first");
    ledger.record_run_start(&agent("t2", "working"), T0).expect("second");
    ledger.end_run("t1", "stopped", T0 + 60).expect("end");

    // Execute
    let open = ledger.open_run_terminals().expect("open runs");

    // Assert
    assert_eq!(open, ["t2"]);
}

#[test]
fn a_usage_limit_is_stored_once_for_each_reset_time_and_each_time_none_is_named() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let record = |harness: &str, resets_at, at| {
        let limit = UsageLimitObservation { harness: harness.to_owned(), resets_at };
        ledger.record_usage_limit(&limit, at).expect("record");
    };

    // Execute
    record("claude", Some(T0 + 3_600), T0);
    record("claude", Some(T0 + 3_600), T0 + 60);
    record("pi", Some(T0 + 3_600), T0 + 120);
    record("claude", None, T0 + 180);
    record("claude", None, T0 + 240);

    // Assert
    let rows = "SELECT at || ' ' || harness || ' ' || COALESCE(resets_at, '-') FROM usage_limits ORDER BY id";
    assert_eq!(
        column(&ledger, rows).into_iter().flatten().collect::<Vec<_>>(),
        [
            "2026-12-22T20:00:00Z claude 2026-12-22T21:00:00Z",
            "2026-12-22T20:02:00Z pi 2026-12-22T21:00:00Z",
            "2026-12-22T20:03:00Z claude -",
            "2026-12-22T20:04:00Z claude -",
        ]
    );
}

#[test]
fn a_new_status_message_is_stored_without_a_change() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    ledger.record_run_start(&agent("t1", "working"), T0).expect("launch");
    let busy = AgentObservation { status_message: Some("running tests".to_owned()), ..agent("t1", "working") };

    // Execute
    let changes = ledger.observe_agents(&[busy], &[], &ObservedModels::new(), T0 + 60).expect("observe");

    // Assert
    assert_eq!(changes, []);
    assert_eq!(column(&ledger, "SELECT status_message FROM runs"), [Some("running tests".to_owned())]);
    assert_eq!(column(&ledger, "SELECT state_since FROM runs"), [Some("2026-12-22T20:00:00Z".to_owned())]);
}

fn ended(number: u64, ending: PullRequestEnding, ended_at: u64) -> ClosedObservation {
    let (title, url) = (format!("Title of {number}"), format!("https://github.com/acme/app/pull/{number}"));
    ClosedObservation { number, ending, title, url, ended_at }
}

#[test]
fn a_pull_request_reports_its_opening_its_ci_and_its_merge_once_each() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let merged = ended(51, PullRequestEnding::Merged, T0 + 170);
    let unknown = ended(9, PullRequestEnding::Closed, T0 + 170);

    // Execute
    let see = |open: &[PullRequestObservation], closed: &[ClosedObservation], at| {
        lines(&ledger.observe_pull_requests(&repo(), open, closed, at).expect("observe"))
    };
    let opened = see(&[pull_request("a", "unfinished")], &[], T0);
    let same = see(&[pull_request("a", "unfinished")], &[], T0 + 60);
    let pushed = see(&[pull_request("b", "failed")], &[], T0 + 120);
    let closed = see(&[], &[merged.clone(), unknown], T0 + 180);
    let closed_again = see(&[], &[merged], T0 + 240);

    // Assert
    assert_eq!(opened, ["PR 51 state ->open"]);
    assert_eq!(same, Vec::<String>::new());
    assert_eq!(pushed, ["PR 51 head a>b", "PR 51 CI unfinished>failed"]);
    assert_eq!(closed, ["PR 51 state open>merged"]);
    assert_eq!(closed_again, Vec::<String>::new());
}

#[test]
fn a_wait_is_reported_when_it_starts_changes_its_reason_and_ends() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let see = |waits: &[WaitObservation], at| lines(&ledger.observe_waits(&repo(), waits, at).expect("observe"));

    // Execute
    let started = see(&[wait("#7", "no slot")], T0);
    let same = see(&[wait("#7", "no slot")], T0 + 60);
    let changed = see(&[wait("#7", "blocked by #6")], T0 + 120);
    let since = column(&ledger, "SELECT since FROM waits");
    let ended = see(&[], T0 + 180);

    // Assert
    assert_eq!(started, ["#7 wait ->no slot"]);
    assert_eq!(same, Vec::<String>::new());
    assert_eq!(changed, ["#7 wait no slot>blocked by #6"]);
    assert_eq!(since, [Some("2026-12-22T20:00:00Z".to_owned())]);
    assert_eq!(ended, ["#7 wait blocked by #6>-"]);
}

#[test]
fn a_fault_repeated_over_95_passes_is_reported_once_and_again_when_it_clears() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");

    // Execute
    let reported: Vec<Change> = (0..95)
        .filter_map(|pass| {
            ledger.record_fault(Some(&repo()), "list comments", "HTTP 404", T0 + pass * 60).expect("fault")
        })
        .collect();
    let still_failing = ledger.clear_faults(T0 + 94 * 60, T0 + 94 * 60).expect("same pass");
    let cleared = ledger.clear_faults(T0 + 95 * 60, T0 + 95 * 60).expect("next pass");
    let returned = ledger.record_fault(Some(&repo()), "list comments", "HTTP 404", T0 + 96 * 60).expect("fault");

    // Assert
    assert_eq!(lines(&reported), ["list comments fault ->HTTP 404"]);
    assert_eq!(still_failing, []);
    assert_eq!(lines(&cleared), ["list comments fault failed in 95 passes>-"]);
    assert!(returned.is_some(), "a cleared fault that returns is a new fault");
}

#[test]
fn a_fault_counts_a_pass_once_and_reports_a_different_error() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    ledger.record_fault(None, "list terminals", "timed out", T0).expect("fault");

    // Execute
    let same_pass = ledger.record_fault(None, "list terminals", "timed out", T0).expect("repeat");
    let other = ledger.record_fault(None, "list terminals", "refused", T0 + 60).expect("other error");

    // Assert
    assert_eq!(same_pass, None);
    assert_eq!(lines(other.as_slice()), ["list terminals fault timed out>refused"]);
    assert_eq!(column(&ledger, "SELECT CAST(count AS TEXT) FROM faults"), [Some("2".to_owned())]);
}

#[test]
fn a_write_that_fails_leaves_neither_state_nor_change() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    ledger
        .conn
        .execute_batch("CREATE TRIGGER refuse BEFORE INSERT ON changes BEGIN SELECT RAISE(ABORT, 'disk full'); END;")
        .expect("trigger");

    // Execute
    let refused = ledger.observe_waits(&repo(), &[wait("#7", "no slot")], T0);

    // Assert
    assert!(refused.expect_err("refused").to_string().contains("disk full"));
    assert_eq!(column(&ledger, "SELECT work FROM waits"), []);
    assert_eq!(ledger.changes_after(0).expect("changes"), []);
}

#[test]
fn changes_after_an_id_come_back_as_they_were_recorded() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let entry = |subject: &str| ChangeEntry {
        repo: Some(repo()),
        subject: subject.to_owned(),
        field: "approval 7".to_owned(),
        old: Some("pending".to_owned()),
        new: Some("approved".to_owned()),
        reason: Some("looks right".to_owned()),
    };
    let first = ledger.record_change(&entry("#1/a"), T0).expect("first");
    let second = ledger.record_change(&entry("#2/b"), T0 + 5).expect("second");

    // Execute
    let after_first = ledger.changes_after(first.id).expect("changes");

    // Assert
    assert_eq!(after_first, [second]);
}

#[test]
fn the_v3_upgrade_ends_runs_earlier_releases_left_open_and_runs_once() {
    // Setup
    let conn = Connection::open_in_memory().expect("conn");
    conn.execute_batch(
        "CREATE TABLE runs (id INTEGER PRIMARY KEY AUTOINCREMENT, repo TEXT NOT NULL, issue_number INTEGER NOT NULL,
             harness TEXT NOT NULL, model TEXT NOT NULL, effort TEXT NOT NULL, worktree TEXT NOT NULL,
             branch TEXT NOT NULL, started_at TEXT NOT NULL, ended_at TEXT, outcome TEXT);
         INSERT INTO runs (repo, issue_number, harness, model, effort, worktree, branch, started_at) VALUES
             ('acme/app', 5, 'claude', 'opus', 'high', '/w', 'b', '1797969600'),
             ('acme/app', 6, 'claude', 'opus', 'high', '/w', 'b', '2026-12-22T21:00:00Z');",
    )
    .expect("legacy");

    // Execute
    init_schema(&conn).expect("upgrade");
    init_schema(&conn).expect("open again");
    let ledger = SqliteLedger { conn };

    // Assert
    assert_eq!(
        column(&ledger, "SELECT issue || ' ' || started_at || ' ' || outcome FROM runs ORDER BY id"),
        [Some("#5 2026-12-22T20:00:00Z unknown".to_owned()), Some("#6 2026-12-22T21:00:00Z unknown".to_owned())]
    );
    assert_eq!(column(&ledger, "SELECT terminal FROM runs WHERE ended_at IS NULL"), []);
}

#[test]
fn each_reader_takes_only_the_changes_since_its_own_last_read() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    ledger.observe_waits(&repo(), &[wait("#8", "blocked by #7")], T0).expect("first wait");

    // Execute
    let first = ledger.take_new_changes("aeon").expect("first read");
    let quiet = ledger.take_new_changes("aeon").expect("nothing new");
    ledger.observe_waits(&repo(), &[], T0 + 60).expect("wait ends");
    let second = ledger.take_new_changes("aeon").expect("second read");
    let operator = ledger.take_new_changes("operator").expect("another reader");

    // Assert
    assert_eq!(lines(&first), ["#8 wait ->blocked by #7"]);
    assert!(quiet.is_empty(), "{quiet:?}");
    assert_eq!(lines(&second), ["#8 wait blocked by #7>-"]);
    assert_eq!(operator.len(), 2);
}

#[test]
fn what_waits_in_a_repository_is_listed_as_the_daemon_last_saw_it() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let other = RepoId::parse("acme/other").expect("repo");
    ledger.observe_waits(&repo(), &[wait("#42", "no free slot"), wait("#43", "blocked by #42")], T0).expect("waits");
    ledger.observe_waits(&other, &[wait("#9", "no free slot")], T0).expect("waits elsewhere");

    // Execute
    ledger.observe_waits(&repo(), &[wait("#43", "no free slot")], T0 + 60).expect("next pass");

    // Assert
    assert_eq!(ledger.waits(&repo()).expect("listed"), [wait("#43", "no free slot")]);
    assert_eq!(ledger.waits(&other).expect("listed"), [wait("#9", "no free slot")]);
}

#[test]
fn work_waits_for_several_conditions_and_only_a_changed_reason_is_a_change() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let question =
        WaitObservation { condition: "question".to_owned(), waits_on: WaitsOn::Operator, ..wait("#8", "question q-1") };
    let delayed = WaitObservation { until: Some(T0 + 600), ..wait("#8", "the delay before a CI repair") };
    ledger.observe_waits(&repo(), &[question.clone(), delayed.clone()], T0).expect("first pass");
    let later = WaitObservation { until: Some(T0 + 900), ..delayed };

    // Execute
    let changes = ledger.observe_waits(&repo(), std::slice::from_ref(&later), T0 + 60).expect("next pass");

    // Assert
    assert_eq!(lines(&changes), ["#8 wait question q-1>-"]);
    assert_eq!(ledger.waits(&repo()).expect("listed"), [later]);
    assert_eq!(column(&ledger, "SELECT since FROM waits"), [Some("2026-12-22T20:00:00Z".to_owned())]);
}

#[test]
fn a_waits_table_that_names_no_condition_is_rebuilt_empty() {
    // Setup
    let conn = Connection::open_in_memory().expect("conn");
    conn.execute_batch(
        "CREATE TABLE waits (repo TEXT NOT NULL, work TEXT NOT NULL, reason TEXT NOT NULL, since TEXT NOT NULL,
             PRIMARY KEY (repo, work));
         INSERT INTO waits VALUES ('acme/app', '#8', 'blocked by #7', '2026-12-22T20:00:00Z');",
    )
    .expect("old table");

    // Execute
    init_schema(&conn).expect("upgrade");
    let ledger = SqliteLedger { conn };
    let changes = ledger.observe_waits(&repo(), &[wait("#8", "no free slot")], T0).expect("next pass");

    // Assert
    assert_eq!(lines(&changes), ["#8 wait ->no free slot"]);
    assert_eq!(ledger.waits(&repo()).expect("listed"), [wait("#8", "no free slot")]);
}

#[test]
fn a_terminal_is_named_after_the_agent_that_last_ran_in_it() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    ledger.record_run_start(&agent("t14", "working"), T0).expect("run");

    // Execute
    let running = ledger.agent_in("t14").expect("query");
    ledger.end_run("t14", "merged", T0 + 60).expect("ended");

    // Assert
    assert_eq!(running.as_deref(), Some("#42/ldthmrgp"));
    assert_eq!(ledger.agent_in("t14").expect("query").as_deref(), Some("#42/ldthmrgp"));
    assert_eq!(ledger.agent_in("t15").expect("query"), None);
}

#[test]
fn a_pull_request_stays_recorded_as_open_until_its_end_is_observed() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let merged = ended(51, PullRequestEnding::Merged, T0 + 60);
    ledger.observe_pull_requests(&repo(), &[pull_request("a", "unfinished")], &[], T0).expect("opened");

    // Execute
    let while_open = ledger.recorded_open_pull_requests(&repo()).expect("open");
    ledger.observe_pull_requests(&repo(), &[], &[merged], T0 + 60).expect("merged");
    let afterwards = ledger.recorded_open_pull_requests(&repo()).expect("ended");

    // Assert
    assert_eq!(while_open, [RecordedPullRequest { number: 51, recorded_at: T0 }]);
    assert_eq!(afterwards, []);
}

#[test]
fn a_pull_request_change_says_which_issue_it_is_for_and_which_run_failed() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let run = "ci: https://forge.example/run/9".to_owned();
    let failed = PullRequestObservation { ci_run: Some(run.clone()), ..pull_request("abc", "failed") };

    // Execute
    let opened = ledger.observe_pull_requests(&repo(), &[pull_request("abc", "unfinished")], &[], T0).expect("opened");
    let turned_red = ledger.observe_pull_requests(&repo(), &[failed], &[], T0 + 60).expect("failed");

    // Assert
    let reasons = |changes: &[Change]| changes.iter().map(|change| change.entry.reason.clone()).collect::<Vec<_>>();
    assert_eq!(reasons(&opened), [Some("for #42".to_owned())]);
    assert_eq!(reasons(&turned_red), [Some(run)]);
}

#[test]
fn an_issue_closed_and_reopened_keeps_one_row_and_the_newest_update_is_read_from() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let open = TrackedIssue {
        id: IssueId::GitHub(42),
        title: "Load the manifest".to_owned(),
        state: IssueState::Open,
        opened_at: T0,
        closed_at: None,
        updated_at: T0,
    };
    let closed =
        TrackedIssue { state: IssueState::Closed, closed_at: Some(T0 + 60), updated_at: T0 + 60, ..open.clone() };
    let reopened = TrackedIssue { title: "Load it lazily".to_owned(), updated_at: T0 + 120, ..open.clone() };
    let row = "SELECT issue || ' ' || title || ' ' || state || ' ' || opened_at || ' ' || COALESCE(closed_at, '-')
               FROM issues";

    // Execute
    let before = ledger.issues_read_until(&repo(), "linear, OPS").expect("nothing read");
    ledger.observe_issues(&repo(), "linear, OPS", &[open]).expect("open");
    ledger.observe_issues(&repo(), "linear, OPS", &[closed]).expect("closed");
    let while_closed = column(&ledger, row);
    ledger.observe_issues(&repo(), "linear, OPS", &[reopened]).expect("reopened");
    let read_until = ledger.issues_read_until(&repo(), "linear, OPS").expect("read until");
    let of_another =
        ledger.issues_read_until(&RepoId::parse("acme/other").expect("repo"), "linear, OPS").expect("other");
    let of_another_team = ledger.issues_read_until(&repo(), "linear, WEB").expect("other team");

    // Assert
    assert_eq!((before, read_until), (None, Some(T0 + 120)));
    assert_eq!((of_another, of_another_team), (None, None));
    let expected = "#42 Load the manifest closed 2026-12-22T20:00:00Z 2026-12-22T20:01:00Z";
    assert_eq!(while_closed, [Some(expected.to_owned())]);
    assert_eq!(column(&ledger, row), [Some("#42 Load it lazily open 2026-12-22T20:00:00Z -".to_owned())]);
}

#[test]
fn a_new_title_of_an_open_pull_request_is_stored_without_a_change() {
    // Setup
    let ledger = SqliteLedger::open_in_memory().expect("ledger");
    let opened = PullRequestObservation { opened_at: Some(T0 - 60), ..pull_request("abc", "unfinished") };
    let renamed = PullRequestObservation { title: "Load it lazily".to_owned(), ..opened.clone() };
    ledger.observe_pull_requests(&repo(), &[opened], &[], T0).expect("opened");

    // Execute
    let changes = ledger.observe_pull_requests(&repo(), &[renamed], &[], T0 + 60).expect("renamed");

    // Assert
    assert_eq!(changes, []);
    let stored = column(&ledger, "SELECT title || ' ' || opened_at FROM pull_requests");
    assert_eq!(stored, [Some("Load it lazily 2026-12-22T19:59:00Z".to_owned())]);
}
