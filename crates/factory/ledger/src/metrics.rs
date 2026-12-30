//! What the published tables take from the ledger. No row holds a reason, a summary, or any other text of an agent.

use rusqlite::Row;

use egregore_factory_rules::error::Result;

use crate::{DbResult as _, StateReader};

/// A verdict of issue triage or review triage. Times here and below are Unix epoch seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedVerdict {
    /// `issue` or `review`.
    pub kind: String,
    pub repo: String,
    /// The issue or the pull request. It is all the ledger holds of a Linear issue such as `OPS-7`.
    pub target_number: u64,
    pub verdict: String,
    pub at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedSnag {
    pub kind: String,
    /// The repository as the reporter gave it, which may be no `owner/repo`.
    pub repo: String,
    pub model: String,
    pub occurrences: u64,
    pub created_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedIssue {
    pub repo: String,
    /// The issue in its display form, such as `#42` or `OPS-7`.
    pub issue: String,
    pub title: String,
    pub state: String,
    pub opened_at: u64,
    pub closed_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedPullRequest {
    pub repo: String,
    pub number: u64,
    /// The issue in its display form, such as `#42` or `OPS-7`.
    pub issue: Option<String>,
    pub title: Option<String>,
    pub state: String,
    pub opened_at: Option<u64>,
    pub merged_at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedRun {
    pub repo: String,
    /// The issue in its display form, or `None` for a run on a pull request.
    pub issue: Option<String>,
    pub pull_request: Option<u64>,
    /// The `egregore.stage` label of the agent.
    pub stage: Option<String>,
    pub harness: String,
    pub model: Option<String>,
    pub started_at: u64,
    pub ended_at: Option<u64>,
    pub outcome: Option<String>,
}

/// One stay of an issue at a step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedStay {
    pub repo: String,
    /// The issue in its display form, such as `#42` or `OPS-7`.
    pub issue: String,
    /// The words of [`Step::as_str`](egregore_contracts::work::Step::as_str).
    pub step: String,
    /// Who the issue waited on last at the step, or waits on now at its current one.
    pub waits_on: Option<String>,
    pub since: u64,
    /// `None` for the current step.
    pub until: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedUsageLimit {
    pub at: u64,
    pub harness: String,
    pub resets_at: Option<u64>,
}

impl StateReader {
    /// Returns every verdict of issue triage and review triage.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`](egregore_factory_rules::error::Error::Database) when the rows cannot be read. Every
    /// read below fails in the same way.
    pub fn triage_verdicts(&self) -> Result<Vec<RecordedVerdict>> {
        let sql = "SELECT kind, repo, target_number, verdict, CAST(strftime('%s', created_at) AS INTEGER)
                   FROM triage_verdicts";
        self.rows(sql, |row| {
            Ok(RecordedVerdict {
                kind: row.get(0)?,
                repo: row.get(1)?,
                target_number: unsigned(row, 2)?,
                verdict: row.get(3)?,
                at: unsigned(row, 4)?,
            })
        })
    }

    /// Returns every snag.
    ///
    /// # Errors
    ///
    /// Fails as [`StateReader::triage_verdicts`] does.
    pub fn snags(&self) -> Result<Vec<RecordedSnag>> {
        let sql = "SELECT kind, repo, model, occurrences, CAST(strftime('%s', created_at) AS INTEGER) FROM snags";
        self.rows(sql, |row| {
            Ok(RecordedSnag {
                kind: row.get(0)?,
                repo: row.get(1)?,
                model: row.get(2)?,
                occurrences: unsigned(row, 3)?,
                created_at: unsigned(row, 4)?,
            })
        })
    }

    /// Returns every issue as its tracker last held it.
    ///
    /// # Errors
    ///
    /// Fails as [`StateReader::triage_verdicts`] does.
    pub fn issues(&self) -> Result<Vec<RecordedIssue>> {
        let sql = "SELECT repo, issue, title, state, CAST(strftime('%s', opened_at) AS INTEGER),
                          CAST(strftime('%s', closed_at) AS INTEGER)
                   FROM issues";
        self.rows(sql, |row| {
            Ok(RecordedIssue {
                repo: row.get(0)?,
                issue: row.get(1)?,
                title: row.get(2)?,
                state: row.get(3)?,
                opened_at: unsigned(row, 4)?,
                closed_at: optional_unsigned(row, 5)?,
            })
        })
    }

    /// Returns every pull request that a pass saw open.
    ///
    /// # Errors
    ///
    /// Fails as [`StateReader::triage_verdicts`] does.
    pub fn pull_requests(&self) -> Result<Vec<RecordedPullRequest>> {
        // `issue` holds the bare number of a numbered issue.
        let sql = "SELECT repo, number, IIF(issue NOT GLOB '*[^0-9]*', '#' || issue, issue), title, state,
                          CAST(strftime('%s', opened_at) AS INTEGER), CAST(strftime('%s', merged_at) AS INTEGER)
                   FROM pull_requests";
        self.rows(sql, |row| {
            Ok(RecordedPullRequest {
                repo: row.get(0)?,
                number: unsigned(row, 1)?,
                issue: row.get(2)?,
                title: row.get(3)?,
                state: row.get(4)?,
                opened_at: optional_unsigned(row, 5)?,
                merged_at: optional_unsigned(row, 6)?,
            })
        })
    }

    /// Returns every run of an agent.
    ///
    /// # Errors
    ///
    /// Fails as [`StateReader::triage_verdicts`] does.
    pub fn runs(&self) -> Result<Vec<RecordedRun>> {
        let sql = "SELECT repo, issue, pull_request, stage, harness, model,
                          CAST(strftime('%s', started_at) AS INTEGER), CAST(strftime('%s', ended_at) AS INTEGER), outcome
                   FROM runs";
        self.rows(sql, |row| {
            Ok(RecordedRun {
                repo: row.get(0)?,
                issue: row.get(1)?,
                pull_request: optional_unsigned(row, 2)?,
                stage: row.get(3)?,
                harness: row.get(4)?,
                model: row.get(5)?,
                started_at: unsigned(row, 6)?,
                ended_at: optional_unsigned(row, 7)?,
                outcome: row.get(8)?,
            })
        })
    }

    /// Returns every stay of an issue at a step, the oldest of an issue first.
    ///
    /// # Errors
    ///
    /// Fails as [`StateReader::triage_verdicts`] does.
    pub fn stays(&self) -> Result<Vec<RecordedStay>> {
        // A change of step holds who the issue waited on in the step it left, so a stay takes that from the next one.
        let sql = "WITH stays AS (
                       SELECT id, repo, issue, new AS step, at, LEAD(at) OVER later AS until,
                              LEAD(waited_on) OVER later AS waited_on
                       FROM step_changes WINDOW later AS (PARTITION BY repo, issue ORDER BY id)
                   )
                   SELECT repo, issue, stays.step, IIF(until IS NULL, issue_steps.waits_on, waited_on),
                          CAST(strftime('%s', at) AS INTEGER), CAST(strftime('%s', until) AS INTEGER)
                   FROM stays LEFT JOIN issue_steps USING (repo, issue)
                   ORDER BY repo, issue, stays.id";
        self.rows(sql, |row| {
            Ok(RecordedStay {
                repo: row.get(0)?,
                issue: row.get(1)?,
                step: row.get(2)?,
                waits_on: row.get(3)?,
                since: unsigned(row, 4)?,
                until: optional_unsigned(row, 5)?,
            })
        })
    }

    /// Returns each time a harness reached its usage limit.
    ///
    /// # Errors
    ///
    /// Fails as [`StateReader::triage_verdicts`] does.
    pub fn usage_limits(&self) -> Result<Vec<RecordedUsageLimit>> {
        let sql = "SELECT CAST(strftime('%s', at) AS INTEGER), harness, CAST(strftime('%s', resets_at) AS INTEGER)
                   FROM usage_limits";
        self.rows(sql, |row| {
            Ok(RecordedUsageLimit {
                at: unsigned(row, 0)?,
                harness: row.get(1)?,
                resets_at: optional_unsigned(row, 2)?,
            })
        })
    }

    fn rows<T>(&self, sql: &str, read: impl Fn(&Row<'_>) -> rusqlite::Result<T>) -> Result<Vec<T>> {
        let mut statement = self.conn.prepare(sql).db()?;
        statement.query_map([], |row| read(row)).db()?.collect::<rusqlite::Result<_>>().db()
    }
}

fn unsigned(row: &Row<'_>, column: usize) -> rusqlite::Result<u64> {
    let value: i64 = row.get(column)?;
    u64::try_from(value).or(Err(rusqlite::Error::IntegralValueOutOfRange(column, value)))
}

fn optional_unsigned(row: &Row<'_>, column: usize) -> rusqlite::Result<Option<u64>> {
    let value: Option<i64> = row.get(column)?;
    value.map(|_| unsigned(row, column)).transpose()
}

#[cfg(test)]
mod tests {
    use egregore_contracts::work::{Step, WaitsOn};
    use egregore_factory_rules::ports::{IssueId, PullRequestObservation, RepoId, StateStore as _, StepObservation};
    use egregore_test_support::TempDatabase;

    use super::RecordedStay;
    use crate::{SqliteLedger, StateReader};

    fn repo() -> RepoId {
        RepoId::parse("acme/app").expect("repo")
    }

    #[test]
    fn an_issue_at_its_third_step_has_three_stays_and_only_the_last_has_no_end() {
        // Setup
        let path = TempDatabase::new("stays").expect("path");
        let ledger = SqliteLedger::open(&path).expect("ledger");
        let seen = |step, waits_on| StepObservation { issue: "#42".to_owned(), step, waits_on: Some(waits_on) };
        let steps = [
            (seen(Step::Queued, WaitsOn::Egregore), 100),
            (seen(Step::SpecReview, WaitsOn::Aeon), 200),
            (seen(Step::SpecReview, WaitsOn::Operator), 250),
            (seen(Step::Implementation, WaitsOn::Agent), 300),
        ];
        for (step, at) in steps {
            ledger.observe_steps(&repo(), &[step], at).expect("step");
        }

        // Execute
        let stays = StateReader::open(&path).expect("reader").stays().expect("stays");

        // Assert
        let stay = |step: &str, waits_on: &str, since, until| RecordedStay {
            repo: "acme/app".to_owned(),
            issue: "#42".to_owned(),
            step: step.to_owned(),
            waits_on: Some(waits_on.to_owned()),
            since,
            until,
        };
        assert_eq!(
            stays,
            [
                stay("queued", "egregore", 100, Some(200)),
                stay("spec review", "operator", 200, Some(300)),
                stay("implementation", "agent", 300, None),
            ]
        );
    }

    #[test]
    fn a_pull_request_names_its_issue_as_the_issue_is_shown_on_every_tracker() {
        // Setup
        let path = TempDatabase::new("pull-request-issues").expect("path");
        let ledger = SqliteLedger::open(&path).expect("ledger");
        let of = |number, issue| PullRequestObservation {
            number,
            issue,
            title: "Load the manifest".to_owned(),
            opened_at: Some(100),
            head_sha: "abc".to_owned(),
            ci: "passed".to_owned(),
            ci_run: None,
            review: None,
        };
        let open = [of(1, Some(IssueId::GitHub(42))), of(2, Some(IssueId::Linear("OPS-7".to_owned()))), of(3, None)];
        ledger.observe_pull_requests(&repo(), &open, &[], 200).expect("pull requests");

        // Execute
        let read = StateReader::open(&path).expect("reader").pull_requests().expect("pull requests");

        // Assert
        let issues: Vec<Option<&str>> = read.iter().map(|pull_request| pull_request.issue.as_deref()).collect();
        assert_eq!(issues, [Some("#42"), Some("OPS-7"), None]);
        assert_eq!(read[0].opened_at, Some(100));
    }
}
