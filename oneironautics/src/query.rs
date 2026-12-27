//! Read-only SQL over the memory log, with a default row limit, a time limit, and the schema in errors.

use std::time::{Duration, Instant};

use egregore_fulltext::websearch;
use rusqlite::functions::FunctionFlags;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, ErrorCode};

use crate::error::{Error, Result};
use crate::log::table_columns;

/// How many rows a statement without its own `LIMIT` returns.
pub const DEFAULT_ROWS: usize = 10;
/// How long a statement may run.
const TIME_LIMIT: Duration = Duration::from_secs(10);
/// How many SQLite virtual machine steps pass between two looks at the clock.
const STEPS_PER_CLOCK_CHECK: i32 = 10_000;

const READABLE_PRAGMAS: [&str; 5] = ["data_version", "table_info", "table_xinfo", "foreign_key_list", "index_list"];
/// The tables an error lists for an agent that guessed a name.
const AGENT_TABLES: [&str; 11] = [
    "sessions",
    "events",
    "events_fts",
    "events_exact",
    "requests",
    "usage_by_role",
    "session_context",
    "dreams",
    "dream_sessions",
    "notes",
    "note_sources",
];

/// The rows a statement returned, each a JSON object keyed by column name.
#[derive(Debug, Clone, PartialEq)]
pub struct QueryResult {
    pub rows: Vec<serde_json::Map<String, serde_json::Value>>,
    /// Whether [`DEFAULT_ROWS`] cut the result short.
    pub cut_short: bool,
}

/// Runs one read-only SQL statement over `conn`.
///
/// A statement without a `LIMIT` returns at most [`DEFAULT_ROWS`] rows. Statements can call `websearch(text)`, which
/// returns the FTS5 `MATCH` expression for a query in web-search syntax.
///
/// # Errors
///
/// Returns [`Error::Validation`] for an unknown table or column and for a statement that runs too long, and
/// [`Error::Sqlite`] for any other failure, including an attempt to write.
pub fn run_query(conn: &mut Connection, sql: &str) -> Result<QueryResult> {
    run_query_within(conn, sql, TIME_LIMIT)
}

fn run_query_within(conn: &mut Connection, sql: &str, time_limit: Duration) -> Result<QueryResult> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC | FunctionFlags::SQLITE_INNOCUOUS;
    conn.create_scalar_function("websearch", 1, flags, |ctx| Ok(websearch(&ctx.get::<String>(0)?)))?;

    let started = Instant::now();
    conn.progress_handler(STEPS_PER_CLOCK_CHECK, Some(move || started.elapsed() >= time_limit))?;
    conn.authorizer(Some(|ctx: AuthContext<'_>| authorize(&ctx)))?;
    let result = read_rows(conn, sql);
    // The schema lookup below prepares statements of its own, so both guards come off first.
    conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>)?;
    conn.progress_handler(0, None::<fn() -> bool>)?;
    result.map_err(|err| if let Error::Sqlite(err) = err { explain(conn, err, time_limit) } else { err })
}

fn read_rows(conn: &Connection, sql: &str) -> Result<QueryResult> {
    let row_limit = if sets_a_limit(sql) { usize::MAX } else { DEFAULT_ROWS };
    let mut stmt = conn.prepare(sql)?;
    let columns: Vec<String> = stmt.column_names().map(str::to_owned).collect();
    if let Some(repeated) =
        columns.iter().enumerate().find_map(|(at, name)| columns.iter().take(at).find(|n| *n == name))
    {
        return Err(Error::Validation(format!(
            "two result columns are named `{repeated}`, and a row holds one value for each name. Rename one with `AS`"
        )));
    }
    let mut rows = stmt.query([])?;
    let mut read = Vec::new();
    while let Some(row) = rows.next()? {
        if read.len() == row_limit {
            return Ok(QueryResult { rows: read, cut_short: true });
        }
        let mut object = serde_json::Map::new();
        for (index, name) in columns.iter().enumerate() {
            object.insert(name.clone(), to_json(row.get_ref(index)?));
        }
        read.push(object);
    }
    Ok(QueryResult { rows: read, cut_short: false })
}

/// Checks whether `sql` has a `LIMIT` outside its string literals.
fn sets_a_limit(sql: &str) -> bool {
    sql.split('\'')
        .step_by(2)
        .flat_map(|code| code.split(|c: char| !c.is_alphanumeric() && c != '_'))
        .any(|word| word.eq_ignore_ascii_case("limit"))
}

/// Refuses what a read-only connection alone would let through, such as `VACUUM INTO` and `ATTACH`.
fn authorize(ctx: &AuthContext<'_>) -> Authorization {
    let reads = matches!(
        ctx.action,
        AuthAction::Select | AuthAction::Read { .. } | AuthAction::Function { .. } | AuthAction::Recursive
    ) || matches!(ctx.action, AuthAction::Pragma { pragma_name, .. } if READABLE_PRAGMAS.contains(&pragma_name));
    if reads { Authorization::Allow } else { Authorization::Deny }
}

fn explain(conn: &Connection, err: rusqlite::Error, time_limit: Duration) -> Error {
    if err.sqlite_error_code() == Some(ErrorCode::OperationInterrupted) {
        return Error::Validation(format!(
            "stopped after {} seconds. Search through events_fts or events_exact, or add conditions",
            time_limit.as_secs()
        ));
    }
    let message = err.to_string();
    if !message.contains("no such column") && !message.contains("no such table") {
        return Error::Sqlite(err);
    }
    let mut lines = vec![message, "Tables and columns:".to_owned()];
    for table in AGENT_TABLES {
        if let Ok(columns) = table_columns(conn, table)
            && !columns.is_empty()
        {
            lines.push(format!("  {table}({})", columns.join(", ")));
        }
    }
    Error::Validation(lines.join("\n"))
}

fn to_json(value: ValueRef<'_>) -> serde_json::Value {
    match value {
        ValueRef::Null => serde_json::Value::Null,
        ValueRef::Integer(number) => number.into(),
        ValueRef::Real(number) => serde_json::Number::from_f64(number)
            .map_or_else(|| serde_json::Value::String(number.to_string()), serde_json::Value::Number),
        ValueRef::Text(bytes) => String::from_utf8_lossy(bytes).into(),
        ValueRef::Blob(bytes) => format!("[{} bytes]", bytes.len()).into(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use rusqlite::Connection;
    use serde_json::json;

    use super::{DEFAULT_ROWS, run_query, run_query_within};
    use crate::log::open_log;

    /// A log with `events` user messages that each hold their number.
    fn log_with(events: usize) -> Connection {
        let conn = open_log(Path::new(":memory:")).expect("open");
        conn.execute("INSERT INTO sessions (id, harness, project, cwd) VALUES ('s', 'claude', '/p', '/p')", [])
            .expect("session");
        for seq in 0..events {
            conn.execute(
                "INSERT INTO events (session_id, seq, at, kind, content) VALUES ('s', ?1, '2026-12-01T00:00:00Z', 'user', 'message ' || ?1)",
                [i64::try_from(seq).expect("small")],
            )
            .expect("event");
        }
        conn
    }

    #[test]
    fn a_statement_without_a_limit_returns_the_first_rows_and_says_more_exist() {
        // Setup
        let mut conn = log_with(DEFAULT_ROWS + 1);

        // Execute
        let unlimited = run_query(&mut conn, "SELECT content FROM events WHERE content <> 'limit'").expect("no limit");
        let limited = run_query(&mut conn, "SELECT content FROM events limit 11").expect("own limit");
        let few = run_query(&mut conn, "SELECT content FROM events WHERE seq < 10").expect("exactly the default");

        // Assert
        assert_eq!((unlimited.rows.len(), unlimited.cut_short), (10, true));
        assert_eq!((limited.rows.len(), limited.cut_short), (11, false));
        assert_eq!((few.rows.len(), few.cut_short), (10, false));
    }

    #[test]
    fn two_result_columns_with_one_name_are_refused_until_one_is_renamed() {
        // Setup
        let mut conn = log_with(1);
        let join = "FROM events e JOIN sessions s ON s.id = e.session_id";

        // Execute
        let refused =
            run_query(&mut conn, &format!("SELECT e.id, s.id {join}")).expect_err("repeated name").to_string();
        let renamed = run_query(&mut conn, &format!("SELECT e.id, s.id AS session {join}")).expect("distinct names");

        // Assert
        assert!(refused.contains("two result columns are named `id`"), "{refused}");
        assert_eq!(renamed.rows[0].len(), 2);
    }

    #[test]
    fn every_kind_of_write_is_refused() {
        // Setup
        let mut conn = log_with(1);
        let copy = std::env::temp_dir().join(format!("oneironautics-copy-{}.db", std::process::id()));
        let writes = [
            "INSERT INTO notes (dream_id, note) VALUES (1, 'n')".to_owned(),
            "UPDATE events SET content = ''".to_owned(),
            "DELETE FROM events".to_owned(),
            "DROP TABLE events".to_owned(),
            "PRAGMA writable_schema = 1".to_owned(),
            format!("ATTACH '{}' AS other", copy.display()),
            format!("VACUUM INTO '{}'", copy.display()),
        ];

        // Execute
        let allowed: Vec<&String> = writes.iter().filter(|sql| run_query(&mut conn, sql).is_ok()).collect();

        // Assert
        assert_eq!(allowed, Vec::<&String>::new());
        assert!(!copy.exists());
        assert_eq!(run_query(&mut conn, "SELECT content FROM events").expect("still there").rows.len(), 1);
    }

    #[test]
    fn a_guessed_name_is_answered_with_the_schema() {
        // Setup
        let mut conn = log_with(0);

        // Execute
        let column = run_query(&mut conn, "SELECT text FROM events").expect_err("no such column").to_string();
        let table = run_query(&mut conn, "SELECT * FROM messages").expect_err("no such table").to_string();
        let syntax = run_query(&mut conn, "SELEC 1").expect_err("syntax").to_string();

        // Assert
        assert!(column.contains("events(id, session_id, seq, at, kind, tool, call_id, content)"), "{column}");
        assert!(table.contains("sessions(id, harness"), "{table}");
        assert!(!syntax.contains("Tables and columns"), "{syntax}");
    }

    #[test]
    fn a_statement_that_runs_too_long_is_stopped() {
        // Setup
        let mut conn = log_with(0);
        let endless = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) SELECT COUNT(*) FROM n";
        let long = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 50000) SELECT COUNT(*) AS n FROM n";

        // Execute
        let in_time = run_query(&mut conn, long);
        let stopped = run_query_within(&mut conn, endless, Duration::from_millis(20));
        let after = run_query(&mut conn, "SELECT 1 AS one");

        // Assert
        assert_eq!(in_time.expect("well within the limit").rows[0]["n"], json!(50_000));
        assert!(stopped.expect_err("too long").to_string().contains("stopped after"));
        assert_eq!(after.expect("the guard is gone").rows[0]["one"], json!(1));
    }

    #[test]
    fn values_print_as_json_and_blobs_as_their_size() {
        // Setup
        let mut conn = log_with(0);

        // Execute
        let result =
            run_query(&mut conn, "SELECT 1 AS i, 1.5 AS r, 'x' AS t, NULL AS n, X'0102' AS b").expect("select");

        // Assert
        assert_eq!(
            serde_json::Value::from(result.rows[0].clone()),
            json!({"i": 1, "r": 1.5, "t": "x", "n": null, "b": "[2 bytes]"})
        );
    }
}
