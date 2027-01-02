//! Turns what the stores recorded into the rows of the published tables.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use egregore_contracts::Result;
use egregore_contracts::error::Error;
use egregore_contracts::time::local_datetime;
use egregore_divining_store::{GivenAnswer, SpecVerdictGiven};
use egregore_factory_ledger::{
    RecordedIssue, RecordedPullRequest, RecordedRun, RecordedStay, RecordedUsageLimit, StateReader, TriageTarget,
};
use egregore_factory_rules::stage::AgentStage;
use jiff::tz::TimeZone;
use oneironautics::metrics::{MetricsReader, SessionWork};
use rusqlite::types::Value;

use super::names::{OTHER_PROJECT, ProjectNames, RecordedWork, agent_name, issue_name, pull_request_name};

/// The values of a row, in the order of the table's columns.
type Values = Vec<Value>;
/// The values of the columns that a sum is grouped by, in the same order.
type Labels = Vec<Option<String>>;

/// What the board holds for the published tables. The board has one connection of its own, so a query asks for this
/// before it reads the other stores.
#[derive(Debug, Default)]
pub(super) struct BoardRecords {
    pub(super) spec_verdicts: Vec<SpecVerdictGiven>,
    pub(super) answers: Vec<GivenAnswer>,
}

/// Every store that the published tables are filled from.
pub(super) struct Records<'a> {
    pub(super) names: &'a ProjectNames,
    pub(super) zone: &'a TimeZone,
    pub(super) db_path: &'a Path,
    pub(super) ledger: Option<StateReader>,
    /// `None` on a machine that has no memory log yet, or before a memory-backed table is requested.
    pub(super) memory: Option<MetricsReader>,
    pub(super) board: BoardRecords,
    /// Shared across `reviews`, `answers`, and `runs`, and cached between queries until `egregore.db` changes.
    pub(super) work: &'a mut Option<RecordedWork>,
}

impl Records<'_> {
    /// Returns the rows of the published table `table`.
    pub(super) fn rows_of(&mut self, table: &str) -> Result<Vec<Values>> {
        match table {
            "skill_uses" => self.skill_uses(),
            "tokens" => self.tokens(),
            "sessions" => self.sessions(),
            "tool_calls" => self.tool_calls(),
            "reviews" => self.reviews(),
            "answers" => self.answers(),
            "snags" => self.snags(),
            "issues" => self.issues(),
            "pull_requests" => self.pull_requests(),
            "runs" => self.runs(),
            "step_changes" => self.step_changes(),
            "usage_limits" => self.usage_limits(),
            unknown => Err(Error::Database(format!("nothing fills the published table `{unknown}`"))),
        }
    }

    /// Returns the distinct named skills used in the memory log, or an empty set when there is no log.
    pub(super) fn used_skills(&self) -> Result<BTreeSet<String>> {
        Ok(self.logged(MetricsReader::used_skills)?.into_iter().collect())
    }

    fn skill_uses(&self) -> Result<Vec<Values>> {
        let mut sums = Sums::default();
        for row in self.logged(MetricsReader::skill_uses)? {
            sums.add(self.labels(row.day, row.skill, &row.work), [row.uses]);
        }
        sums.into_rows()
    }

    fn tokens(&self) -> Result<Vec<Values>> {
        let mut sums = Sums::default();
        for row in self.logged(MetricsReader::tokens)? {
            let counts = [row.requests, row.input, row.cache_read, row.cache_write, row.output];
            sums.add(self.labels(row.day, Some(row.model), &row.work), counts);
        }
        sums.into_rows()
    }

    fn sessions(&self) -> Result<Vec<Values>> {
        let mut sums = Sums::default();
        for row in self.logged(MetricsReader::sessions)? {
            let mut labels = vec![Some(row.day)];
            labels.extend(self.work_labels(&row.work));
            sums.add(labels, [row.sessions]);
        }
        sums.into_rows()
    }

    fn tool_calls(&self) -> Result<Vec<Values>> {
        let mut sums = Sums::default();
        for row in self.logged(MetricsReader::tool_calls)? {
            sums.add(self.labels(row.day, row.tool, &row.work), [row.calls, row.succeeded, row.failed]);
        }
        sums.into_rows()
    }

    fn reviews(&mut self) -> Result<Vec<Values>> {
        self.ensure_recorded_work()?;
        let verdicts = self.ledger()?.triage_verdicts()?;
        let work = self.work.as_ref().ok_or_else(|| Error::Database("recorded work missing".to_owned()))?;
        let mut sums = Sums::default();
        for verdict in verdicts {
            let project = self.names.of_repo(&verdict.repo);
            let (review, issue, pull_request) = match verdict.target {
                TriageTarget::Issue(number) => ("issue_triage", work.issue_with_number(&verdict.repo, number), None),
                TriageTarget::PullRequest(number) => {
                    let issue = work.issue_of_pull_request(&verdict.repo, number);
                    ("review_triage", issue, Some(pull_request_name(&project, number)))
                }
            };
            let issue = issue.map(|issue| issue_name(&project, &issue));
            let labels = vec![
                Some(self.day(verdict.at)?),
                Some(review.to_owned()),
                Some(verdict.verdict),
                Some(project),
                issue,
                pull_request,
            ];
            sums.add(labels, [1]);
        }
        for verdict in &self.board.spec_verdicts {
            let project = self.names.of_repo(&verdict.repo);
            let issue = issue_name(&project, &verdict.issue);
            let labels = vec![
                Some(self.day(verdict.at)?),
                Some("spec_review".to_owned()),
                Some(verdict.verdict.clone()),
                Some(project),
                Some(issue),
                None,
            ];
            sums.add(labels, [1]);
        }
        sums.into_rows()
    }

    fn answers(&mut self) -> Result<Vec<Values>> {
        self.ensure_recorded_work()?;
        let work = self.work.as_ref().ok_or_else(|| Error::Database("recorded work missing".to_owned()))?;
        let mut sums = Sums::default();
        for given in &self.board.answers {
            let subject = match (&given.repo, &given.parent_ref) {
                (Some(repo), _) => Some((repo.clone(), given.issue.clone())),
                (None, Some(parent_ref)) => work.subject(parent_ref),
                (None, None) => None,
            };
            let (repo, issue) = subject.unwrap_or_else(|| (String::new(), None));
            let project = self.names.of_repo(&repo);
            let issue = issue.map(|issue| issue_name(&project, &issue));
            let labels = vec![
                Some(self.day(given.answered_at)?),
                Some(given.answered_by.clone()),
                Some(given.answer.clone()),
                Some(project),
                issue,
            ];
            sums.add(labels, [1, given.answered_at.saturating_sub(given.asked_at)]);
        }
        sums.into_rows_with(|[answers, seconds]| {
            let minutes = Duration::from_secs(seconds).as_secs_f64() / 60.0;
            Ok([integer(answers)?, Value::Real(minutes)])
        })
    }

    fn snags(&self) -> Result<Vec<Values>> {
        let mut sums = Sums::default();
        for snag in self.ledger()?.snags()? {
            let project = self.names.of_repo(&snag.repo);
            let labels = vec![Some(self.day(snag.created_at)?), Some(snag.kind), Some(snag.model), Some(project)];
            sums.add(labels, [snag.occurrences]);
        }
        sums.into_rows()
    }

    fn issues(&self) -> Result<Vec<Values>> {
        let row = |issue: RecordedIssue| {
            let project = self.names.of_repo(&issue.repo);
            Ok(texts([
                Some(issue_name(&project, &issue.issue)),
                Some(project),
                Some(issue.title),
                Some(issue.state),
                Some(self.time(issue.opened_at)?),
                self.optional_time(issue.closed_at)?,
            ]))
        };
        self.ledger()?.issues()?.into_iter().map(row).collect()
    }

    fn pull_requests(&self) -> Result<Vec<Values>> {
        let row = |pull_request: RecordedPullRequest| {
            let project = self.names.of_repo(&pull_request.repo);
            Ok(texts([
                Some(pull_request_name(&project, pull_request.number)),
                pull_request.issue.map(|issue| issue_name(&project, &issue)),
                Some(project),
                pull_request.title,
                Some(pull_request.state),
                self.optional_time(pull_request.opened_at)?,
                self.optional_time(pull_request.merged_at)?,
            ]))
        };
        self.ledger()?.pull_requests()?.into_iter().map(row).collect()
    }

    fn runs(&mut self) -> Result<Vec<Values>> {
        self.ensure_recorded_work()?;
        let runs = self.ledger()?.runs()?;
        let work = self.work.as_ref().ok_or_else(|| Error::Database("recorded work missing".to_owned()))?;
        runs.into_iter().map(|run| self.run(run, work)).collect()
    }

    fn run(&self, run: RecordedRun, work: &RecordedWork) -> Result<Values> {
        let project = self.names.of_repo(&run.repo);
        let of_pull_request = || run.pull_request.and_then(|number| work.issue_of_pull_request(&run.repo, number));
        let issue = run.issue.clone().or_else(of_pull_request);
        let step = run
            .stage
            .map(|stage| if stage == AgentStage::Implement.as_str() { "implementation".to_owned() } else { stage });
        // `unknown` marks a run that an earlier release left open. The upgrade closed it, at a time of its own.
        let ended_at = run.ended_at.filter(|_| run.outcome.as_deref() != Some("unknown"));
        Ok(texts([
            issue.map(|issue| issue_name(&project, &issue)),
            run.pull_request.map(|number| pull_request_name(&project, number)),
            Some(project),
            step,
            Some(run.harness),
            run.model,
            Some(self.time(run.started_at)?),
            self.optional_time(ended_at)?,
            run.outcome,
        ]))
    }

    fn step_changes(&self) -> Result<Vec<Values>> {
        let row = |stay: RecordedStay| {
            let project = self.names.of_repo(&stay.repo);
            Ok(texts([
                Some(issue_name(&project, &stay.issue)),
                Some(project),
                Some(stay.step.replace(' ', "_")),
                stay.waits_on,
                Some(self.time(stay.since)?),
                self.optional_time(stay.until)?,
            ]))
        };
        self.ledger()?.stays()?.into_iter().map(row).collect()
    }

    fn usage_limits(&self) -> Result<Vec<Values>> {
        let row = |limit: RecordedUsageLimit| {
            Ok(texts([Some(self.time(limit.at)?), Some(limit.harness), self.optional_time(limit.resets_at)?]))
        };
        self.ledger()?.usage_limits()?.into_iter().map(row).collect()
    }

    /// Returns what `read` finds in the memory log, and nothing on a machine without one.
    fn logged<T>(&self, read: impl Fn(&MetricsReader) -> oneironautics::error::Result<Vec<T>>) -> Result<Vec<T>> {
        let Some(memory) = &self.memory else {
            return Ok(Vec::new());
        };
        read(memory).map_err(|err| Error::Database(format!("the memory log: {err}")))
    }

    fn ledger(&self) -> Result<&StateReader> {
        self.ledger
            .as_ref()
            .ok_or_else(|| Error::Database(format!("the ledger at {} was not opened", self.db_path.display())))
    }

    fn ensure_recorded_work(&mut self) -> Result<()> {
        if self.work.is_none() {
            let ledger = self.ledger()?;
            *self.work = Some(RecordedWork::new(ledger.issues()?, ledger.pull_requests()?));
        }
        Ok(())
    }

    /// Returns the columns that `skill_uses`, `tokens`, and `tool_calls` start with.
    fn labels(&self, day: String, used: Option<String>, work: &SessionWork) -> Labels {
        let mut labels = vec![Some(day), used];
        labels.extend(self.work_labels(work));
        labels
    }

    /// Returns the columns `agent`, `harness`, `project`, and `issue`.
    fn work_labels(&self, work: &SessionWork) -> [Option<String>; 4] {
        let project = self.names.of_directory(&work.project);
        // The log holds only the number of an issue, which means nothing without its project.
        let issue = project.and_then(|project| work.issue.as_deref().map(|issue| issue_name(project, issue)));
        [
            Some(agent_name(&work.role, work.origin.as_deref())),
            Some(work.harness.clone()),
            Some(project.unwrap_or(OTHER_PROJECT).to_owned()),
            issue,
        ]
    }

    fn day(&self, epoch_secs: u64) -> Result<String> {
        day(epoch_secs, self.zone)
    }

    fn time(&self, epoch_secs: u64) -> Result<String> {
        Ok(local_datetime(epoch_secs, self.zone)?.strftime("%Y-%m-%d %H:%M:%S").to_string())
    }

    fn optional_time(&self, epoch_secs: Option<u64>) -> Result<Option<String>> {
        epoch_secs.map(|at| self.time(at)).transpose()
    }
}

/// Converts a set of skill names into rows for the `skills` published table.
pub(super) fn skill_rows(skills: &BTreeSet<String>) -> Vec<Values> {
    skills.iter().map(|skill| texts([Some(skill.clone())])).collect()
}

/// Returns the calendar day at `epoch_secs` in `zone`, such as `2026-12-22`.
pub(super) fn day(epoch_secs: u64, zone: &TimeZone) -> Result<String> {
    Ok(local_datetime(epoch_secs, zone)?.date().to_string())
}

/// The counts of a table that holds one row per distinct set of its other columns. Two rows of a store can get the same
/// labels, because several projects are published as `other`.
#[derive(Debug)]
struct Sums<const COUNTS: usize>(BTreeMap<Labels, [u64; COUNTS]>);

impl<const COUNTS: usize> Default for Sums<COUNTS> {
    fn default() -> Self {
        Self(BTreeMap::new())
    }
}

impl<const COUNTS: usize> Sums<COUNTS> {
    fn add(&mut self, labels: Labels, counts: [u64; COUNTS]) {
        let sums = self.0.entry(labels).or_insert([0; COUNTS]);
        for (sum, count) in sums.iter_mut().zip(counts) {
            *sum = sum.saturating_add(count);
        }
    }

    /// Returns one row per set of labels, with the counts last.
    fn into_rows(self) -> Result<Vec<Values>> {
        self.into_rows_with(|counts| counts.into_iter().map(integer).collect::<Result<Vec<_>>>())
    }

    /// Returns one row per set of labels, with what `values_of` makes of the counts last.
    fn into_rows_with<V: IntoIterator<Item = Value>>(
        self,
        values_of: impl Fn([u64; COUNTS]) -> Result<V>,
    ) -> Result<Vec<Values>> {
        let row = |(labels, counts): (Labels, [u64; COUNTS])| {
            let mut values: Values = labels.into_iter().map(Value::from).collect();
            values.extend(values_of(counts)?);
            Ok(values)
        };
        self.0.into_iter().map(row).collect()
    }
}

fn texts<const COLUMNS: usize>(values: [Option<String>; COLUMNS]) -> Values {
    values.into_iter().map(Value::from).collect()
}

fn integer(count: u64) -> Result<Value> {
    i64::try_from(count).map(Value::Integer).map_err(|err| Error::Database(format!("a count of {count}: {err}")))
}
