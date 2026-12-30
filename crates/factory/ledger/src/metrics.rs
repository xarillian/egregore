//! What the published tables take from the ledger. No row holds a reason, a summary, or any other text of an agent.

use rusqlite::Row;

use egregore_factory_rules::error::Result;

use crate::triage::ISSUE_KIND;
use crate::{DbResult as _, StateReader};

/// A verdict of issue triage or review triage. Times here and below are Unix epoch seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedVerdict {
    pub repo: String,
    pub target: TriageTarget,
    pub verdict: String,
    pub at: u64,
}

/// What a triage judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriageTarget {
    /// The number of an issue. It is all the ledger holds of a Linear issue such as `OPS-7`.
    Issue(u64),
    PullRequest(u64),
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
    /// `None` for the current step of an issue that is not closed.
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
                repo: row.get(1)?,
                target: triage_target(&row.get::<_, String>(0)?, row.get(2)?),
                verdict: row.get(3)?,
                at: row.get(4)?,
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
                occurrences: row.get(3)?,
                created_at: row.get(4)?,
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
                opened_at: row.get(4)?,
                closed_at: row.get(5)?,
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
                number: row.get(1)?,
                issue: row.get(2)?,
                title: row.get(3)?,
                state: row.get(4)?,
                opened_at: row.get(5)?,
                merged_at: row.get(6)?,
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
                pull_request: row.get(2)?,
                stage: row.get(3)?,
                harness: row.get(4)?,
                model: row.get(5)?,
                started_at: row.get(6)?,
                ended_at: row.get(7)?,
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
        // A closed issue keeps its last step, so closing it ends the stay there. A pass can see the last step after that.
        // A change of step holds who the issue waited on in the step it left, so a stay takes that from the next one.
        let sql = "WITH stays AS (
                       SELECT id, repo, issue, new AS step, at, LEAD(at) OVER later AS until,
                              LEAD(waited_on) OVER later AS waited_on
                       FROM step_changes WINDOW later AS (PARTITION BY repo, issue ORDER BY id)
                   )
                   SELECT repo, issue, stays.step, IIF(until IS NULL, issue_steps.waits_on, waited_on),
                          CAST(strftime('%s', at) AS INTEGER),
                          CAST(strftime('%s', COALESCE(until, MAX(at, closed_at))) AS INTEGER)
                   FROM stays LEFT JOIN issue_steps USING (repo, issue) LEFT JOIN issues USING (repo, issue)
                   ORDER BY repo, issue, stays.id";
        self.rows(sql, |row| {
            Ok(RecordedStay {
                repo: row.get(0)?,
                issue: row.get(1)?,
                step: row.get(2)?,
                waits_on: row.get(3)?,
                since: row.get(4)?,
                until: row.get(5)?,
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
        self.rows(sql, |row| Ok(RecordedUsageLimit { at: row.get(0)?, harness: row.get(1)?, resets_at: row.get(2)? }))
    }

    fn rows<T>(&self, sql: &str, read: impl Fn(&Row<'_>) -> rusqlite::Result<T>) -> Result<Vec<T>> {
        let mut statement = self.conn.prepare(sql).db()?;
        statement.query_map([], |row| read(row)).db()?.collect::<rusqlite::Result<_>>().db()
    }
}

/// Reads the target from the columns that `verdict_columns` writes. The schema allows no third kind.
fn triage_target(kind: &str, number: u64) -> TriageTarget {
    if kind == ISSUE_KIND { TriageTarget::Issue(number) } else { TriageTarget::PullRequest(number) }
}

#[cfg(test)]
mod tests {
    use egregore_contracts::work::{Step, WaitsOn};
    use egregore_factory_rules::ports::{
        AgentObservation, IssueId, IssueReadiness, IssueState, LedgerStore as _, PullRequestObservation, RepoId,
        RunWork, SnagInput, SnagKind, StateStore as _, StepObservation, TrackedIssue, TriageVerdict,
        TriageVerdictRecord, UsageLimitObservation,
    };
    use egregore_factory_rules::stage::AgentStage;
    use egregore_factory_rules::triage::review_rules::CheckConclusion;
    use egregore_test_support::TempDatabase;

    use super::{RecordedIssue, RecordedRun, RecordedStay, RecordedUsageLimit, TriageTarget};
    use crate::{SqliteLedger, StateReader};

    fn repo() -> RepoId {
        RepoId::parse("acme/app").expect("repo")
    }

    #[test]
    fn a_verdict_names_an_issue_or_a_pull_request_by_what_was_triaged() {
        // Setup
        let path = TempDatabase::new("recorded-verdicts").expect("path");
        let ledger = SqliteLedger::open(&path).expect("ledger");
        let of_issue = TriageVerdict::Issue { number: 42, readiness: IssueReadiness::NotReady };
        let of_pull_request = TriageVerdict::Review {
            number: 51,
            head_sha: "abc".to_owned(),
            conclusion: CheckConclusion::Success,
            description: "May merge on its own".to_owned(),
        };
        for verdict in [of_issue, of_pull_request] {
            let record = TriageVerdictRecord { repo: repo(), verdict, reasons: Vec::new(), classifiers: Vec::new() };
            ledger.record_triage_verdict(&record).expect("verdict");
        }

        // Execute
        let verdicts = StateReader::open(&path).expect("reader").triage_verdicts().expect("verdicts");

        // Assert
        let mut read: Vec<_> = verdicts.iter().map(|given| (given.target, given.verdict.as_str())).collect();
        read.sort_by_key(|(_, verdict)| *verdict);
        assert_eq!(read, [(TriageTarget::Issue(42), "not_ready"), (TriageTarget::PullRequest(51), "success")]);
    }

    #[test]
    fn a_snag_reported_twice_is_one_row_with_two_occurrences() {
        // Setup
        let path = TempDatabase::new("recorded-snags").expect("path");
        let ledger = SqliteLedger::open(&path).expect("ledger");
        let snag = SnagInput {
            kind: SnagKind::Repair,
            repo: "acme/app".to_owned(),
            model: "opus".to_owned(),
            summary: "node is missing from PATH".to_owned(),
            hypothesis: None,
            reporter: None,
        };
        ledger.upsert_snag("path", &snag).expect("first");
        ledger.upsert_snag("path", &snag).expect("second");

        // Execute
        let snags = StateReader::open(&path).expect("reader").snags().expect("snags");

        // Assert
        let read: Vec<_> = snags
            .iter()
            .map(|snag| (snag.kind.as_str(), snag.repo.as_str(), snag.model.as_str(), snag.occurrences))
            .collect();
        assert_eq!(read, [("repair", "acme/app", "opus", 2)]);
    }

    #[test]
    fn an_issue_keeps_its_times_and_an_open_one_has_no_closing_time() {
        // Setup
        let path = TempDatabase::new("recorded-issues").expect("path");
        let ledger = SqliteLedger::open(&path).expect("ledger");
        let open = TrackedIssue {
            id: IssueId::Linear("OPS-7".to_owned()),
            title: "Load the manifest".to_owned(),
            state: IssueState::Open,
            opened_at: 50,
            closed_at: None,
            updated_at: 60,
        };
        let closed = TrackedIssue {
            id: IssueId::Linear("OPS-8".to_owned()),
            state: IssueState::Closed,
            closed_at: Some(300),
            ..open.clone()
        };
        ledger.observe_issues(&repo(), "linear, OPS", &[open, closed]).expect("issues");

        // Execute
        let issues = StateReader::open(&path).expect("reader").issues().expect("issues");

        // Assert
        let recorded = |issue: &str, state: &str, closed_at| RecordedIssue {
            repo: "acme/app".to_owned(),
            issue: issue.to_owned(),
            title: "Load the manifest".to_owned(),
            state: state.to_owned(),
            opened_at: 50,
            closed_at,
        };
        assert_eq!(issues, [recorded("OPS-7", "open", None), recorded("OPS-8", "closed", Some(300))]);
    }

    #[test]
    fn a_run_names_its_issue_or_its_pull_request_and_has_no_end_while_it_runs() {
        // Setup
        let path = TempDatabase::new("recorded-runs").expect("path");
        let ledger = SqliteLedger::open(&path).expect("ledger");
        let agent = |terminal: &str, work, stage| AgentObservation {
            repo: repo(),
            work,
            stage,
            agent: terminal.to_owned(),
            terminal: terminal.to_owned(),
            harness: "claude".to_owned(),
            model: Some("opus".to_owned()),
            effort: None,
            worktree: "/tmp/issue-42".to_owned(),
            branch: None,
            state: "working".to_owned(),
            status_message: None,
            fingerprint: None,
            session: None,
        };
        let builds = agent("t1", RunWork::Issue("#42".to_owned()), AgentStage::Implement);
        let repairs = agent("t2", RunWork::PullRequest(51), AgentStage::Repair);
        ledger.record_run_start(&builds, 100).expect("build");
        ledger.record_run_start(&repairs, 200).expect("repair");
        ledger.end_run("t1", "merged", 300).expect("end");

        // Execute
        let runs = StateReader::open(&path).expect("reader").runs().expect("runs");

        // Assert
        let built = RecordedRun {
            repo: "acme/app".to_owned(),
            issue: Some("#42".to_owned()),
            pull_request: None,
            stage: Some(AgentStage::Implement.as_str().to_owned()),
            harness: "claude".to_owned(),
            model: Some("opus".to_owned()),
            started_at: 100,
            ended_at: Some(300),
            outcome: Some("merged".to_owned()),
        };
        let repairing = RecordedRun {
            issue: None,
            pull_request: Some(51),
            stage: Some(AgentStage::Repair.as_str().to_owned()),
            started_at: 200,
            ended_at: None,
            outcome: None,
            ..built.clone()
        };
        assert_eq!(runs, [built, repairing]);
    }

    #[test]
    fn a_usage_limit_has_no_reset_time_when_the_harness_named_none() {
        // Setup
        let path = TempDatabase::new("recorded-limits").expect("path");
        let ledger = SqliteLedger::open(&path).expect("ledger");
        let limit = |resets_at| UsageLimitObservation { harness: "claude".to_owned(), resets_at };
        ledger.record_usage_limit(&limit(Some(900)), 100).expect("named");
        ledger.record_usage_limit(&limit(None), 200).expect("unnamed");

        // Execute
        let limits = StateReader::open(&path).expect("reader").usage_limits().expect("limits");

        // Assert
        let recorded = |at, resets_at| RecordedUsageLimit { at, harness: "claude".to_owned(), resets_at };
        assert_eq!(limits, [recorded(100, Some(900)), recorded(200, None)]);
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
    fn closing_an_issue_ends_its_last_stay_which_never_ends_before_it_began() {
        // Setup
        let path = TempDatabase::new("closed-stays").expect("path");
        let ledger = SqliteLedger::open(&path).expect("ledger");
        let closed = |number, closed_at| TrackedIssue {
            id: IssueId::GitHub(number),
            title: "Load the manifest".to_owned(),
            state: IssueState::Closed,
            opened_at: 50,
            closed_at: Some(closed_at),
            updated_at: closed_at,
        };
        let seen = |issue: &str| StepObservation {
            issue: issue.to_owned(),
            step: Step::SpecReview,
            waits_on: Some(WaitsOn::Operator),
        };
        ledger.observe_steps(&repo(), &[seen("#1"), seen("#2"), seen("#3")], 200).expect("steps");
        ledger.observe_issues(&repo(), "github", &[closed(1, 300), closed(2, 150)]).expect("issues");

        // Execute
        let stays = StateReader::open(&path).expect("reader").stays().expect("stays");

        // Assert
        let ends: Vec<_> = stays.iter().map(|stay| (stay.issue.as_str(), stay.until)).collect();
        assert_eq!(ends, [("#1", Some(300)), ("#2", Some(200)), ("#3", None)]);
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
