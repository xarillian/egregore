//! The stalls of agents that the daemon stopped, one row for each stopped run, and the sessions they count for.

use std::path::Path;

use egregore_contracts::time::rfc3339_utc;
use rusqlite::{Connection, OptionalExtension as _, Row, params};

use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::fingerprint::Fingerprint;
use egregore_factory_rules::ports::{
    AgentObservation, AgentSession, AgentStage, RepoId, RunWork, SessionStall, StallOutcome, StallRecord, StalledRun,
};

use super::state::sql_to_id;
use super::{DbResult as _, pr_number_from_sql, sql_to_epoch};

pub(crate) fn run_session(conn: &Connection, terminal: &str) -> Result<Option<AgentSession>> {
    let session = conn
        .query_row(
            "SELECT harness, session_id, transcript FROM runs WHERE terminal = ?1 AND ended_at IS NULL ORDER BY id",
            [terminal],
            |row| Ok(session_of(row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional();
    Ok(session.db()?.flatten())
}

pub(crate) fn record_stall(conn: &Connection, terminal: &str, stall: &StallRecord, at: u64) -> Result<()> {
    let StallRecord { reason, next_step, report, last_message, head_sha } = stall;
    conn.execute(
        "INSERT OR IGNORE INTO stalls (run, at, reason, next_step, report, last_message, head_sha)
         SELECT id, ?2, ?3, ?4, ?5, ?6, ?7 FROM runs WHERE terminal = ?1 AND ended_at IS NULL",
        params![terminal, rfc3339_utc(at)?, reason, next_step, report, last_message, head_sha],
    )
    .db()?;
    Ok(())
}

pub(crate) fn record_resume_timeout(conn: &Connection, id: u64) -> Result<()> {
    conn.execute("UPDATE stalls SET resume_timeouts = resume_timeouts + 1 WHERE run = ?1", [id_to_sql(id)?]).db()?;
    Ok(())
}

pub(crate) fn record_resume_failure(conn: &Connection, id: u64, reason: &str) -> Result<()> {
    conn.execute("UPDATE stalls SET resume_failure = ?2 WHERE run = ?1", params![id_to_sql(id)?, reason]).db()?;
    Ok(())
}

pub(crate) fn record_stall_question(conn: &Connection, id: u64, thread: &str) -> Result<()> {
    conn.execute("UPDATE stalls SET thread = ?2 WHERE run = ?1", params![id_to_sql(id)?, thread]).db()?;
    Ok(())
}

pub(crate) fn record_sent_back(conn: &Connection, id: u64) -> Result<()> {
    let sent_back = StallOutcome::SentBack.as_str();
    conn.execute(
        "UPDATE stalls SET outcome = ?2 WHERE run = ?1 AND ended_at IS NULL",
        params![id_to_sql(id)?, sent_back],
    )
    .db()?;
    Ok(())
}

pub(crate) fn end_stall(conn: &Connection, id: u64, outcome: StallOutcome, at: u64) -> Result<()> {
    conn.execute(
        "UPDATE stalls SET outcome = COALESCE(outcome, ?2), ended_at = ?3 WHERE run = ?1 AND ended_at IS NULL",
        params![id_to_sql(id)?, outcome.as_str(), rfc3339_utc(at)?],
    )
    .db()?;
    Ok(())
}

pub(crate) fn open_stalls(conn: &Connection) -> Result<Vec<StalledRun>> {
    let mut stmt = conn
        .prepare(
            "SELECT runs.id, repo, issue, pull_request, stage, agent, terminal, harness, model, effort, worktree, branch,
                    COALESCE(state, '') AS state, status_message, fingerprint, session_id, transcript,
                    CAST(strftime('%s', at) AS INTEGER) AS at, reason, next_step, report, last_message, head_sha,
                    resume_timeouts, resume_failure, thread, stalls.outcome IS ?1 AS is_sent_back
             FROM stalls JOIN runs ON runs.id = stalls.run
             WHERE stalls.ended_at IS NULL ORDER BY runs.id",
        )
        .db()?;
    let rows = stmt.query_map([StallOutcome::SentBack.as_str()], |row| Ok(open_stall(conn, row))).db()?;
    rows.map(|row| row.db()?).collect()
}

fn open_stall(conn: &Connection, row: &Row<'_>) -> Result<StalledRun> {
    let id: i64 = row.get("id").db()?;
    let run = stalled_run(id, row)?;
    let stall = StallRecord {
        reason: row.get("reason").db()?,
        next_step: row.get("next_step").db()?,
        report: row.get("report").db()?,
        last_message: row.get("last_message").db()?,
        head_sha: row.get("head_sha").db()?,
    };
    let session_stalls = match &run.session {
        Some(session) => session_stalls(conn, session)?,
        None => vec![SessionStall { at: sql_to_epoch(row.get("at").db()?)?, reason: stall.reason.clone() }],
    };
    Ok(StalledRun {
        id: sql_to_id(id)?,
        unanswered_replacements: 1 + replacements_before(conn, id, &run)?,
        run,
        stall,
        session_stalls,
        resume_timeouts: row.get("resume_timeouts").db()?,
        resume_failure: row.get("resume_failure").db()?,
        thread: row.get("thread").db()?,
        is_sent_back: row.get("is_sent_back").db()?,
    })
}

fn stalled_run(id: i64, row: &Row<'_>) -> Result<AgentObservation> {
    let invalid = |what: &str| Error::Database(format!("run {id} has no valid {what}"));
    let work = match (row.get("issue").db()?, row.get::<_, Option<i64>>("pull_request").db()?) {
        (Some(issue), _) => RunWork::Issue(issue),
        (None, Some(number)) => RunWork::PullRequest(pr_number_from_sql(number)?),
        (None, None) => return Err(invalid("issue or pull request")),
    };
    let stage: Option<String> = row.get("stage").db()?;
    let harness: String = row.get("harness").db()?;
    let fingerprint: Option<String> = row.get("fingerprint").db()?;
    Ok(AgentObservation {
        repo: RepoId::parse(&row.get::<_, String>("repo").db()?)?,
        work,
        stage: stage.as_deref().and_then(AgentStage::from_label).ok_or_else(|| invalid("stage"))?,
        agent: row.get("agent").db()?,
        terminal: row.get("terminal").db()?,
        session: session_of(harness.clone(), row.get("session_id").db()?, row.get("transcript").db()?),
        harness,
        model: row.get("model").db()?,
        effort: row.get("effort").db()?,
        worktree: row.get("worktree").db()?,
        branch: row.get("branch").db()?,
        state: row.get("state").db()?,
        status_message: row.get("status_message").db()?,
        fingerprint: fingerprint
            .map(|text| Fingerprint::parse(&text).ok_or_else(|| invalid("fingerprint")))
            .transpose()?,
    })
}

fn session_of(harness: String, session_id: Option<String>, transcript: Option<String>) -> Option<AgentSession> {
    let (session_id, transcript) = session_id.zip(transcript)?;
    Some(AgentSession { harness, session_id, transcript: Path::new(&transcript).to_path_buf() })
}

/// Lists the stalls of every run of `session`, oldest first.
fn session_stalls(conn: &Connection, session: &AgentSession) -> Result<Vec<SessionStall>> {
    let mut stmt = conn
        .prepare(
            "SELECT CAST(strftime('%s', at) AS INTEGER), reason FROM stalls JOIN runs ON runs.id = stalls.run
             WHERE harness = ?1 AND session_id = ?2 ORDER BY runs.id",
        )
        .db()?;
    let rows = stmt.query_map([&session.harness, &session.session_id], |row| Ok((row.get(0)?, row.get(1)?))).db()?;
    rows.map(|row| {
        let (at, reason) = row.db()?;
        Ok(SessionStall { at: sql_to_epoch(at)?, reason })
    })
    .collect()
}

/// Counts the runs right before run `id`, on its fingerprint and stage, that stalled and ended in a new agent without the
/// operator's answer. A run that did not stall ends the row, and a run without a fingerprint has none.
fn replacements_before(conn: &Connection, id: i64, run: &AgentObservation) -> Result<usize> {
    let Some(fingerprint) = &run.fingerprint else { return Ok(0) };
    let mut stmt = conn
        .prepare(
            "SELECT thread IS NULL AND stalls.outcome IS ?4 FROM runs LEFT JOIN stalls ON stalls.run = runs.id
             WHERE fingerprint = ?1 AND stage = ?2 AND runs.id < ?3 ORDER BY runs.id DESC",
        )
        .db()?;
    let replaced = StallOutcome::Replaced.as_str();
    let rows =
        stmt.query_map(params![fingerprint.as_str(), run.stage.as_str(), id, replaced], |row| row.get(0)).db()?;
    let earlier: Vec<bool> = rows.collect::<rusqlite::Result<_>>().db()?;
    Ok(earlier.into_iter().take_while(|unanswered| *unanswered).count())
}

fn id_to_sql(id: u64) -> Result<i64> {
    i64::try_from(id).map_err(|err| Error::Database(format!("run id out of range: {err}")))
}
