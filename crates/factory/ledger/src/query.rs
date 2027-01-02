//! One read-only SQL statement over the factory's database.

use std::path::Path;
use std::time::Instant;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, params};

use egregore_contracts::metrics::STEPS_PER_CLOCK_CHECK;
use egregore_contracts::work::{MergedPullRequest, Step, WaitsOn, WorkStepChange};
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{Change, IssueId, RepoId};

use super::DbResult as _;
use super::state::{PULL_REQUEST_SUBJECT_PREFIX, read_changes, stored_issue};
use super::{pr_number_from_sql, sql_to_epoch};

/// The rows a statement returned, as text. A `NULL` is empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

/// A connection that cannot write to the database it reads.
#[derive(Debug)]
pub struct StateReader {
    pub(crate) conn: Connection,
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

    /// Stops every later read with an error at `deadline`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] when SQLite does not take the deadline.
    pub fn stop_at(&mut self, deadline: Instant) -> Result<()> {
        self.conn.progress_handler(STEPS_PER_CLOCK_CHECK, Some(move || Instant::now() >= deadline)).db()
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

    /// Returns each move of `issue` of `repo` to another step, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] when the moves cannot be read, or when one names a step or a party that this release
    /// does not know.
    pub fn step_changes_about(&self, repo: &RepoId, issue: &IssueId) -> Result<Vec<WorkStepChange>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT new, CAST(strftime('%s', at) AS INTEGER), waited_on FROM step_changes
                 WHERE repo = ?1 AND issue = ?2 ORDER BY id",
            )
            .db()?;
        let rows = stmt
            .query_map([repo.to_string(), issue.to_string()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?))
            })
            .db()?;
        rows.map(|row| {
            let (step, at, waited_on) = row.db()?;
            let step = Step::parse(&step).ok_or_else(|| Error::Database(format!("unknown step `{step}`")))?;
            let known = |who: String| {
                WaitsOn::parse(&who).ok_or_else(|| Error::Database(format!("unknown party `{who}` in a step change")))
            };
            Ok(WorkStepChange { step, at: sql_to_epoch(at)?, waited_on: waited_on.map(known).transpose()? })
        })
        .collect()
    }

    /// Returns the `newest` pull requests that merged, in every repository, the newest merge first. Leaves out those that
    /// an earlier release recorded, which stored no title, link, or merge time.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] when the pull requests cannot be read.
    pub fn merged_pull_requests(&self, newest: u32) -> Result<Vec<MergedPullRequest>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT repo, number, title, url, CAST(strftime('%s', merged_at) AS INTEGER) FROM pull_requests
                 WHERE state = 'merged' AND merged_at IS NOT NULL
                 ORDER BY merged_at DESC, repo, number DESC LIMIT ?1",
            )
            .db()?;
        let rows = stmt
            .query_map([newest], |r| Ok((r.get(0)?, r.get::<_, i64>(1)?, r.get(2)?, r.get(3)?, r.get::<_, i64>(4)?)))
            .db()?;
        rows.map(|row| {
            let (project, number, title, url, merged_at) = row.db()?;
            let (number, merged_at) = (pr_number_from_sql(number)?, sql_to_epoch(merged_at)?);
            Ok(MergedPullRequest { project, number, title, url, merged_at })
        })
        .collect()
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
    use std::time::{Duration, Instant};

    use egregore_contracts::work::{MergedPullRequest, Step, WaitsOn, WorkStepChange};
    use egregore_factory_rules::error::Error;
    use egregore_factory_rules::ports::{
        Change, ChangeEntry, ClosedObservation, IssueId, PullRequestEnding, PullRequestObservation, RepoId,
        StateStore as _, StepObservation, WaitObservation,
    };
    use egregore_test_support::TempDatabase;

    use super::{StateReader, Table};
    use crate::SqliteLedger;

    #[test]
    fn a_read_ends_with_an_error_after_the_deadline_and_with_its_rows_before_it() {
        // Setup
        let path = TempDatabase::new("read-deadline").expect("database");
        drop(SqliteLedger::open(&path).expect("ledger"));
        let long =
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 100000) SELECT max(i) FROM n";
        let read_until = |deadline| {
            let mut reader = StateReader::open(&path).expect("reader");
            reader.stop_at(deadline).expect("deadline");
            reader.query(long)
        };

        // Execute
        let late = read_until(Instant::now());
        let in_time = read_until(Instant::now() + Duration::from_secs(3_600));

        // Assert
        assert!(matches!(late, Err(Error::Database(_))), "{late:?}");
        assert_eq!(in_time.expect("rows").rows, [["100000"]]);
    }

    #[test]
    fn the_history_of_an_issue_takes_its_pull_requests_and_agents_and_nothing_of_another_issue_or_project() {
        // Setup
        let path = TempDatabase::new("history").expect("database");
        let ledger = SqliteLedger::open(&path).expect("ledger");
        let repo = |name| RepoId::parse(name).expect("repo");
        let pull_request = |number, issue| PullRequestObservation {
            opened_at: None,
            title: "Load the manifest".to_owned(),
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
        let path = TempDatabase::new("linear-history").expect("database");
        let ledger = SqliteLedger::open(&path).expect("ledger");
        let repo = RepoId::parse("acme/app").expect("repo");
        let issue = IssueId::Linear("OPS-7".to_owned());
        let pull_request = PullRequestObservation {
            opened_at: None,
            title: "Load the manifest".to_owned(),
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
    fn the_step_changes_of_a_github_or_linear_issue_are_its_own_and_oldest_first() {
        // Setup
        let path = TempDatabase::new("steps").expect("database");
        let ledger = SqliteLedger::open(&path).expect("ledger");
        let repo = |name| RepoId::parse(name).expect("repo");
        let see = |project, issue: &str, step, waits_on, at| {
            let seen = StepObservation { issue: issue.to_owned(), step, waits_on };
            ledger.observe_steps(&repo(project), &[seen], at).expect("step");
        };
        see("acme/app", "#4", Step::Spec, None, 10);
        see("acme/app", "#42", Step::Merged, None, 10);
        see("acme/other", "#4", Step::Merged, None, 10);
        see("acme/app", "OPS-4", Step::Queued, Some(WaitsOn::Egregore), 10);
        see("acme/app", "#4", Step::SpecReview, Some(WaitsOn::Aeon), 20);
        see("acme/app", "OPS-4", Step::Implementation, None, 25);
        see("acme/app", "#4", Step::Implementation, None, 30);
        let reader = StateReader::open(&path).expect("reader");

        // Execute
        let read = |issue| reader.step_changes_about(&repo("acme/app"), &issue).expect("steps");
        let (github, linear) = (read(IssueId::GitHub(4)), read(IssueId::Linear("OPS-4".to_owned())));

        // Assert
        let moved = |step, at, waited_on| WorkStepChange { step, at, waited_on };
        assert_eq!(
            github,
            [
                moved(Step::Spec, 10, None),
                moved(Step::SpecReview, 20, None),
                moved(Step::Implementation, 30, Some(WaitsOn::Aeon)),
            ]
        );
        assert_eq!(linear, [moved(Step::Queued, 10, None), moved(Step::Implementation, 25, Some(WaitsOn::Egregore))]);
    }

    #[test]
    fn a_step_change_with_words_that_name_no_step_or_party_is_an_error() {
        // Setup
        let path = TempDatabase::new("unknown-steps").expect("database");
        drop(SqliteLedger::open(&path).expect("ledger"));
        let repo = RepoId::parse("acme/app").expect("repo");
        let conn = rusqlite::Connection::open(&path).expect("database");
        for (issue, step, waited_on) in [("#1", "nowhere", "aeon"), ("#2", "spec", "nobody")] {
            conn.execute(
                "INSERT INTO step_changes (at, repo, issue, new, waited_on) VALUES ('2026-12-22T20:04:00Z', 'acme/app', ?1, ?2, ?3)",
                [issue, step, waited_on],
            )
            .expect("row");
        }
        let reader = StateReader::open(&path).expect("reader");

        // Execute
        let read = [1, 2].map(|number| reader.step_changes_about(&repo, &IssueId::GitHub(number)));

        // Assert
        let errors = read.map(|read| read.expect_err("unknown words").to_string());
        assert!(errors[0].contains("nowhere") && errors[1].contains("nobody"), "{errors:?}");
    }

    fn see(ledger: &SqliteLedger, project: &str, numbers: &[u64]) {
        let open: Vec<_> = numbers
            .iter()
            .map(|number| PullRequestObservation {
                opened_at: None,
                title: "Load the manifest".to_owned(),
                number: *number,
                issue: None,
                head_sha: "abc".to_owned(),
                ci: "passed".to_owned(),
                ci_run: None,
                review: None,
            })
            .collect();
        ledger.observe_pull_requests(&RepoId::parse(project).expect("repo"), &open, &[], 10).expect("open");
    }

    fn end(ledger: &SqliteLedger, project: &str, number: u64, (ending, ended_at): (PullRequestEnding, u64)) {
        let (title, url) = (format!("Title of {number}"), format!("https://github.com/{project}/pull/{number}"));
        let ended = ClosedObservation { number, ending, title, url, ended_at };
        ledger.observe_pull_requests(&RepoId::parse(project).expect("repo"), &[], &[ended], 900).expect("closed");
    }

    #[test]
    fn a_merged_pull_request_keeps_its_title_link_and_merge_time_and_a_closed_one_is_not_listed() {
        // Setup
        let path = TempDatabase::new("merged").expect("database");
        let ledger = SqliteLedger::open(&path).expect("ledger");
        see(&ledger, "acme/app", &[7, 8, 9]);
        see(&ledger, "acme/web", &[7]);
        end(&ledger, "acme/app", 7, (PullRequestEnding::Merged, 100));
        end(&ledger, "acme/app", 8, (PullRequestEnding::Closed, 400));
        end(&ledger, "acme/web", 7, (PullRequestEnding::Merged, 300));
        let reader = StateReader::open(&path).expect("reader");

        // Execute
        let (all, newest) = (reader.merged_pull_requests(10), reader.merged_pull_requests(1));

        // Assert
        let merged = |project: &str, merged_at| MergedPullRequest {
            project: project.to_owned(),
            number: 7,
            title: "Title of 7".to_owned(),
            url: format!("https://github.com/{project}/pull/7"),
            merged_at,
        };
        assert_eq!(all.expect("merged"), [merged("acme/web", 300), merged("acme/app", 100)]);
        assert_eq!(newest.expect("newest"), [merged("acme/web", 300)]);
    }

    #[test]
    fn a_ledger_from_before_the_titles_opens_and_lists_no_older_merge() {
        // Setup
        let path = TempDatabase::new("untitled").expect("database");
        let ledger = SqliteLedger::open(&path).expect("ledger");
        see(&ledger, "acme/app", &[7, 8]);
        end(&ledger, "acme/app", 7, (PullRequestEnding::Merged, 100));
        drop(ledger);
        rusqlite::Connection::open(&path)
            .expect("database")
            .execute_batch(
                "ALTER TABLE pull_requests DROP COLUMN title; ALTER TABLE pull_requests DROP COLUMN url;
                 ALTER TABLE pull_requests DROP COLUMN merged_at;",
            )
            .expect("earlier ledger");

        // Execute
        let upgraded = SqliteLedger::open(&path).expect("upgrade");
        end(&upgraded, "acme/app", 8, (PullRequestEnding::Merged, 200));
        let merged = StateReader::open(&path).expect("reader").merged_pull_requests(10).expect("merged");

        // Assert
        assert_eq!(merged.iter().map(|merged| merged.number).collect::<Vec<_>>(), [8]);
    }

    #[test]
    fn a_statement_returns_its_columns_and_rows_as_text() {
        // Setup
        let path = TempDatabase::new("read").expect("database");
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
        let path = TempDatabase::new("refuse").expect("database");
        drop(SqliteLedger::open(&path).expect("ledger"));
        let state = StateReader::open(&path).expect("reader");

        // Execute
        let write = state.query("DELETE FROM changes");
        let two = state.query("SELECT 1; SELECT 2");
        let missing = StateReader::open(&TempDatabase::new("missing").expect("database"));

        // Assert
        assert!(write.expect_err("a write").to_string().contains("only reads"));
        assert!(two.is_err(), "{two:?}");
        assert!(missing.is_err());
    }
}
