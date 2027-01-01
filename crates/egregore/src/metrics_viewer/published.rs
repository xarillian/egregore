//! An in-memory database that holds only the published tables, and the queries that run on it.
//!
//! A query never runs on a connection that can reach a store. SQLite authorizes a read by the name of a table, and a
//! query can give any table the name of a published one, so an authorizer alone does not keep the stores apart.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use egregore_contracts::Result;
use egregore_contracts::error::Error;
use egregore_contracts::metrics::{
    ColumnKind, MAX_ROWS, MetricsAnswer, MetricsValue, PUBLISHED_TABLES, PublishedTable, QUERY_TIME_LIMIT,
};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::limits::Limit;
use rusqlite::types::{Value, ValueRef};
use rusqlite::{Connection, ErrorCode, Row, Statement, ToSql, params_from_iter};

/// How many bytes of values one answer holds at most.
const MAX_ANSWER_BYTES: usize = 4 * 1024 * 1024;
/// How many bytes one value holds at most.
const MAX_VALUE_BYTES: i32 = 64 * 1024;
/// How many bytes the pattern of a `LIKE` or `GLOB` holds at most.
const MAX_PATTERN_BYTES: i32 = 1024;
/// How many SQLite virtual machine steps pass between two looks at the clock. A call of `instr` or `LIKE` is one step,
/// however long its values are, so the limits on a value and a pattern bound what each step costs.
const QUERY_STEPS_PER_CLOCK_CHECK: i32 = 100;
/// How many inserted rows pass between deadline checks while replacing a table.
const FILL_ROWS_PER_CLOCK_CHECK: usize = 128;

const SINCE: &str = ":since";
const PROJECT: &str = ":project";

const ONE_SELECT: &str = "a query is one `select` on the published tables";

/// Indexes on the in-memory published tables for dashboard filters and joins.
const PUBLISHED_INDEXES: &str = r"
CREATE INDEX idx_pub_skill_uses_day_project ON skill_uses (day, project);
CREATE INDEX idx_pub_skill_uses_skill ON skill_uses (skill, day);
CREATE INDEX idx_pub_tokens_day_project ON tokens (day, project);
CREATE INDEX idx_pub_tokens_project_day ON tokens (project, day);
CREATE INDEX idx_pub_sessions_day_project ON sessions (day, project);
CREATE INDEX idx_pub_tool_calls_day_project ON tool_calls (day, project);
CREATE INDEX idx_pub_reviews_day_project ON reviews (day, project);
CREATE INDEX idx_pub_answers_day_project ON answers (day, project);
CREATE INDEX idx_pub_snags_day_project ON snags (day, project);
CREATE INDEX idx_pub_issues_issue ON issues (issue);
CREATE INDEX idx_pub_issues_project ON issues (project);
CREATE INDEX idx_pub_pull_requests_project ON pull_requests (project);
CREATE INDEX idx_pub_pull_requests_issue ON pull_requests (issue);
CREATE INDEX idx_pub_runs_project_started ON runs (project, started);
CREATE INDEX idx_pub_runs_issue ON runs (issue);
CREATE INDEX idx_pub_step_changes_project_since ON step_changes (project, since);
CREATE INDEX idx_pub_step_changes_issue ON step_changes (issue);
CREATE INDEX idx_pub_usage_limits_time ON usage_limits (time);
";

/// The values of the parameters that every query can name.
#[derive(Debug, Clone)]
pub(super) struct Parameters {
    /// A calendar day, or the empty text, which sorts before every day.
    pub(super) since: String,
    /// The published name of a project.
    pub(super) project: Option<String>,
}

/// The isolated in-memory published tables, kept read-only except during [`Self::replace`] and [`Self::clear`].
#[derive(Debug)]
pub(super) struct PublishedDatabase {
    conn: Connection,
}

impl PublishedDatabase {
    /// Creates every published table empty with its query indexes and limits.
    pub(super) fn new() -> Result<Self> {
        let conn = Connection::open_in_memory().db()?;
        conn.execute_batch(&schema()).db()?;
        conn.execute_batch(PUBLISHED_INDEXES).db()?;
        conn.set_limit(Limit::SQLITE_LIMIT_LENGTH, MAX_VALUE_BYTES).db()?;
        conn.set_limit(Limit::SQLITE_LIMIT_LIKE_PATTERN_LENGTH, MAX_PATTERN_BYTES).db()?;
        conn.execute_batch("PRAGMA query_only = ON;").db()?;
        Ok(Self { conn })
    }

    /// Returns the published tables that `sql` reads.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] unless `sql` is one `select` on the published tables whose only parameters are
    /// `:since` and `:project`, or if `deadline` passes.
    pub(super) fn tables_read_by(&mut self, sql: &str, deadline: Instant) -> Result<BTreeSet<&'static str>> {
        let read = Arc::new(Mutex::new(BTreeSet::new()));
        self.with_query_guards(&read, deadline, |conn| {
            check(&conn.prepare(sql).map_err(|err| refusal(&err))?)?;
            Ok(())
        })?;
        let tables = read.lock().unwrap_or_else(PoisonError::into_inner).clone();
        Ok(tables)
    }

    /// Replaces every row of `table` atomically, stopping with an error if `deadline` passes.
    pub(super) fn replace(&mut self, table: &str, rows: Vec<Vec<Value>>, deadline: Instant) -> Result<()> {
        check_time(deadline)?;
        let Some(spec) = published_table(table) else {
            return Err(Error::Database(format!("nothing fills the published table `{table}`")));
        };
        let name = spec.name;
        self.with_writes(|conn| {
            let copy = conn.transaction().db()?;
            copy.execute(&format!("DELETE FROM {name}"), []).db()?;
            if let Some(first) = rows.first() {
                let places = vec!["?"; first.len()].join(", ");
                let mut insert = copy.prepare(&format!("INSERT INTO {name} VALUES ({places})")).db()?;
                for (index, row) in rows.into_iter().enumerate() {
                    if index % FILL_ROWS_PER_CLOCK_CHECK == 0 {
                        check_time(deadline)?;
                    }
                    insert.execute(params_from_iter(row)).db()?;
                }
            }
            copy.commit().db()
        })
    }

    /// Empties each published table in `tables`.
    pub(super) fn clear(&mut self, tables: &[&str]) -> Result<()> {
        if tables.is_empty() {
            return Ok(());
        }
        self.with_writes(|conn| {
            let tx = conn.transaction().db()?;
            for table in tables {
                let Some(spec) = published_table(table) else {
                    return Err(Error::Database(format!("nothing clears the published table `{table}`")));
                };
                tx.execute(&format!("DELETE FROM {}", spec.name), []).db()?;
            }
            tx.commit().db()
        })
    }

    /// Runs `sql` on the filled tables, stopping at `deadline`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `sql` is not what [`PublishedDatabase::tables_read_by`] accepts, does not
    /// evaluate, or runs past `deadline`.
    pub(super) fn run(&mut self, sql: &str, parameters: &Parameters, deadline: Instant) -> Result<MetricsAnswer> {
        let ignored = Arc::default();
        self.with_query_guards(&ignored, deadline, |conn| {
            let mut statement = conn.prepare(sql).map_err(|err| refusal(&err))?;
            check(&statement)?;
            let columns = statement.column_names().map(str::to_owned).collect::<Vec<_>>();
            bind(&mut statement, SINCE, &parameters.since)?;
            bind(&mut statement, PROJECT, &parameters.project)?;

            let mut answer = MetricsAnswer { columns, rows: Vec::new(), cut_short: false };
            let mut bytes_left = MAX_ANSWER_BYTES;
            let mut rows = statement.raw_query();
            while let Some(row) = rows.next().map_err(|err| refusal(&err))? {
                let values =
                    if answer.rows.len() < MAX_ROWS { read_row(row, &answer.columns, &mut bytes_left)? } else { None };
                let Some(values) = values else {
                    answer.cut_short = true;
                    break;
                };
                answer.rows.push(values);
            }
            Ok(answer)
        })
    }

    /// Temporarily permits internal writes on `self.conn`, always restoring `PRAGMA query_only = ON`.
    fn with_writes<T>(&mut self, write: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        self.conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>).db()?;
        self.conn.progress_handler(0, None::<fn() -> bool>).db()?;
        self.conn.execute_batch("PRAGMA query_only = OFF;").db()?;
        let outcome = write(&mut self.conn);
        let restored = self.conn.execute_batch("PRAGMA query_only = ON;").db();
        match (outcome, restored) {
            (Ok(value), Ok(())) => Ok(value),
            (Err(err), _) => Err(err),
            (Ok(_), Err(err)) => Err(err),
        }
    }

    /// Installs the read-only authorizer and `deadline` progress handler for one SQL prepare or run, then removes both.
    fn with_query_guards<T>(
        &mut self,
        read: &Arc<Mutex<BTreeSet<&'static str>>>,
        deadline: Instant,
        query: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        check_time(deadline)?;
        self.conn.progress_handler(QUERY_STEPS_PER_CLOCK_CHECK, Some(move || Instant::now() >= deadline)).db()?;
        self.authorize(read)?;
        let outcome = query(&self.conn);
        let cleared_auth = self.conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>).db();
        let cleared_progress = self.conn.progress_handler(0, None::<fn() -> bool>).db();
        match (outcome, cleared_auth, cleared_progress) {
            (Ok(value), Ok(()), Ok(())) => Ok(value),
            (Err(err), _, _) => Err(err),
            (_, Err(err), _) => Err(err),
            (_, _, Err(err)) => Err(err),
        }
    }

    /// Allows only reads of the published tables, and adds each table that a statement reads to `read`.
    fn authorize(&mut self, read: &Arc<Mutex<BTreeSet<&'static str>>>) -> Result<()> {
        let read = Arc::clone(read);
        let allows = move |ctx: AuthContext<'_>| {
            let reads_published = if let AuthAction::Read { table_name, column_name } = ctx.action {
                if let Some(table) = published_table(table_name) {
                    read.lock().unwrap_or_else(PoisonError::into_inner).insert(table.name);
                    true
                } else {
                    // SQLite names no column when a query reads none, as `count(*)` does, and then it also reports the
                    // name of a common table expression.
                    column_name.is_empty() && !is_internal(table_name)
                }
            } else {
                matches!(ctx.action, AuthAction::Select | AuthAction::Function { .. } | AuthAction::Recursive)
            };
            if reads_published { Authorization::Allow } else { Authorization::Deny }
        };
        self.conn.authorizer(Some(allows)).db()
    }
}

/// Returns an error that names the time limit once `deadline` has passed.
pub(super) fn check_time(deadline: Instant) -> Result<()> {
    if Instant::now() < deadline { Ok(()) } else { Err(ran_too_long()) }
}

pub(super) fn ran_too_long() -> Error {
    let seconds = QUERY_TIME_LIMIT.as_secs();
    Error::Validation(format!("the query ran longer than {seconds} seconds and was stopped"))
}

fn schema() -> String {
    PUBLISHED_TABLES.iter().fold(String::new(), |mut schema, table| {
        let columns: Vec<String> =
            table.columns.iter().map(|column| format!("{} {}", column.name, sql_type(column.kind))).collect();
        schema.push_str(&format!("CREATE TABLE {} ({}) STRICT;\n", table.name, columns.join(", ")));
        schema
    })
}

const fn sql_type(kind: ColumnKind) -> &'static str {
    match kind {
        ColumnKind::Text => "TEXT",
        ColumnKind::Integer => "INTEGER",
        ColumnKind::Real => "REAL",
    }
}

fn published_table(name: &str) -> Option<&'static PublishedTable> {
    PUBLISHED_TABLES.iter().find(|table| table.name.eq_ignore_ascii_case(name))
}

/// Returns whether `name` is the schema table or a pragma, which every SQLite database has.
fn is_internal(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    ["sqlite_", "pragma_"].iter().any(|prefix| name.starts_with(prefix))
}

fn check(statement: &Statement<'_>) -> Result<()> {
    if !statement.readonly() || statement.is_explain() != 0 {
        return Err(Error::Validation(ONE_SELECT.to_owned()));
    }
    let unknown = (1..=statement.parameter_count())
        .map(|index| statement.parameter_name(index).unwrap_or("?"))
        .find(|name| ![SINCE, PROJECT].contains(name));
    match unknown {
        Some(name) => Err(Error::Validation(format!(
            "the parameters of a query are `{SINCE}` and `{PROJECT}`, and this one also names `{name}`"
        ))),
        None => Ok(()),
    }
}

/// Binds `value` to the parameter `name` if the query names it.
fn bind(statement: &mut Statement<'_>, name: &str, value: &impl ToSql) -> Result<()> {
    match statement.parameter_index(name).db()? {
        Some(index) => statement.raw_bind_parameter(index, value).db(),
        None => Ok(()),
    }
}

/// Reads one value per column and takes their size from `bytes_left`. Returns `None` once nothing is left.
fn read_row(row: &Row<'_>, columns: &[String], bytes_left: &mut usize) -> Result<Option<Vec<MetricsValue>>> {
    let mut values = Vec::with_capacity(columns.len());
    for (index, column) in columns.iter().enumerate() {
        let value = read_value(row.get_ref(index).db()?, column)?;
        let Some(left) = bytes_left.checked_sub(size_of_value(&value)) else {
            return Ok(None);
        };
        *bytes_left = left;
        values.push(value);
    }
    Ok(Some(values))
}

fn read_value(value: ValueRef<'_>, column: &str) -> Result<MetricsValue> {
    Ok(match value {
        ValueRef::Null => MetricsValue::Null,
        ValueRef::Integer(number) => MetricsValue::Integer(number),
        ValueRef::Real(number) => MetricsValue::Real(number),
        ValueRef::Text(text) => MetricsValue::Text(String::from_utf8_lossy(text).into_owned()),
        ValueRef::Blob(_) => {
            return Err(Error::Validation(format!("a query returns text and numbers, and `{column}` is a blob")));
        }
    })
}

fn size_of_value(value: &MetricsValue) -> usize {
    let text = if let MetricsValue::Text(text) = value { text.len() } else { 0 };
    size_of::<MetricsValue>() + text
}

/// Converts a SQLite failure that is not the fault of the query into [`Error::Database`].
trait DbResult<T> {
    fn db(self) -> Result<T>;
}

impl<T> DbResult<T> for rusqlite::Result<T> {
    fn db(self) -> Result<T> {
        self.map_err(|err| Error::Database(err.to_string()))
    }
}

/// Returns why SQLite did not run a query, in words for the person who wrote it.
fn refusal(err: &rusqlite::Error) -> Error {
    if matches!(err, rusqlite::Error::MultipleStatement) {
        return Error::Validation(ONE_SELECT.to_owned());
    }
    let message = if let rusqlite::Error::SqlInputError { msg, .. } | rusqlite::Error::SqliteFailure(_, Some(msg)) = err
    {
        msg.clone()
    } else {
        err.to_string()
    };
    match err.sqlite_error_code() {
        Some(ErrorCode::OperationInterrupted) => ran_too_long(),
        Some(ErrorCode::AuthorizationForStatementDenied) => {
            Error::Validation(format!("{ONE_SELECT} ({message}).\n{}", published_names()))
        }
        _ if message.starts_with("no such") => Error::Validation(format!("{message}.\n{}", published_names())),
        _ => Error::Validation(message),
    }
}

/// Returns each published table with its columns, one to a line.
fn published_names() -> String {
    PUBLISHED_TABLES.iter().fold("The published tables are:".to_owned(), |mut names, table| {
        let columns: Vec<&str> = table.columns.iter().map(|column| column.name).collect();
        names.push_str(&format!("\n{}({})", table.name, columns.join(", ")));
        names
    })
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use egregore_contracts::metrics::QUERY_TIME_LIMIT;

    use super::{Parameters, PublishedDatabase};

    /// Runs `sql` with a deadline 200 ms ahead, and returns why it was refused and how long that took.
    fn refusal(sql: &str) -> (String, Duration) {
        let started = Instant::now();
        let mut database = PublishedDatabase::new().expect("database");
        let parameters = Parameters { since: String::new(), project: None };
        let refused = database.run(sql, &parameters, started + Duration::from_millis(200)).expect_err("too expensive");
        (refused.to_string(), started.elapsed())
    }

    #[test]
    fn a_query_whose_every_step_searches_a_long_text_stops_at_the_limit() {
        // Setup
        let searches = [
            "instr(printf('%.*c', 65000, 'a') || i, printf('%.*c', 30000, 'a') || 'b')",
            "printf('%.*c', 65000, 'a') || i LIKE printf('%.*c', 1000, '%a') || 'b'",
        ];

        // Execute
        let refusals = searches.map(|search| {
            refusal(&format!(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) SELECT sum({search}) FROM n"
            ))
        });

        // Assert
        for (reason, took) in refusals {
            assert!(reason.contains("the query ran longer than 5 seconds and was stopped"), "{reason}");
            assert!(took < QUERY_TIME_LIMIT, "it stopped after {took:?}");
        }
    }

    #[test]
    fn a_value_or_a_pattern_over_its_limit_is_refused() {
        // Setup
        let queries = ["SELECT printf('%.*c', 70000, 'a')", "SELECT 'a' LIKE printf('%.*c', 2000, 'a')"];

        // Execute
        let reasons = queries.map(|sql| refusal(sql).0);

        // Assert
        assert!(reasons[0].contains("too big"), "{}", reasons[0]);
        assert!(reasons[1].contains("pattern too complex"), "{}", reasons[1]);
    }
}
