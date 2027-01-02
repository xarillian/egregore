//! The factory's observed state and the `changes` rows committed with every write to it.

use egregore_contracts::time::rfc3339_utc;
use rusqlite::{Connection, OptionalExtension as _, Params, Statement, Transaction, params};

use egregore_factory_rules::daemon::work_state::WaitsOn;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{
    AgentObservation, AgentSession, Change, ChangeEntry, ClosedObservation, FinishedTerminal, IssueId, IssueState,
    ObservedModels, PullRequestEnding, PullRequestObservation, RecordedPullRequest, RepoId, RunWork, StallOutcome,
    StallRecord, StalledRun, StateStore, StepObservation, TrackedIssue, UsageLimitObservation, WaitObservation,
};

use super::{DbResult as _, SqliteLedger, pr_number_from_sql, pr_number_param, sql_to_epoch, write_transaction};

/// Outcome of a run whose terminal closed without the daemon closing it.
const GONE: &str = "gone";

impl StateStore for SqliteLedger {
    fn observe_agents(
        &self,
        agents: &[AgentObservation],
        finished: &[FinishedTerminal],
        models: &ObservedModels,
        at: u64,
    ) -> Result<Vec<Change>> {
        self.in_transaction(at, |writer| {
            let mut open = Vec::new();
            for run in writer.open_runs()? {
                match agents.iter().find(|agent| agent.terminal == run.terminal) {
                    Some(agent) => {
                        writer.identify_run(run.id, agent)?;
                        writer.update_run(&run, agent)?;
                        writer.record_models_for_run(run.id, &run.agent, &run.started_at, None, models)?;
                        open.push(run.terminal);
                    }
                    None => writer.end_gone_run(&run, finished, models)?,
                }
            }
            for agent in agents.iter().filter(|agent| !open.contains(&agent.terminal)) {
                let id = writer.start_run(agent)?;
                let started_at = writer.at_text.clone();
                writer.record_models_for_run(id, &agent.agent, &started_at, None, models)?;
            }
            Ok(())
        })
    }

    fn record_run_start(&self, agent: &AgentObservation, at: u64) -> Result<Change> {
        only(self.in_transaction(at, |writer| writer.start_run(agent).map(drop))?)
    }

    fn end_run(&self, terminal: &str, outcome: &str, at: u64) -> Result<Option<Change>> {
        let changes = self.in_transaction(at, |writer| {
            let ended = writer.open_runs()?.into_iter().find(|run| run.terminal == terminal);
            ended.map_or(Ok(()), |run| writer.end_run(&run, outcome, None))
        })?;
        Ok(changes.into_iter().next())
    }

    fn run_session(&self, terminal: &str) -> Result<Option<AgentSession>> {
        super::stalls::run_session(&self.conn, terminal)
    }

    fn record_stall(&self, terminal: &str, stall: &StallRecord, at: u64) -> Result<()> {
        super::stalls::record_stall(&self.conn, terminal, stall, at)
    }

    fn open_stalls(&self) -> Result<Vec<StalledRun>> {
        super::stalls::open_stalls(&self.conn)
    }

    fn record_resume_timeout(&self, id: u64) -> Result<()> {
        super::stalls::record_resume_timeout(&self.conn, id)
    }

    fn record_resume_failure(&self, id: u64, reason: &str) -> Result<()> {
        super::stalls::record_resume_failure(&self.conn, id, reason)
    }

    fn record_stall_question(&self, id: u64, thread: &str) -> Result<()> {
        super::stalls::record_stall_question(&self.conn, id, thread)
    }

    fn record_sent_back(&self, id: u64) -> Result<()> {
        super::stalls::record_sent_back(&self.conn, id)
    }

    fn end_stall(&self, id: u64, outcome: StallOutcome, at: u64) -> Result<()> {
        super::stalls::end_stall(&self.conn, id, outcome, at)
    }

    fn open_run_terminals(&self) -> Result<Vec<String>> {
        Ok(open_runs(&self.conn)?.into_iter().map(|run| run.terminal).collect())
    }

    fn observe_steps(&self, repo: &RepoId, steps: &[StepObservation], at: u64) -> Result<()> {
        self.in_transaction(at, |writer| steps.iter().try_for_each(|step| writer.observe_step(repo, step)))?;
        Ok(())
    }

    fn record_usage_limit(&self, limit: &UsageLimitObservation, at: u64) -> Result<()> {
        let resets_at = limit.resets_at.map(rfc3339_utc).transpose()?;
        self.conn
            .execute(
                "INSERT OR IGNORE INTO usage_limits (at, harness, resets_at) VALUES (?1, ?2, ?3)",
                params![rfc3339_utc(at)?, limit.harness, resets_at],
            )
            .db()?;
        Ok(())
    }

    fn observe_pull_requests(
        &self,
        repo: &RepoId,
        open: &[PullRequestObservation],
        closed: &[ClosedObservation],
        at: u64,
    ) -> Result<Vec<Change>> {
        self.in_transaction(at, |writer| {
            open.iter().try_for_each(|pr| writer.observe_open(repo, pr))?;
            closed.iter().try_for_each(|pr| writer.close_pull_request(repo, pr))
        })
    }

    fn observe_issues(&self, repo: &RepoId, source: &str, issues: &[TrackedIssue]) -> Result<()> {
        let tx = write_transaction(&self.conn)?;
        issues.iter().try_for_each(|issue| record_issue(&tx, repo, issue))?;
        tx.execute("INSERT OR REPLACE INTO issue_sources (repo, source) VALUES (?1, ?2)", [&repo.to_string(), source])
            .db()?;
        tx.commit().db()
    }

    fn issues_read_until(&self, repo: &RepoId, source: &str) -> Result<Option<u64>> {
        let newest: Option<i64> = self
            .conn
            .query_row(
                "SELECT CAST(strftime('%s', MAX(updated_at)) AS INTEGER) FROM issues JOIN issue_sources USING (repo)
                 WHERE repo = ?1 AND source = ?2",
                [&repo.to_string(), source],
                |row| row.get(0),
            )
            .db()?;
        newest.map(sql_to_epoch).transpose()
    }

    fn recorded_open_pull_requests(&self, repo: &RepoId) -> Result<Vec<RecordedPullRequest>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT number, CAST(strftime('%s', updated_at) AS INTEGER) FROM pull_requests
                 WHERE repo = ?1 AND state = ?2 ORDER BY number",
            )
            .db()?;
        let rows = stmt
            .query_map(params![repo.to_string(), OPEN], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
            .db()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .db()?;
        rows.into_iter()
            .map(|(number, at)| {
                Ok(RecordedPullRequest { number: pr_number_from_sql(number)?, recorded_at: sql_to_epoch(at)? })
            })
            .collect()
    }

    fn observe_waits(&self, repo: &RepoId, waits: &[WaitObservation], at: u64) -> Result<Vec<Change>> {
        self.in_transaction(at, |writer| {
            let stored = stored_waits(writer.tx, repo)?;
            let same = |one: &WaitObservation, other: &WaitObservation| {
                one.work == other.work && one.condition == other.condition
            };
            for wait in stored.iter().filter(|wait| !waits.iter().any(|now| same(wait, now))) {
                writer.end_wait(repo, wait)?;
            }
            for wait in waits {
                let before = stored.iter().find(|stored| same(stored, wait));
                writer.keep_wait(repo, before, wait)?;
            }
            Ok(())
        })
    }

    fn waits(&self, repo: &RepoId) -> Result<Vec<WaitObservation>> {
        stored_waits(&self.conn, repo)
    }

    fn record_fault(&self, repo: Option<&RepoId>, call: &str, error: &str, at: u64) -> Result<Option<Change>> {
        let changes = self.in_transaction(at, |writer| writer.record_fault(repo, call, error))?;
        Ok(changes.into_iter().next())
    }

    fn clear_faults(&self, since: u64, at: u64) -> Result<Vec<Change>> {
        self.in_transaction(at, |writer| {
            writer.faults_before(since)?.iter().try_for_each(|fault| writer.clear_fault(fault))
        })
    }

    fn agent_in(&self, terminal: &str) -> Result<Option<String>> {
        let named = self
            .conn
            .query_row(
                "SELECT COALESCE(issue, 'PR ' || pull_request) || '/' || agent FROM runs
                 WHERE terminal = ?1 ORDER BY id DESC LIMIT 1",
                [terminal],
                |r| r.get(0),
            )
            .optional();
        named.db()
    }

    fn record_change(&self, entry: &ChangeEntry, at: u64) -> Result<Change> {
        only(self.in_transaction(at, |writer| writer.change(entry.clone()))?)
    }

    fn changes_after(&self, id: u64) -> Result<Vec<Change>> {
        changes_after(&self.conn, id)
    }
}

impl SqliteLedger {
    /// Returns the changes since `reader` last called this, oldest first, and marks them read. A first call returns
    /// every change.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn take_new_changes(&self, reader: &str) -> Result<Vec<Change>> {
        let tx = write_transaction(&self.conn)?;
        let last_read: Option<i64> = tx
            .query_row("SELECT last_id FROM change_reads WHERE reader = ?1", [reader], |row| row.get(0))
            .optional()
            .db()?;
        let changes = changes_after(&tx, sql_to_id(last_read.unwrap_or(0))?)?;
        if let Some(newest) = changes.last() {
            let newest = i64::try_from(newest.id).map_err(|err| Error::Database(err.to_string()))?;
            tx.execute(
                "INSERT INTO change_reads (reader, last_id) VALUES (?1, ?2)
                 ON CONFLICT(reader) DO UPDATE SET last_id = excluded.last_id",
                params![reader, newest],
            )
            .db()?;
        }
        tx.commit().db()?;
        Ok(changes)
    }

    /// Returns the changes since `reader` last called this, oldest first, and marks them read.
    ///
    /// Unlike [`Self::take_new_changes`], a first call for a new `reader` anchors the cursor at the
    /// latest existing change ID and returns an empty list so newly added watchers do not replay
    /// historical events.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn take_new_changes_from_tail(&self, reader: &str) -> Result<Vec<Change>> {
        let tx = write_transaction(&self.conn)?;
        let last_read: Option<i64> = tx
            .query_row("SELECT last_id FROM change_reads WHERE reader = ?1", [reader], |row| row.get(0))
            .optional()
            .db()?;
        let Some(last_id) = last_read else {
            let latest: i64 = tx.query_row("SELECT COALESCE(MAX(id), 0) FROM changes", [], |row| row.get(0)).db()?;
            tx.execute("INSERT INTO change_reads (reader, last_id) VALUES (?1, ?2)", params![reader, latest]).db()?;
            tx.commit().db()?;
            return Ok(Vec::new());
        };
        let changes = changes_after(&tx, sql_to_id(last_id)?)?;
        if let Some(newest) = changes.last() {
            let newest = i64::try_from(newest.id).map_err(|err| Error::Database(err.to_string()))?;
            tx.execute(
                "INSERT INTO change_reads (reader, last_id) VALUES (?1, ?2)
                 ON CONFLICT(reader) DO UPDATE SET last_id = excluded.last_id",
                params![reader, newest],
            )
            .db()?;
        }
        tx.commit().db()?;
        Ok(changes)
    }

    /// Runs `write` in one transaction and returns the changes it committed.
    fn in_transaction(&self, at: u64, write: impl FnOnce(&mut Writer<'_>) -> Result<()>) -> Result<Vec<Change>> {
        let tx = write_transaction(&self.conn)?;
        let mut writer = Writer { tx: &tx, at, at_text: rfc3339_utc(at)?, changes: Vec::new() };
        write(&mut writer)?;
        let changes = writer.changes;
        tx.commit().db()?;
        Ok(changes)
    }
}

/// Writes state rows and their changes inside one transaction.
struct Writer<'t> {
    tx: &'t Transaction<'t>,
    at: u64,
    /// `at` as the tables hold it.
    at_text: String,
    changes: Vec<Change>,
}

struct OpenRun {
    id: i64,
    repo: RepoId,
    agent: String,
    subject: String,
    terminal: String,
    state: Option<String>,
    status_message: Option<String>,
    started_at: String,
}

/// An issue's row in `issue_steps`.
struct StoredStep {
    step: String,
    waits_on: Option<String>,
}

struct OpenFault {
    id: i64,
    repo: Option<RepoId>,
    call: String,
    count: i64,
}

impl Writer<'_> {
    fn change(&mut self, entry: ChangeEntry) -> Result<()> {
        self.tx
            .execute(
                "INSERT INTO changes (at, repo, subject, field, old, new, reason)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    self.at_text,
                    entry.repo.as_ref().map(ToString::to_string),
                    entry.subject,
                    entry.field,
                    entry.old,
                    entry.new,
                    entry.reason
                ],
            )
            .db()?;
        let id = sql_to_id(self.tx.last_insert_rowid())?;
        self.changes.push(Change { id, at: self.at, entry });
        Ok(())
    }

    fn open_runs(&self) -> Result<Vec<OpenRun>> {
        open_runs(self.tx)
    }

    fn start_run(&mut self, agent: &AgentObservation) -> Result<i64> {
        let (issue, pull_request) = match &agent.work {
            RunWork::Issue(issue) => (Some(issue.as_str()), None),
            RunWork::PullRequest(number) => (None, Some(pr_number_param(*number)?)),
        };
        self.tx
            .execute(
                "INSERT INTO runs (repo, issue, pull_request, stage, agent, terminal, harness, model, effort,
                                   worktree, branch, state, status_message, started_at, state_since,
                                   fingerprint, session_id, transcript)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?14, ?15, ?16, ?17)",
                params![
                    agent.repo.to_string(),
                    issue,
                    pull_request,
                    agent.stage.as_str(),
                    agent.agent,
                    agent.terminal,
                    agent.harness,
                    agent.model,
                    agent.effort,
                    agent.worktree,
                    agent.branch,
                    agent.state,
                    agent.status_message,
                    self.at_text,
                    agent.fingerprint.as_ref().map(Fingerprint::as_str),
                    agent.session.as_ref().map(|session| &session.session_id),
                    agent.session.as_ref().map(|session| session.transcript.display().to_string()),
                ],
            )
            .db()?;
        let id = self.tx.last_insert_rowid();
        let work = match &agent.work {
            RunWork::Issue(issue) => issue.clone(),
            RunWork::PullRequest(number) => pull_request_subject(*number),
        };
        self.change(ChangeEntry {
            repo: Some(agent.repo.clone()),
            subject: format!("{work}/{}", agent.agent),
            field: agent.stage.as_str().to_owned(),
            old: None,
            new: Some(agent.state.clone()),
            reason: agent.model.as_ref().map(|model| {
                let effort = agent.effort.as_deref().unwrap_or_default();
                format!("{} {model} {effort}", agent.harness).trim_end().to_owned()
            }),
        })?;
        Ok(id)
    }

    /// Records every model in `models` that answered `agent` within the run window `[started_at, ended_at]`.
    fn record_models_for_run(
        &self,
        run_id: i64,
        agent: &str,
        started_at: &str,
        ended_at: Option<&str>,
        models: &ObservedModels,
    ) -> Result<()> {
        let Some(answered) = models.get(agent) else {
            return Ok(());
        };
        for (model, at) in answered {
            let at_text = rfc3339_utc(*at)?;
            if at_text.as_str() < started_at || ended_at.is_some_and(|end| at_text.as_str() > end) {
                continue;
            }
            self.tx
                .execute("INSERT OR IGNORE INTO run_models (run, model) VALUES (?1, ?2)", params![run_id, model])
                .db()?;
        }
        Ok(())
    }

    /// Fills in the fingerprint and the session of run `id` where the run has none, so that a session started later in
    /// the terminal never takes the place of the agent's own.
    fn identify_run(&self, id: i64, agent: &AgentObservation) -> Result<()> {
        if let Some(fingerprint) = &agent.fingerprint {
            let sql = "UPDATE runs SET fingerprint = ?2 WHERE id = ?1 AND fingerprint IS NULL";
            self.tx.execute(sql, params![id, fingerprint.as_str()]).db()?;
        }
        let Some(session) = &agent.session else { return Ok(()) };
        self.tx
            .execute(
                "UPDATE runs SET session_id = ?2, transcript = ?3 WHERE id = ?1 AND session_id IS NULL",
                params![id, session.session_id, session.transcript.display().to_string()],
            )
            .db()?;
        Ok(())
    }

    fn update_run(&mut self, run: &OpenRun, agent: &AgentObservation) -> Result<()> {
        let moved = run.state.as_ref() != Some(&agent.state);
        if !moved && run.status_message == agent.status_message {
            return Ok(());
        }
        self.tx
            .execute(
                "UPDATE runs SET status_message = ?2, state = ?3,
                     state_since = CASE WHEN state IS ?3 THEN state_since
                                        ELSE ?4 END
                 WHERE id = ?1",
                params![run.id, agent.status_message, agent.state, self.at_text],
            )
            .db()?;
        if !moved {
            return Ok(());
        }
        self.change(ChangeEntry {
            repo: Some(run.repo.clone()),
            subject: run.subject.clone(),
            field: "state".to_owned(),
            old: run.state.clone(),
            new: Some(agent.state.clone()),
            reason: agent.status_message.clone(),
        })
    }

    /// Ends a run whose terminal is gone at the time `finished` gives it, or now when that time is missing or outside
    /// the run, as it is for a terminal address that another process took over. Records any models that answered before
    /// the run ended so brief runs that exit between passes are not lost.
    fn end_gone_run(&mut self, run: &OpenRun, finished: &[FinishedTerminal], models: &ObservedModels) -> Result<()> {
        let finished = finished.iter().find(|finished| finished.terminal == run.terminal);
        let finished = finished.filter(|finished| finished.finished_at <= self.at);
        let ended_at = finished.map(|finished| rfc3339_utc(finished.finished_at)).transpose()?;
        let ended_at = ended_at.filter(|ended_at| *ended_at >= run.started_at);
        let effective_end = ended_at.as_deref().unwrap_or(&self.at_text);
        self.record_models_for_run(run.id, &run.agent, &run.started_at, Some(effective_end), models)?;
        self.end_run(run, GONE, ended_at.as_deref())
    }

    /// Ends `run` at `ended_at`, or now without one.
    fn end_run(&mut self, run: &OpenRun, outcome: &str, ended_at: Option<&str>) -> Result<()> {
        self.tx
            .execute(
                "UPDATE runs SET outcome = ?2, ended_at = ?3
                 WHERE id = ?1",
                params![run.id, outcome, ended_at.unwrap_or(&self.at_text)],
            )
            .db()?;
        self.change(ChangeEntry {
            repo: Some(run.repo.clone()),
            subject: run.subject.clone(),
            field: "outcome".to_owned(),
            old: None,
            new: Some(outcome.to_owned()),
            reason: None,
        })
    }

    fn observe_step(&mut self, repo: &RepoId, seen: &StepObservation) -> Result<()> {
        let repo = repo.to_string();
        let before = self
            .tx
            .query_row(
                "SELECT step, waits_on FROM issue_steps WHERE repo = ?1 AND issue = ?2",
                params![repo, seen.issue],
                |r| Ok(StoredStep { step: r.get(0)?, waits_on: r.get(1)? }),
            )
            .optional()
            .db()?;
        let (step, waits_on) = (seen.step.as_str(), seen.waits_on.map(WaitsOn::as_str));
        if before.as_ref().is_some_and(|before| before.step == step && before.waits_on.as_deref() == waits_on) {
            return Ok(());
        }
        if before.as_ref().is_none_or(|before| before.step != step) {
            let (old, waited_on) = before.map(|before| (before.step, before.waits_on)).unzip();
            self.tx
                .execute(
                    "INSERT INTO step_changes (at, repo, issue, old, new, waited_on) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![self.at_text, repo, seen.issue, old, step, waited_on.flatten()],
                )
                .db()?;
        }
        self.tx
            .execute(
                "INSERT INTO issue_steps (repo, issue, step, waits_on, since) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(repo, issue) DO UPDATE SET waits_on = excluded.waits_on,
                     since = CASE WHEN step = excluded.step THEN since ELSE excluded.since END,
                     step = excluded.step",
                params![repo, seen.issue, step, waits_on, self.at_text],
            )
            .db()?;
        Ok(())
    }

    fn observe_open(&mut self, repo: &RepoId, pr: &PullRequestObservation) -> Result<()> {
        let number = pr_number_param(pr.number)?;
        let issue = pr.issue.as_ref().map(stored_issue);
        let before = self
            .tx
            .query_row(
                "SELECT state, head_sha, ci, review, title, opened_at FROM pull_requests
                 WHERE repo = ?1 AND number = ?2",
                params![repo.to_string(), number],
                |r| {
                    Ok(StoredPullRequest {
                        state: r.get(0)?,
                        head_sha: r.get(1)?,
                        ci: r.get(2)?,
                        review: r.get(3)?,
                        title: r.get(4)?,
                        opened_at: r.get(5)?,
                    })
                },
            )
            .optional()
            .db()?;
        let now = StoredPullRequest {
            state: OPEN.to_owned(),
            head_sha: pr.head_sha.clone(),
            ci: pr.ci.clone(),
            review: pr.review.clone(),
            title: Some(pr.title.clone()),
            opened_at: pr.opened_at.map(rfc3339_utc).transpose()?,
        };
        if before.as_ref() == Some(&now) {
            return Ok(());
        }
        self.tx
            .execute(
                "INSERT INTO pull_requests (repo, number, issue, head_sha, ci, review, state, updated_at, title,
                                            opened_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(repo, number) DO UPDATE SET issue = excluded.issue, head_sha = excluded.head_sha,
                     ci = excluded.ci, review = excluded.review, state = excluded.state,
                     updated_at = excluded.updated_at, title = excluded.title, opened_at = excluded.opened_at",
                params![
                    repo.to_string(),
                    number,
                    issue,
                    now.head_sha,
                    now.ci,
                    now.review,
                    now.state,
                    self.at_text,
                    now.title,
                    now.opened_at
                ],
            )
            .db()?;
        let subject = pull_request_subject(pr.number);
        for (field, old, new) in now.differences(before.as_ref()) {
            let reason = match field {
                "state" => pr.issue.as_ref().map(|issue| format!("for {issue}")),
                "CI" => pr.ci_run.clone(),
                _ => None,
            };
            let field = field.to_owned();
            self.change(ChangeEntry { repo: Some(repo.clone()), subject: subject.clone(), field, old, new, reason })?;
        }
        Ok(())
    }

    fn close_pull_request(&mut self, repo: &RepoId, closed: &ClosedObservation) -> Result<()> {
        let (state, merged_at) = match closed.ending {
            PullRequestEnding::Merged => ("merged", Some(rfc3339_utc(closed.ended_at)?)),
            PullRequestEnding::Closed => ("closed", None),
        };
        let ended = self
            .tx
            .execute(
                "UPDATE pull_requests SET state = ?3, updated_at = ?4, title = ?5, url = ?6, merged_at = ?7
                 WHERE repo = ?1 AND number = ?2 AND state = 'open'",
                params![
                    repo.to_string(),
                    pr_number_param(closed.number)?,
                    state,
                    self.at_text,
                    closed.title,
                    closed.url,
                    merged_at
                ],
            )
            .db()?;
        if ended == 0 {
            return Ok(());
        }
        self.change(ChangeEntry {
            repo: Some(repo.clone()),
            subject: pull_request_subject(closed.number),
            field: "state".to_owned(),
            old: Some(OPEN.to_owned()),
            new: Some(state.to_owned()),
            reason: None,
        })
    }

    fn keep_wait(&mut self, repo: &RepoId, before: Option<&WaitObservation>, wait: &WaitObservation) -> Result<()> {
        if before == Some(wait) {
            return Ok(());
        }
        let until = wait.until.map(rfc3339_utc).transpose()?;
        self.tx
            .execute(
                "INSERT INTO waits (repo, work, condition, reason, waits_on, until, since)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(repo, work, condition) DO UPDATE
                 SET reason = excluded.reason, waits_on = excluded.waits_on, until = excluded.until",
                params![
                    repo.to_string(),
                    wait.work,
                    wait.condition,
                    wait.reason,
                    wait.waits_on.as_str(),
                    until,
                    self.at_text
                ],
            )
            .db()?;
        if before.is_some_and(|before| before.reason == wait.reason) {
            return Ok(());
        }
        self.change(ChangeEntry {
            repo: Some(repo.clone()),
            subject: wait.work.clone(),
            field: "wait".to_owned(),
            old: before.map(|before| before.reason.clone()),
            new: Some(wait.reason.clone()),
            reason: None,
        })
    }

    fn end_wait(&mut self, repo: &RepoId, wait: &WaitObservation) -> Result<()> {
        self.tx
            .execute(
                "DELETE FROM waits WHERE repo = ?1 AND work = ?2 AND condition = ?3",
                params![repo.to_string(), wait.work, wait.condition],
            )
            .db()?;
        self.change(ChangeEntry {
            repo: Some(repo.clone()),
            subject: wait.work.clone(),
            field: "wait".to_owned(),
            old: Some(wait.reason.clone()),
            new: None,
            reason: None,
        })
    }

    fn record_fault(&mut self, repo: Option<&RepoId>, call: &str, error: &str) -> Result<()> {
        let repo_name = repo.map(ToString::to_string);
        let open: Option<(i64, String)> = self
            .tx
            .query_row(
                "SELECT id, error FROM faults WHERE repo IS ?1 AND call = ?2 AND cleared_at IS NULL",
                params![repo_name, call],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .db()?;
        let old = match open {
            Some((id, before)) => {
                self.tx
                    .execute(
                        "UPDATE faults SET error = ?2, last_seen = ?3,
                             count = count + (last_seen < ?3) WHERE id = ?1",
                        params![id, error, self.at_text],
                    )
                    .db()?;
                if before == error {
                    return Ok(());
                }
                Some(before)
            }
            None => {
                self.tx
                    .execute(
                        "INSERT INTO faults (repo, call, error, first_seen, last_seen) VALUES (?1, ?2, ?3, ?4, ?4)",
                        params![repo_name, call, error, self.at_text],
                    )
                    .db()?;
                None
            }
        };
        self.change(ChangeEntry {
            repo: repo.cloned(),
            subject: call.to_owned(),
            field: "fault".to_owned(),
            old,
            new: Some(error.to_owned()),
            reason: None,
        })
    }

    fn faults_before(&self, since: u64) -> Result<Vec<OpenFault>> {
        let mut stmt = self
            .tx
            .prepare("SELECT id, repo, call, count FROM faults WHERE cleared_at IS NULL AND last_seen < ?1 ORDER BY id")
            .db()?;
        let rows = stmt
            .query_map([rfc3339_utc(since)?], |r| Ok((r.get(0)?, r.get::<_, Option<String>>(1)?, r.get(2)?, r.get(3)?)))
            .db()?;
        rows.map(|row| {
            let (id, repo, call, count) = row.db()?;
            Ok(OpenFault { id, repo: repo.as_deref().map(RepoId::parse).transpose()?, call, count })
        })
        .collect()
    }

    fn clear_fault(&mut self, fault: &OpenFault) -> Result<()> {
        self.tx.execute("UPDATE faults SET cleared_at = ?2 WHERE id = ?1", params![fault.id, self.at_text]).db()?;
        self.change(ChangeEntry {
            repo: fault.repo.clone(),
            subject: fault.call.clone(),
            field: "fault".to_owned(),
            old: Some(format!("failed in {} passes", fault.count)),
            new: None,
            reason: None,
        })
    }
}

/// `pull_requests.state` of a pull request that has not merged or closed.
const OPEN: &str = "open";

#[derive(PartialEq, Eq)]
struct StoredPullRequest {
    state: String,
    head_sha: String,
    ci: String,
    review: Option<String>,
    title: Option<String>,
    opened_at: Option<String>,
}

type FieldChange = (&'static str, Option<String>, Option<String>);

impl StoredPullRequest {
    /// Lists the fields that differ from `before`, but not the title or the opening time, which are no change of the
    /// pull request's state. A pull request seen for the first time only opened.
    fn differences(&self, before: Option<&Self>) -> Vec<FieldChange> {
        let Some(before) = before else {
            return vec![("state", None, Some(self.state.clone()))];
        };
        [
            ("state", Some(&before.state), Some(&self.state)),
            ("head", Some(&before.head_sha), Some(&self.head_sha)),
            ("CI", Some(&before.ci), Some(&self.ci)),
            ("review", before.review.as_ref(), self.review.as_ref()),
        ]
        .into_iter()
        .filter(|(_, old, new)| old != new)
        .map(|(field, old, new)| (field, old.cloned(), new.cloned()))
        .collect()
    }
}

fn record_issue(tx: &Transaction<'_>, repo: &RepoId, issue: &TrackedIssue) -> Result<()> {
    let state = match issue.state {
        IssueState::Open => OPEN,
        IssueState::Closed => "closed",
    };
    tx.execute(
        "INSERT INTO issues (repo, issue, title, state, opened_at, closed_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(repo, issue) DO UPDATE SET title = excluded.title, state = excluded.state,
             opened_at = excluded.opened_at, closed_at = excluded.closed_at, updated_at = excluded.updated_at",
        params![
            repo.to_string(),
            issue.id.to_string(),
            issue.title,
            state,
            rfc3339_utc(issue.opened_at)?,
            issue.closed_at.map(rfc3339_utc).transpose()?,
            rfc3339_utc(issue.updated_at)?
        ],
    )
    .db()?;
    Ok(())
}

fn only(changes: Vec<Change>) -> Result<Change> {
    changes.into_iter().next().ok_or_else(|| Error::Database("the change was not recorded".to_owned()))
}

/// What the subject of a change to a pull request holds before its number.
pub(crate) const PULL_REQUEST_SUBJECT_PREFIX: &str = "PR ";

fn pull_request_subject(number: u64) -> String {
    format!("{PULL_REQUEST_SUBJECT_PREFIX}{number}")
}

/// Returns `issue` as `pull_requests.issue` holds it: its number, or a Linear identifier such as `OPS-7`.
pub(crate) fn stored_issue(issue: &IssueId) -> String {
    issue.number().map_or_else(|| issue.to_string(), |number| number.to_string())
}

pub(crate) fn id_to_sql(id: u64) -> Result<i64> {
    i64::try_from(id).map_err(|err| Error::Database(format!("row id out of range: {err}")))
}

pub(crate) fn sql_to_id(id: i64) -> Result<u64> {
    u64::try_from(id).map_err(|err| Error::Database(format!("row id out of range: {err}")))
}

fn changes_after(conn: &Connection, id: u64) -> Result<Vec<Change>> {
    let id = i64::try_from(id).map_err(|err| Error::Database(format!("change id out of range: {err}")))?;
    let mut stmt = conn
        .prepare(
            "SELECT id, CAST(strftime('%s', at) AS INTEGER), repo, subject, field, old, new, reason FROM changes
             WHERE id > ?1 ORDER BY id",
        )
        .db()?;
    read_changes(&mut stmt, [id])
}

/// Reads each change `stmt` selects with `params`. It must select the columns of `changes` in table order, with `at`
/// as epoch seconds.
pub(crate) fn read_changes(stmt: &mut Statement<'_>, params: impl Params) -> Result<Vec<Change>> {
    let rows = stmt
        .query_map(params, |r| {
            Ok((
                (r.get(0)?, r.get(1)?, r.get::<_, Option<String>>(2)?),
                (r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?),
            ))
        })
        .db()?;
    rows.map(|row| {
        let ((id, at, repo), (subject, field, old, new, reason)) = row.db()?;
        let repo = repo.as_deref().map(RepoId::parse).transpose()?;
        let entry = ChangeEntry { repo, subject, field, old, new, reason };
        Ok(Change { id: sql_to_id(id)?, at: sql_to_epoch(at)?, entry })
    })
    .collect()
}

fn open_runs(conn: &Connection) -> Result<Vec<OpenRun>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, repo, issue, pull_request, agent, terminal, state, status_message, started_at FROM runs
                 WHERE ended_at IS NULL ORDER BY id",
        )
        .db()?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                (r.get::<_, i64>(0)?, r.get::<_, String>(1)?),
                (r.get::<_, Option<String>>(2)?, r.get::<_, Option<i64>>(3)?),
                (r.get::<_, String>(4)?, r.get::<_, String>(5)?),
                (r.get(6)?, r.get(7)?, r.get(8)?),
            ))
        })
        .db()?;
    rows.map(|row| {
        let ((id, repo), (issue, pull_request), (agent, terminal), (state, status_message, started_at)) = row.db()?;
        let work = match (issue, pull_request) {
            (Some(issue), _) => issue,
            (None, Some(number)) => pull_request_subject(pr_number_from_sql(number)?),
            (None, None) => return Err(Error::Database(format!("run {id} names no issue or pull request"))),
        };
        let subject = format!("{work}/{agent}");
        Ok(OpenRun { id, repo: RepoId::parse(&repo)?, agent, subject, terminal, state, status_message, started_at })
    })
    .collect()
}

fn stored_waits(conn: &Connection, repo: &RepoId) -> Result<Vec<WaitObservation>> {
    let mut stmt = conn
        .prepare(
            "SELECT work, condition, reason, waits_on, CAST(strftime('%s', until) AS INTEGER)
             FROM waits WHERE repo = ?1 ORDER BY work, condition",
        )
        .db()?;
    let rows =
        stmt.query_map([repo.to_string()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).db()?;
    rows.map(|row| stored_wait(row.db()?)).collect()
}

fn stored_wait(row: (String, String, String, String, Option<i64>)) -> Result<WaitObservation> {
    let (work, condition, reason, waits_on, until) = row;
    let waits_on = WaitsOn::parse(&waits_on)
        .ok_or_else(|| Error::Database(format!("{work} waits on nobody egregore knows: {waits_on}")))?;
    Ok(WaitObservation { work, condition, waits_on, reason, until: until.map(sql_to_epoch).transpose()? })
}
