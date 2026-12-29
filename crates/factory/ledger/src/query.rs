//! One read-only SQL statement over the factory's database.

use std::path::Path;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, params};

use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{Change, IssueId, RepoId};

use super::DbResult as _;
use super::state::{PULL_REQUEST_SUBJECT_PREFIX, read_changes, stored_issue};

/// The rows a statement returned, as text. A `NULL` is empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

/// A connection that cannot write to the database it reads.
#[derive(Debug)]
pub struct StateReader {
    conn: Connection,
}

impl StateReader {
    /// Opens the database at `path` without creating or migrating it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] when there is no readable database at `path`.
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).db()?;
        Ok(Self { conn })
    }

    /// Returns the `newest` changes to `issue` of `repo`, oldest first: those to the issue, to its pull requests, and to
    /// the agents on either.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] when the changes cannot be read.
    pub fn changes_about(&self, repo: &RepoId, issue: &IssueId, newest: u32) -> Result<Vec<Change>> {
        // An agent's subject is the work it is on, a `/`, and its name. `0` is the character after `/`.
        let mut stmt = self
            .conn
            .prepare(
                "WITH works(work) AS (
                     VALUES (?2)
                     UNION ALL
                     SELECT ?5 || number FROM pull_requests WHERE repo = ?1 AND issue = ?3
                 )
                 SELECT id, CAST(strftime('%s', at) AS INTEGER), repo, subject, field, old, new, reason
                 FROM works CROSS JOIN changes ON changes.repo = ?1 AND subject = work
                 UNION ALL
                 SELECT id, CAST(strftime('%s', at) AS INTEGER), repo, subject, field, old, new, reason
                 FROM works CROSS JOIN changes
                     ON changes.repo = ?1 AND subject >= work || '/' AND subject < work || '0'
                 ORDER BY id DESC LIMIT ?4",
            )
            .db()?;
        let mut changes = read_changes(
            &mut stmt,
            params![repo.to_string(), issue.to_string(), stored_issue(issue), newest, PULL_REQUEST_SUBJECT_PREFIX],
        )?;
        changes.reverse();
        Ok(changes)
    }

    /// Runs `sql` and returns every row.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] when `sql` could write, and [`Error::Database`] when it is not one valid
    /// statement.
    pub fn query(&self, sql: &str) -> Result<Table> {
        let mut statement = self.conn.prepare(sql).db()?;
        if !statement.readonly() {
            return Err(Error::Validation("`egregore state` only reads, and this statement writes".to_owned()));
        }
        let columns: Vec<String> = statement.column_names().map(str::to_owned).collect();
        let rows = statement
            .query_map([], |row| (0..columns.len()).map(|column| row.get_ref(column).map(cell)).collect())
            .db()?
            .collect::<rusqlite::Result<_>>()
            .db()?;
        Ok(Table { columns, rows })
    }
}

fn cell(value: ValueRef<'_>) -> String {
    match value {
        ValueRef::Null => String::new(),
        ValueRef::Integer(number) => number.to_string(),
        ValueRef::Real(number) => number.to_string(),
        ValueRef::Text(text) => String::from_utf8_lossy(text).into_owned(),
        ValueRef::Blob(bytes) => format!("<{} bytes>", bytes.len()),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use egregore_factory_rules::daemon::work_state::WaitsOn;
    use egregore_factory_rules::ports::{
        Change, ChangeEntry, IssueId, PullRequestObservation, RepoId, StateStore as _, WaitObservation,
    };

    use super::{StateReader, Table};
    use crate::SqliteLedger;

    fn database(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("egregore-state-{name}-{}.db", std::process::id()));
        drop(std::fs::remove_file(&path));
        path
    }

    #[test]
    fn the_history_of_an_issue_takes_its_pull_requests_and_agents_and_nothing_of_another_issue_or_project() {
        // Setup
        let path = database("history");
        let ledger = SqliteLedger::open(&path).expect("ledger");
        let repo = |name| RepoId::parse(name).expect("repo");
        let pull_request = |number, issue| PullRequestObservation {
            number,
            issue: Some(issue),
            head_sha: "abc".to_owned(),
            ci: "passed".to_owned(),
            ci_run: None,
            review: None,
        };
        let open = [pull_request(7, IssueId::GitHub(4)), pull_request(70, IssueId::GitHub(42))];
        ledger.observe_pull_requests(&repo("acme/app"), &open, &[], 10).expect("pull requests");
        let subjects = [
            ("acme/app", "#4"),
            ("acme/app", "#4/scribe"),
            ("acme/app", "PR 7/reader"),
            ("acme/app", "#42"),
            ("acme/app", "#42/scribe"),
            ("acme/app", "PR 70/reader"),
            ("acme/other", "#4"),
            ("acme/other", "PR 7"),
        ];
        for (project, subject) in subjects {
            let entry = ChangeEntry {
                repo: Some(repo(project)),
                subject: subject.to_owned(),
                field: "state".to_owned(),
                old: None,
                new: Some("working".to_owned()),
                reason: None,
            };
            ledger.record_change(&entry, 20).expect("change");
        }
        let reader = StateReader::open(&path).expect("reader");

        // Execute
        let read = |newest| reader.changes_about(&repo("acme/app"), &IssueId::GitHub(4), newest).expect("history");
        let (history, newest) = (read(100), read(2));

        // Assert
        // The first observation of a pull request records one change of its own.
        let expected = ["PR 7", "#4", "#4/scribe", "PR 7/reader"];
        let subjects =
            |changes: &[Change]| changes.iter().map(|change| change.entry.subject.clone()).collect::<Vec<_>>();
        assert_eq!(subjects(&history), expected);
        assert_eq!(subjects(&newest), ["#4/scribe", "PR 7/reader"]);
    }

    #[test]
    fn the_history_of_a_linear_issue_takes_its_pull_request() {
        // Setup
        let path = database("linear-history");
        let ledger = SqliteLedger::open(&path).expect("ledger");
        let repo = RepoId::parse("acme/app").expect("repo");
        let issue = IssueId::Linear("OPS-7".to_owned());
        let pull_request = PullRequestObservation {
            number: 12,
            issue: Some(issue.clone()),
            head_sha: "abc".to_owned(),
            ci: "passed".to_owned(),
            ci_run: None,
            review: None,
        };
        ledger.observe_pull_requests(&repo, &[pull_request], &[], 10).expect("pull requests");

        // Execute
        let history = StateReader::open(&path).expect("reader").changes_about(&repo, &issue, 100).expect("history");

        // Assert
        let subjects: Vec<_> = history.iter().map(|change| change.entry.subject.as_str()).collect();
        assert_eq!(subjects, ["PR 12"]);
    }

    #[test]
    fn a_statement_returns_its_columns_and_rows_as_text() {
        // Setup
        let path = database("read");
        let ledger = SqliteLedger::open(&path).expect("ledger");
        let wait = WaitObservation {
            work: "#8".to_owned(),
            condition: "open_blockers".to_owned(),
            waits_on: WaitsOn::Egregore,
            reason: "blocked by #7".to_owned(),
            until: None,
        };
        ledger.observe_waits(&RepoId::parse("acme/app").expect("repo"), &[wait], 0).expect("wait");

        // Execute
        let read =
            StateReader::open(&path).and_then(|state| state.query("SELECT work, reason, NULL AS n, 2 FROM waits"));

        // Assert
        let text = |cells: [&str; 4]| cells.map(str::to_owned).to_vec();
        let expected =
            Table { columns: text(["work", "reason", "n", "2"]), rows: vec![text(["#8", "blocked by #7", "", "2"])] };
        assert_eq!(read.expect("rows"), expected);
    }

    #[test]
    fn a_write_a_second_statement_or_a_missing_database_is_refused() {
        // Setup
        let path = database("refuse");
        drop(SqliteLedger::open(&path).expect("ledger"));
        let state = StateReader::open(&path).expect("reader");

        // Execute
        let write = state.query("DELETE FROM changes");
        let two = state.query("SELECT 1; SELECT 2");
        let missing = StateReader::open(&database("missing"));

        // Assert
        assert!(write.expect_err("a write").to_string().contains("only reads"));
        assert!(two.is_err(), "{two:?}");
        assert!(missing.is_err());
    }
}
