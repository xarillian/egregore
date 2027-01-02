use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use egregore_contracts::metrics::{
    MAX_ROWS, MetricsAnswer, MetricsQuery, MetricsValue, PUBLISHED_TABLES, QUERY_TIME_LIMIT,
};
use egregore_contracts::wire::metrics::{read_answer, write_query};
use egregore_divining_server::StoreHandle;
use egregore_divining_store::DiviningStore;
use egregore_factory_ledger::SqliteLedger;
use egregore_factory_rules::daemon::DaemonConfig;
use egregore_test_support::temp_socket_dir;
use jiff::tz::{TimeZone, offset};
use oneironautics::log::open_log;
use rusqlite::Connection;

use super::published::PublishedDatabase;
use super::{MetricsSources, metrics_viewer_client};
use crate::live_machine::Live;

/// Text that a person or an agent wrote, which no answer may hold.
const PRIVATE: &str = "private words";

/// Two configured projects, one that egregore knows only by name, and a directory that belongs to none.
///
/// `events` holds one event at 23:30 in the zone of the sources, which is the next day in UTC.
const MEMORY: &str = "
INSERT INTO sessions (id, harness, project, cwd, title, role, parent_session_id, started_at, issue, origin) VALUES
    ('spec', 'claude', '/checkouts/app', '/x', 'private words', 'spec', NULL, '2026-12-22T15:00:00Z', '#7', 'egregore'),
    ('build', 'claude', '/checkouts/app', '/x', 'private words', 'implement', NULL, '2026-12-23T15:00:00Z', '#7', 'egregore'),
    ('linear', 'pi', '/checkouts/web', '/x', 'private words', 'other', NULL, '2026-12-23T15:00:00Z', 'OPS-7', 'egregore'),
    ('home', 'claude', '/home/me', '/x', 'private words', 'other', NULL, '2026-12-23T15:00:00Z', '#9', 'outside'),
    ('tmp', 'claude', '/tmp/x', '/x', 'private words', 'other', NULL, '2026-12-23T15:00:00Z', NULL, 'outside');
INSERT INTO events (session_id, seq, at, kind, tool, call_id, content, outcome) VALUES
    ('spec', 0, '2026-12-23T04:30:00Z', 'skill', 'mending', NULL, 'private words', NULL),
    ('spec', 1, '2026-12-23T15:00:00Z', 'user', NULL, NULL, 'private words', NULL),
    ('build', 0, '2026-12-23T15:00:00Z', 'tool_call', 'Bash', 'c', 'private words', NULL),
    ('build', 1, '2026-12-23T15:00:01Z', 'tool_result', 'Bash', 'c', 'private words', 'failed');
INSERT INTO requests (session_id, request_key, at, model, input_tokens, cache_read_tokens, cache_write_tokens,
                      output_tokens) VALUES
    ('spec', '1', '2026-12-22T15:00:00Z', 'opus', 1, 2, 3, 100),
    ('build', '1', '2026-12-23T15:00:00Z', 'opus', 1, 2, 3, 40),
    ('build', '2', '2026-12-23T16:00:00Z', 'opus', 1, 2, 3, 2),
    ('linear', '1', '2026-12-23T15:00:00Z', 'flash', 1, 2, 3, 5),
    ('home', '1', '2026-12-23T15:00:00Z', 'opus', 1, 2, 3, 6),
    ('tmp', '1', '2026-12-23T15:00:00Z', 'opus', 1, 2, 3, 7);
";

const LEDGER: &str = r#"
INSERT INTO issues (repo, issue, title, state, opened_at, closed_at, updated_at) VALUES
    ('acme/app', '#7', 'Load the manifest', 'closed', '2026-12-20T15:00:00Z', '2026-12-24T15:00:00Z', 'x'),
    ('acme/web', 'OPS-7', 'Draw the page', 'open', '2026-12-21T15:00:00Z', NULL, 'x'),
    ('else/where', '#3', 'Fix the build', 'open', '2026-12-21T15:00:00Z', NULL, 'x');
INSERT INTO pull_requests (repo, number, issue, head_sha, ci, state, updated_at, title, merged_at, opened_at) VALUES
    ('acme/app', 12, 7, 'abc', 'passed', 'merged', 'x', 'Load it', '2026-12-24T15:00:00Z', '2026-12-23T17:00:00Z'),
    ('acme/web', 5, 'OPS-7', 'abc', 'passed', 'open', 'x', NULL, NULL, NULL);
INSERT INTO triage_verdicts (kind, repo, target_number, verdict, reasons_json, classifiers_json, description,
                             created_at) VALUES
    ('issue', 'acme/app', 7, 'ready', '["private words"]', '["private words"]', 'private words', '2026-12-21T15:00:00Z'),
    ('issue', 'acme/web', 7, 'ready', '[]', '[]', '', '2026-12-21T15:00:00Z'),
    ('review', 'acme/app', 12, 'success', '["private words"]', '["private words"]', 'private words',
     '2026-12-23T18:00:00Z');
INSERT INTO snags (fingerprint, kind, repo, model, summary, hypothesis, occurrences, reporter, created_at) VALUES
    ('a', 'repair', 'acme/app', 'opus', 'private words', 'private words', 3, 'private words', '2026-12-23T15:00:00Z'),
    ('b', 'repair', 'app', 'opus', 'private words', NULL, 1, NULL, '2026-12-23T15:00:00Z'),
    ('c', 'repair', '', 'opus', 'private words', NULL, 1, NULL, '2026-12-23T15:00:00Z');
INSERT INTO runs (repo, issue, pull_request, stage, agent, harness, model, worktree, status_message, started_at,
                  ended_at, outcome) VALUES
    ('acme/app', '#7', NULL, 'implement', 'a', 'claude', 'opus', '/x', 'private words', '2026-12-23T15:00:00Z',
     '2026-12-23T16:00:00Z', 'finished'),
    ('acme/app', NULL, 12, 'repair', 'b', 'claude', 'opus', '/x', 'private words', '2026-12-23T19:00:00Z',
     '2026-12-23T20:00:00Z', 'unknown');
INSERT INTO issue_steps (repo, issue, step, waits_on, since) VALUES
    ('acme/app', '#7', 'pull request', 'operator', '2026-12-23T17:00:00Z');
INSERT INTO step_changes (at, repo, issue, old, new, waited_on) VALUES
    ('2026-12-20T15:00:00Z', 'acme/app', '#7', NULL, 'spec review', NULL),
    ('2026-12-23T17:00:00Z', 'acme/app', '#7', 'spec review', 'pull request', 'aeon');
INSERT INTO usage_limits (at, harness, resets_at) VALUES ('2026-12-23T15:00:00Z', 'claude', '2026-12-23T20:00:00Z');
"#;

const BOARD: &str = r#"
INSERT INTO specs (id, repo, issue, episode, revision, author_id, body, created_at, verdict, verdict_by, verdict_reason,
                   verdict_at) VALUES
    ('s1', 'acme/app', '#7', 1, 1, 'a', 'private words', 1787000000, 'denied', 'me', 'private words', 1787000060);
INSERT INTO boards (id, slug, created_at) VALUES ('b', 'b', 0);
INSERT INTO threads (id, board_id, author_id, author_role, title, body, parent_ref, created_at, updated_at,
                     last_activity_at) VALUES
    ('t1', 'b', 'a', 'servitor', 'private words', 'private words', 'acme/app#12', 1787000000, 0, 0),
    ('t2', 'b', 'a', 'servitor', 'private words', 'private words', 'acme/webOPS-7', 1787000000, 0, 0),
    ('t3', 'b', 'a', 'servitor', 'private words', 'private words', NULL, 1787000000, 0, 0);
INSERT INTO messages (id, thread_id, author_id, author_role, body, created_at) VALUES
    ('m1', 't1', 'a', 'servitor', 'private words', 1787000060);
INSERT INTO attachments (id, thread_id, message_id, kind, payload_json) VALUES
    ('a1', 't1', 'm1', 'poll', '{"question": "private words"}'),
    ('a2', 't2', NULL, 'note', '{"note": "private words"}'),
    ('a3', 't3', NULL, 'poll', '{"question": "private words"}');
INSERT INTO attachment_verdicts (attachment_id, seq, actor_id, actor_role, verdict, choice, note, resolved_at) VALUES
    ('a1', 1, 'me', 'operator', 'choice', 'private words', 'private words', 1787000150),
    ('a2', 2, 'me', 'operator', 'ack', NULL, 'private words', 1787000120),
    ('a3', 3, 'me', 'operator', 'approve', NULL, 'private words', 1787000120);
INSERT INTO questions (id, at, agent, repo, issue, question, why, answer, answered_by, answered_at) VALUES
    ('q1', 1787000000, 'a', 'acme/web', 'OPS-7', 'private words', 'private words', 'private words', 'aeon', 1787000120);
"#;

const CONFIG: &str = "
[projects.\"acme/app\"]
path = \"/checkouts/app\"
[projects.\"acme/web\"]
path = \"/checkouts/web\"
";

/// The files of a machine whose stores hold rows for every published table.
struct Machine {
    db_path: PathBuf,
    memory_path: PathBuf,
    /// Holds `home`, the home directory, and `tools`, the checkout of `acme/tools`.
    dir: PathBuf,
}

impl Machine {
    fn new(label: &str) -> Self {
        let dir = temp_socket_dir(label);
        let machine = Self { db_path: dir.join("egregore.db"), memory_path: dir.join("memory.db"), dir };
        drop(SqliteLedger::open(&machine.db_path).expect("ledger"));
        drop(DiviningStore::open(&machine.db_path).expect("board"));
        let db = Connection::open(&machine.db_path).expect("database");
        db.execute_batch(LEDGER).expect("ledger rows");
        db.execute_batch(BOARD).expect("board rows");
        open_log(&machine.memory_path).expect("log").execute_batch(MEMORY).expect("log rows");
        machine
    }

    fn sources(&self) -> MetricsSources {
        MetricsSources {
            divining: StoreHandle::spawn(DiviningStore::open(&self.db_path).expect("board")),
            db_path: self.db_path.clone(),
            memory_path: self.memory_path.clone(),
            config: Live::new(DaemonConfig::parse(&self.config()).expect("machine config")),
            home: self.dir.join("home"),
            zone: TimeZone::fixed(offset(-5)),
        }
    }

    /// Returns [`CONFIG`] with a role that takes a skill from outside the usual folders, and a project in `dir`.
    fn config(&self) -> String {
        let declared = self.dir.join("elsewhere/pangram");
        let checkout = self.dir.join("tools");
        format!(
            "{CONFIG}[projects.\"acme/tools\"]\npath = {checkout:?}\n[agents.implementation]\nskills = [{declared:?}]\n"
        )
    }

    fn install_skill(&self, folder: &str) {
        let folder = self.dir.join(folder);
        fs::create_dir_all(&folder).expect("skill folder");
        fs::write(folder.join("SKILL.md"), "---\nname: x\ndescription: private words\n---\n").expect("skill");
    }

    async fn answer(&self, query: MetricsQuery, time_limit: Duration) -> egregore_contracts::Result<MetricsAnswer> {
        self.sources().answer(query, time_limit).await
    }

    async fn query(&self, sql: &str) -> Vec<Vec<String>> {
        let answer = self.answer(query(sql), QUERY_TIME_LIMIT).await;
        shown(answer.unwrap_or_else(|err| panic!("{sql}: {err}")).rows)
    }

    async fn refusal(&self, query: MetricsQuery) -> String {
        let sql = query.sql.clone();
        match self.answer(query, QUERY_TIME_LIMIT).await {
            Ok(answer) => panic!("{sql} answered {answer:?}"),
            Err(err) => err.to_string(),
        }
    }
}

fn query(sql: &str) -> MetricsQuery {
    MetricsQuery { sql: sql.to_owned(), since: None, project: None }
}

fn shown(rows: Vec<Vec<MetricsValue>>) -> Vec<Vec<String>> {
    let value = |value| match value {
        MetricsValue::Null => "-".to_owned(),
        MetricsValue::Integer(number) => number.to_string(),
        MetricsValue::Real(number) => number.to_string(),
        MetricsValue::Text(text) => text,
    };
    rows.into_iter().map(|row| row.into_iter().map(value).collect()).collect()
}

/// Returns the databases in `dir`, without the `-wal` and `-shm` files that SQLite adds and removes beside each one.
fn databases_in(dir: &Path) -> Vec<PathBuf> {
    let files = fs::read_dir(dir).expect("directory").map(|entry| entry.expect("entry").path());
    let mut databases: Vec<PathBuf> = files.filter(|file| file.extension().is_some_and(|kind| kind == "db")).collect();
    databases.sort();
    databases
}

#[tokio::test]
async fn a_select_with_joins_a_cte_and_a_union_returns_its_rows() {
    // Setup
    let machine = Machine::new("metrics-select");

    // Execute
    let merged = machine
        .query(
            "WITH merged AS (SELECT issue, pull_request FROM pull_requests WHERE merged IS NOT NULL)
             SELECT m.pull_request, i.title, sum(t.output) FROM merged m
             JOIN issues i USING (issue) JOIN tokens t ON t.issue = m.issue GROUP BY m.pull_request, i.title
             UNION ALL SELECT 'steps', '', count(*) FROM step_changes",
        )
        .await;

    // Assert
    assert_eq!(merged, [["app#12", "Load the manifest", "142"], ["steps", "", "2"]]);
}

#[tokio::test]
async fn every_statement_but_a_select_is_refused() {
    // Setup
    let machine = Machine::new("metrics-refused");
    let dir = machine.db_path.parent().expect("directory").to_path_buf();
    let copy = dir.join("copy.db").display().to_string();
    let statements = [
        "INSERT INTO tokens (day) VALUES ('x')".to_owned(),
        "UPDATE tokens SET day = 'x'".to_owned(),
        "DELETE FROM tokens".to_owned(),
        "REPLACE INTO tokens (day) VALUES ('x')".to_owned(),
        "CREATE TABLE more (x)".to_owned(),
        "CREATE TEMP VIEW more AS SELECT 1".to_owned(),
        "DROP TABLE tokens".to_owned(),
        "ALTER TABLE tokens RENAME TO more".to_owned(),
        format!("ATTACH '{copy}' AS copy"),
        format!("ATTACH '{}' AS stored", machine.db_path.display()),
        "DETACH main".to_owned(),
        format!("VACUUM INTO '{copy}'"),
        "PRAGMA table_info(tokens)".to_owned(),
        "PRAGMA journal_mode = DELETE".to_owned(),
        "BEGIN".to_owned(),
        "EXPLAIN SELECT 1 FROM tokens".to_owned(),
        "EXPLAIN QUERY PLAN SELECT 1 FROM tokens".to_owned(),
        "SELECT 1 FROM tokens; SELECT 2 FROM tokens".to_owned(),
        "SELECT 1 FROM tokens; DROP TABLE tokens".to_owned(),
    ];

    // Execute
    let mut refusals = Vec::new();
    for statement in &statements {
        refusals.push((statement, machine.refusal(query(statement)).await));
    }

    // Assert
    for (statement, refusal) in refusals {
        assert!(refusal.contains("a query is one `select` on the published tables"), "{statement}: {refusal}");
    }
    assert_eq!(databases_in(&dir), [machine.db_path, machine.memory_path]);
}

#[tokio::test]
async fn a_caller_of_the_viewer_gets_the_rows_of_its_query() {
    // Setup
    let viewer = metrics_viewer_client(Machine::new("metrics-viewer").sources());
    let mut request = viewer.query_request();
    write_query(request.get().init_query(), &query("SELECT project, snags FROM snags ORDER BY project LIMIT 1"));

    // Execute
    let response = request.send().promise.await.expect("response");
    let answer = read_answer(response.get().and_then(|results| results.get_answer()).expect("answer"));

    // Assert
    let answer = answer.expect("readable");
    assert_eq!(answer.columns, ["project", "snags"]);
    assert_eq!(answer.rows.len(), 1);
}

#[tokio::test]
async fn internal_tables_are_refused() {
    // Setup
    let machine = Machine::new("metrics-internal");
    let selects = [
        "SELECT * FROM events",
        "SELECT * FROM main.events",
        "SELECT * FROM memory.events",
        "SELECT * FROM thread_events",
        "SELECT * FROM sqlite_master",
        "SELECT count(*) FROM sqlite_master",
        "SELECT * FROM sqlite_schema",
        "SELECT * FROM sqlite_temp_master",
        "SELECT * FROM pragma_table_info('tokens')",
        "SELECT count(*) FROM pragma_database_list",
        "WITH tokens AS (SELECT content FROM events) SELECT * FROM tokens",
        "WITH tokens AS (SELECT content FROM memory.events) SELECT * FROM tokens",
        "WITH tokens AS (SELECT sql FROM sqlite_master) SELECT * FROM tokens",
    ];

    // Execute
    let mut refusals = Vec::new();
    for select in selects {
        refusals.push((select, machine.refusal(query(select)).await));
    }

    // Assert
    for (select, refusal) in refusals {
        assert!(refusal.contains("The published tables are:"), "{select}: {refusal}");
    }
}

#[tokio::test]
async fn every_published_table_is_filled_however_a_query_reads_it() {
    // Setup
    let machine = Machine::new("metrics-filled");

    // Execute
    let mut read = Vec::new();
    for table in PUBLISHED_TABLES {
        let name = table.name;
        let rows = machine.query(&format!("SELECT * FROM {name}")).await;
        let count = machine.query(&format!("SELECT count(*) FROM {}", name.to_uppercase())).await;
        let ones = machine.query(&format!("SELECT 1 FROM {name}")).await;
        let exists = machine.query(&format!("SELECT EXISTS (SELECT 1 FROM {name})")).await;
        read.push((name, rows, count, ones, exists));
    }
    let of_expression = machine.query("WITH used AS (SELECT * FROM snags) SELECT count(*) FROM used").await;

    // Assert
    for (name, rows, count, ones, exists) in read {
        assert!(!rows.is_empty(), "{name} has rows");
        assert_eq!(count, [[rows.len().to_string()]], "{name}");
        assert_eq!(ones.len(), rows.len(), "{name}");
        assert_eq!(exists, [["1"]], "{name}");
    }
    assert_eq!(of_expression, [["2"]]);
}

#[tokio::test]
async fn an_unknown_name_is_answered_with_the_published_tables() {
    // Setup
    let machine = Machine::new("metrics-unknown");

    // Execute
    let table = machine.refusal(query("SELECT * FROM token")).await;
    let column = machine.refusal(query("SELECT tokens.outputs FROM tokens")).await;
    let function = machine.refusal(query("SELECT sum(output, 1) FROM tokens")).await;

    // Assert
    assert!(table.contains("no such table: token"), "{table}");
    assert!(column.contains("no such column: tokens.outputs"), "{column}");
    for refusal in [table, column] {
        let (reason, names) = refusal.split_once('\n').expect("the tables follow on lines of their own");
        assert!(!reason.contains("published tables"), "the page shows the first line alone: {reason}");
        assert!(names.contains("\nusage_limits(time, harness, resets)"), "{refusal}");
    }
    assert!(!function.contains("The published tables are:"), "an error about no name lists none: {function}");
}

#[test]
fn a_query_that_runs_too_long_is_stopped_and_names_the_limit() {
    // Setup
    let endless = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) SELECT max(i) FROM n";
    let started = Instant::now();
    let mut database = PublishedDatabase::new().expect("database");
    let parameters = super::Parameters { since: String::new(), project: None };

    // Execute
    let stopped = database.run(endless, &parameters, started + Duration::from_millis(100));

    // Assert
    let reason = stopped.expect_err("the query has no end").to_string();
    assert!(reason.contains("the query ran longer than 5 seconds and was stopped"), "{reason}");
    assert!(started.elapsed() < QUERY_TIME_LIMIT, "it stopped after {:?}", started.elapsed());
}

#[tokio::test]
async fn copying_the_tables_counts_toward_the_limit() {
    // Setup
    let machine = Machine::new("metrics-copy-limit");

    // Execute
    let mut stopped = Vec::new();
    for table in PUBLISHED_TABLES {
        let select = query(&format!("SELECT 1 FROM {}", table.name));
        stopped.push((table.name, machine.answer(select, Duration::ZERO).await));
    }

    // Assert
    for (table, stopped) in stopped {
        let reason = stopped.expect_err("no time to copy").to_string();
        assert!(reason.contains("the query ran longer than 5 seconds"), "{table}: {reason}");
    }
}

#[tokio::test]
async fn an_answer_past_a_limit_is_cut_short() {
    // Setup
    let machine = Machine::new("metrics-cut-short");
    let numbers = |last: usize| {
        query(&format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {last}) SELECT i FROM n"
        ))
    };
    let large = query(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 99)
         SELECT printf('%.*c', 60000, 'x') FROM n",
    );
    let too_large = query("SELECT printf('%.*c', 2000000, 'x')");

    // Execute
    let all = machine.answer(numbers(MAX_ROWS), QUERY_TIME_LIMIT).await.expect("answer");
    let more = machine.answer(numbers(MAX_ROWS + 1), QUERY_TIME_LIMIT).await.expect("answer");
    let large = machine.answer(large, QUERY_TIME_LIMIT).await.expect("answer");
    let too_large = machine.refusal(too_large).await;

    // Assert
    assert_eq!((all.rows.len(), all.cut_short), (MAX_ROWS, false));
    assert_eq!((more.rows.len(), more.cut_short), (MAX_ROWS, true));
    assert_eq!((large.rows.len(), large.cut_short), (69, true));
    assert!(too_large.contains("too big"), "{too_large}");
}

#[tokio::test]
async fn no_published_value_holds_text_of_a_conversation() {
    // Setup
    let machine = Machine::new("metrics-private");

    // Execute
    let mut values = Vec::new();
    for table in PUBLISHED_TABLES {
        values.extend(machine.query(&format!("SELECT * FROM {}", table.name)).await.concat());
    }

    // Assert
    let leaked: Vec<&String> = values.iter().filter(|value| value.contains(PRIVATE)).collect();
    assert!(leaked.is_empty(), "{leaked:?}");
    for title in ["Load the manifest", "Load it"] {
        assert!(values.iter().any(|value| value == title), "the title `{title}` is published");
    }
}

#[tokio::test]
async fn since_and_project_are_bound_in_every_query() {
    // Setup
    let machine = Machine::new("metrics-parameters");
    let sql = "SELECT day, project, sum(output) FROM tokens
               WHERE day >= :since AND project = coalesce(:project, project) GROUP BY day, project";
    let with = |since: Option<&str>, project: Option<&str>| MetricsQuery {
        sql: sql.to_owned(),
        since: since.map(str::to_owned),
        project: project.map(str::to_owned),
    };

    // Execute
    let mut answers = Vec::new();
    for asked in [with(None, None), with(Some("2026-12-23"), None), with(Some("2026-12-23"), Some("app"))] {
        answers.push(shown(machine.answer(asked, QUERY_TIME_LIMIT).await.expect("answer").rows));
    }
    let unused = MetricsQuery { sql: "SELECT count(*) FROM runs".to_owned(), ..with(Some("2026-12-23"), Some("app")) };
    let unused = shown(machine.answer(unused, QUERY_TIME_LIMIT).await.expect("answer").rows);

    // Assert
    let app = ["2026-12-23", "app", "42"];
    let (other, web) = (["2026-12-23", "other", "13"], ["2026-12-23", "web", "5"]);
    assert_eq!(answers[0], [["2026-12-22", "app", "100"], app, other, web]);
    assert_eq!(answers[1], [app, other, web]);
    assert_eq!(answers[2], [app]);
    assert_eq!(unused, [["2"]]);
}

#[tokio::test]
async fn a_project_is_found_by_its_full_name_and_by_its_published_name() {
    // Setup
    let machine = Machine::new("metrics-project");
    let of = |project: &str| MetricsQuery {
        project: Some(project.to_owned()),
        ..query("SELECT :project, count(*) FROM issues WHERE project = :project")
    };

    // Execute
    let mut answers = Vec::new();
    for project in ["acme/app", "app", "else/where", "nowhere"] {
        answers.push(shown(machine.answer(of(project), QUERY_TIME_LIMIT).await.expect("answer").rows).concat());
    }

    // Assert
    assert_eq!(answers, [["app", "1"], ["app", "1"], ["else/where", "1"], ["nowhere", "0"]]);
}

#[tokio::test]
async fn another_parameter_and_a_malformed_day_are_refused() {
    // Setup
    let machine = Machine::new("metrics-malformed");
    let since = |day: &str| MetricsQuery { since: Some(day.to_owned()), ..query("SELECT :since") };

    // Execute
    let mut parameters = Vec::new();
    for named in ["?", "?1", ":until", "@since", "$project"] {
        parameters.push((named, machine.refusal(query(&format!("SELECT {named}"))).await));
    }
    let mut days = Vec::new();
    for day in ["", "2026-13-01", "2026-1-2", "20261222", "2026-12-22T00:00:00", "yesterday"] {
        days.push((day, machine.refusal(since(day)).await));
    }

    // Assert
    for (named, refusal) in parameters {
        assert!(refusal.contains(&format!("also names `{named}`")), "{named}: {refusal}");
    }
    for (day, refusal) in days {
        assert!(refusal.contains("`since` is a day such as `2026-12-22`"), "{day}: {refusal}");
    }
}

#[tokio::test]
async fn issue_and_pull_request_values_name_their_project() {
    // Setup
    let machine = Machine::new("metrics-names");

    // Execute
    let issues = machine.query("SELECT issue, project FROM issues ORDER BY issue").await;
    let pull_requests = machine.query("SELECT pull_request, issue FROM pull_requests ORDER BY pull_request").await;
    let sessions = machine.query("SELECT issue, project, agent, sessions FROM sessions ORDER BY issue, agent").await;

    // Assert
    assert_eq!(issues, [["app#7", "app"], ["else/where#3", "else/where"], ["web/OPS-7", "web"]]);
    assert_eq!(pull_requests, [["app#12", "app#7"], ["web#5", "web/OPS-7"]]);
    assert_eq!(
        sessions,
        [
            ["-", "other", "outside", "2"],
            ["app#7", "app", "implementation", "1"],
            ["app#7", "app", "spec", "1"],
            ["web/OPS-7", "web", "bespoke", "1"],
        ]
    );
}

#[tokio::test]
async fn an_event_counts_for_its_calendar_day_in_the_zone_of_the_machine() {
    // Setup
    let machine = Machine::new("metrics-days");

    // Execute
    let skills = machine.query("SELECT day, skill, agent, uses FROM skill_uses").await;
    let limits = machine.query("SELECT time, resets FROM usage_limits").await;
    let reviews = machine.query("SELECT day FROM reviews WHERE issue = 'app#7' ORDER BY review").await;

    // Assert
    assert_eq!(skills, [["2026-12-22", "mending", "spec", "1"]]);
    assert_eq!(limits, [["2026-12-23 10:00:00", "2026-12-23 15:00:00"]]);
    assert_eq!(reviews[0], ["2026-12-21"]);
    assert_eq!(reviews[2], ["2026-08-17"]);
}

#[tokio::test]
async fn a_verdict_and_an_answer_name_the_issue_they_are_about() {
    // Setup
    let machine = Machine::new("metrics-verdicts");

    // Execute
    let reviews = machine.query("SELECT review, result, issue, pull_request FROM reviews ORDER BY 1, 3").await;
    let answers = machine
        .query("SELECT answer, answered_by, project, issue, answers, minutes FROM answers ORDER BY answer")
        .await;

    // Assert
    assert_eq!(
        reviews,
        [
            ["issue_triage", "ready", "app#7", "-"],
            ["issue_triage", "ready", "web/OPS-7", "-"],
            ["review_triage", "success", "app#7", "app#12"],
            ["spec_review", "denied", "app#7", "-"],
        ]
    );
    assert_eq!(
        answers,
        [
            ["ack", "operator", "web", "web/OPS-7", "1", "2"],
            ["answered", "aeon", "web", "web/OPS-7", "1", "2"],
            ["approve", "operator", "other", "-", "1", "2"],
            ["choice", "operator", "app", "app#7", "1", "1.5"],
        ]
    );
}

#[tokio::test]
async fn runs_stays_and_snags_use_the_words_and_names_of_the_published_tables() {
    // Setup
    let machine = Machine::new("metrics-words");

    // Execute
    let runs = machine.query("SELECT issue, pull_request, step, started, ended, outcome FROM runs").await;
    let stays = machine.query("SELECT issue, step, waits_on, since, until FROM step_changes").await;
    let snags = machine.query("SELECT project, snags FROM snags ORDER BY project").await;

    // Assert
    assert_eq!(
        runs,
        [
            ["app#7", "-", "implementation", "2026-12-23 10:00:00", "2026-12-23 11:00:00", "finished"],
            ["app#7", "app#12", "repair", "2026-12-23 14:00:00", "-", "unknown"],
        ]
    );
    assert_eq!(
        stays,
        [
            ["app#7", "spec_review", "aeon", "2026-12-20 10:00:00", "2026-12-23 12:00:00"],
            ["app#7", "pull_request", "operator", "2026-12-23 12:00:00", "2026-12-24 10:00:00"],
        ]
    );
    assert_eq!(snags, [["app", "3"], ["other", "2"]]);
}

#[tokio::test]
async fn a_machine_without_a_memory_log_has_no_rows_for_it() {
    // Setup
    let machine = Machine::new("metrics-no-log");
    fs::remove_file(&machine.memory_path).expect("remove the log");

    // Execute
    let tokens = machine.query("SELECT * FROM tokens").await;
    let issues = machine.query("SELECT count(*) FROM issues").await;

    // Assert
    assert!(tokens.is_empty(), "{tokens:?}");
    assert_eq!(issues, [["3"]]);
}

#[tokio::test]
async fn skills_lists_what_is_installed_for_the_machine_and_each_project_and_what_was_used() {
    // Setup
    let machine = Machine::new("metrics-skills");
    for folder in
        ["home/.claude/skills/prose", "home/.agents/skills/tests", "tools/.agents/skills/release", "elsewhere/pangram"]
    {
        machine.install_skill(folder);
    }
    let log = Connection::open(&machine.memory_path).expect("log");
    log.execute_batch(
        "INSERT INTO events (session_id, seq, at, kind, tool, content) VALUES
             ('spec', 7, '2026-12-23T15:00:00Z', 'skill', 'gone', ''), ('spec', 8, '2026-12-23T15:00:00Z', 'skill', NULL, '')",
    )
    .expect("uses");

    // Execute
    let skills = machine.query("SELECT skill FROM skills ORDER BY skill").await.concat();

    // Assert
    let mut distinct = skills.clone();
    distinct.dedup();
    assert_eq!(skills, distinct, "each skill has one row");
    for skill in ["mending", "commit-standards", "prose", "tests", "release", "pangram", "gone"] {
        assert!(skills.iter().any(|listed| listed == skill), "{skill} in {skills:?}");
    }
    assert!(!skills.iter().any(|listed| listed == "-"), "a use without a name is no skill: {skills:?}");
}

#[tokio::test]
async fn a_skill_that_nobody_used_has_zero_uses_in_a_join() {
    // Setup
    let machine = Machine::new("metrics-unused-skill");
    machine.install_skill("home/.claude/skills/prose");

    // Execute
    let uses = machine
        .query(
            "SELECT skills.skill, coalesce(sum(uses), 0) FROM skills LEFT JOIN skill_uses u ON u.skill = skills.skill
             WHERE skills.skill IN ('mending', 'prose') GROUP BY skills.skill ORDER BY 1",
        )
        .await;

    // Assert
    assert_eq!(uses, [["mending", "1"], ["prose", "0"]]);
}

#[tokio::test]
async fn a_project_whose_folder_is_missing_adds_no_skills() {
    // Setup
    let machine = Machine::new("metrics-missing-project");
    machine.install_skill("tools/.agents/skills/release");
    let with_project = machine.query("SELECT skill FROM skills").await.concat();
    fs::remove_dir_all(machine.dir.join("tools")).expect("remove the project");

    // Execute
    let without = machine.query("SELECT skill FROM skills").await.concat();

    // Assert
    let left: Vec<&String> = with_project.iter().filter(|skill| !without.contains(skill)).collect();
    assert_eq!(left, ["release"]);
}

#[test]
fn the_published_columns_are_these() {
    // Setup
    let expected = [
        "skill_uses(day, skill, agent, harness, project, issue, uses)",
        "tokens(day, model, agent, harness, project, issue, requests, input, cache_read, cache_write, output)",
        "sessions(day, agent, harness, project, issue, sessions)",
        "tool_calls(day, tool, agent, harness, project, issue, calls, succeeded, failed)",
        "reviews(day, review, result, project, issue, pull_request, reviews)",
        "answers(day, answered_by, answer, project, issue, answers, minutes)",
        "snags(day, kind, model, project, snags)",
        "issues(issue, project, title, state, opened, closed)",
        "pull_requests(pull_request, issue, project, title, state, opened, merged)",
        "runs(issue, pull_request, project, step, harness, model, started, ended, outcome)",
        "step_changes(issue, project, step, waits_on, since, until)",
        "skills(skill)",
        "usage_limits(time, harness, resets)",
    ];

    // Execute
    let published: Vec<String> = PUBLISHED_TABLES
        .iter()
        .map(|table| {
            let columns: Vec<&str> = table.columns.iter().map(|column| column.name).collect();
            format!("{}({})", table.name, columns.join(", "))
        })
        .collect();

    // Assert
    assert_eq!(published, expected);
}

#[tokio::test]
async fn cached_viewer_reuses_tables_and_invalidates_on_store_config_and_skill_changes() {
    // Setup
    let machine = Machine::new("metrics-cache-invalidation");
    machine.install_skill("tools/.agents/skills/release");
    let sources = machine.sources();
    let viewer = metrics_viewer_client(sources.clone());
    let run = |sql: &str| {
        let viewer = viewer.clone();
        let sql = sql.to_owned();
        async move {
            let mut req = viewer.query_request();
            write_query(req.get().init_query(), &query(&sql));
            let resp = req.send().promise.await.expect("response");
            let answer = read_answer(resp.get().expect("results").get_answer().expect("answer")).expect("answer");
            shown(answer.rows)
        }
    };

    // Execute & Assert: warm cache, then write to memory.db and verify immediate invalidation.
    assert_eq!(run("SELECT sum(output) FROM tokens WHERE project = 'app'").await, [["142"]]);
    assert_eq!(run("SELECT count(*) FROM issues").await, [["3"]]);
    let log = Connection::open(&machine.memory_path).expect("log");
    log.execute(
        "INSERT INTO requests (session_id, request_key, at, model, input_tokens, cache_read_tokens,
                               cache_write_tokens, output_tokens)
         VALUES ('build', '3', '2026-12-23T17:00:00Z', 'opus', 1, 2, 3, 58)",
        [],
    )
    .expect("append request");
    drop(log);
    assert_eq!(run("SELECT sum(output) FROM tokens WHERE project = 'app'").await, [["200"]]);

    // Execute & Assert: write to egregore.db (ledger + board) and verify immediate invalidation.
    let db = Connection::open(&machine.db_path).expect("egregore db");
    db.execute(
        "INSERT INTO issues (repo, issue, title, state, opened_at, closed_at, updated_at)
         VALUES ('acme/app', '#99', 'Cache test', 'open', '2026-12-24T15:00:00Z', NULL, 'x')",
        [],
    )
    .expect("append issue");
    db.execute(
        "INSERT INTO specs (id, repo, issue, episode, revision, author_id, body, created_at, verdict, verdict_by,
                            verdict_reason, verdict_at)
         VALUES ('s2', 'acme/app', '#99', 1, 1, 'a', 'b', 1787000000, 'approved', 'me', 'ok', 1787000060)",
        [],
    )
    .expect("append spec verdict");
    drop(db);
    assert_eq!(run("SELECT count(*) FROM issues").await, [["4"]]);
    assert_eq!(run("SELECT count(*) FROM reviews WHERE review = 'spec_review'").await, [["2"]]);

    // Execute & Assert: remove skill folder on disk and verify immediate refresh.
    let with_release = run("SELECT skill FROM skills WHERE skill = 'release'").await;
    assert_eq!(with_release, [["release"]]);
    fs::remove_dir_all(machine.dir.join("tools")).expect("remove project dir");
    let without_release = run("SELECT skill FROM skills WHERE skill = 'release'").await;
    assert!(without_release.is_empty(), "{without_release:?}");

    // Execute & Assert: remove memory.db and verify memory tables clear.
    fs::remove_file(&machine.memory_path).expect("remove memory log");
    assert!(run("SELECT * FROM tokens").await.is_empty());

    // Execute & Assert: reload config so two projects collide on short name `app`.
    sources.config.replace(
        DaemonConfig::parse(
            "[projects.\"acme/app\"]\npath = \"/checkouts/app\"\n\
             [projects.\"other/app\"]\npath = \"/checkouts/other-app\"\n",
        )
        .expect("reloaded config"),
    );
    assert_eq!(run("SELECT project FROM issues WHERE issue = 'acme/app#7'").await, [["acme/app"]]);
}
