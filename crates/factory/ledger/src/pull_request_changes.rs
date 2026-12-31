//! The last change that the operator made to each held pull request.

use std::collections::BTreeSet;

use rusqlite::{Connection, Row, params};

use egregore_contracts::too_late_to_undo;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    IssueAction, PullRequestAction, PullRequestChange, PullRequestChangeState, PullRequestChangeStore,
    PullRequestChanges, RepoId, ShownPullRequest, UndoTime,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::issue_choices::{issue_key, ms_to_sql, sql_to_ms, stored_choice, write_choice};
use super::state::{id_to_sql, sql_to_id};
use super::{
    DbResult as _, SqliteLedger, StateReader, epoch_to_sql, pr_number_from_sql, pr_number_param, sql_to_epoch,
    write_transaction,
};

impl StateReader {
    /// Returns the last change that the operator made to each pull request.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure or a stored row that does not parse.
    pub fn pull_request_changes(&self) -> Result<PullRequestChanges> {
        read_changes(&self.conn)
    }
}

impl PullRequestChangeStore for SqliteLedger {
    fn pull_request_changes(&self) -> Result<PullRequestChanges> {
        read_changes(&self.conn)
    }

    fn change_pull_request(
        &self,
        shown: &ShownPullRequest,
        action: PullRequestAction,
        undo: UndoTime,
    ) -> Result<PullRequestChange> {
        let tx = write_transaction(&self.conn)?;
        let (repo, number) = (shown.repo.to_string(), pr_number_param(shown.number)?);
        let earlier = changes(&tx, "WHERE repo = ?1 AND pr_number = ?2", params![repo, number])?.into_iter().next();
        if earlier.is_some_and(|change| change.state == PullRequestChangeState::Applying) {
            let applying = "egregore is applying your last action on this pull request.";
            return Err(Error::Validation(applying.to_owned()));
        }
        tx.execute("DELETE FROM pull_request_changes WHERE repo = ?1 AND pr_number = ?2", params![repo, number])
            .db()?;
        let state = PullRequestChangeState::Waiting;
        tx.execute(
            "INSERT INTO pull_request_changes
                 (repo, pr_number, head_sha, tracker_kind, issue, action_json, undo_until_ms, undo_ms, state_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                repo,
                number,
                shown.head_sha,
                shown.issue.as_ref().map(|issue| issue.tracker().as_str()),
                shown.issue.as_ref().map(ToString::to_string),
                to_json(&action)?,
                ms_to_sql(undo.until_ms()),
                ms_to_sql(undo.length_ms),
                to_json(&state)?
            ],
        )
        .db()?;
        let id = sql_to_id(tx.last_insert_rowid())?;
        tx.commit().db()?;
        Ok(PullRequestChange {
            id,
            pull_request: shown.clone(),
            action,
            undo_until_ms: undo.until_ms(),
            undo_ms: undo.length_ms,
            applied_at: None,
            state,
        })
    }

    fn undo_pull_request_change(&self, id: u64) -> Result<PullRequestChange> {
        let tx = write_transaction(&self.conn)?;
        let can_undo = |change: &PullRequestChange| match change.state {
            PullRequestChangeState::Waiting | PullRequestChangeState::NotApplied { .. } => true,
            PullRequestChangeState::Applying | PullRequestChangeState::Applied => false,
        };
        let change = change_with(&tx, id)?.filter(can_undo).ok_or_else(too_late_to_undo)?;
        tx.execute("DELETE FROM pull_request_changes WHERE id = ?1", [id_to_sql(id)?]).db()?;
        tx.commit().db()?;
        Ok(change)
    }

    fn take_up_pull_request_change(&self, id: u64) -> Result<Option<PullRequestChange>> {
        let tx = write_transaction(&self.conn)?;
        let waiting = change_with(&tx, id)?.filter(|change| change.state == PullRequestChangeState::Waiting);
        let Some(change) = waiting else { return Ok(None) };
        let state = PullRequestChangeState::Applying;
        write_state(&tx, id, &state)?;
        tx.commit().db()?;
        Ok(Some(PullRequestChange { state, ..change }))
    }

    fn conclude_pull_request_change(&self, id: u64, now: u64) -> Result<()> {
        let tx = write_transaction(&self.conn)?;
        let Some(change) = change_taken_up(&tx, id)? else { return Ok(()) };
        write_state(&tx, id, &PullRequestChangeState::Applied)?;
        tx.execute(
            "UPDATE pull_request_changes SET applied_at = ?2 WHERE id = ?1",
            params![id_to_sql(id)?, epoch_to_sql(now)?],
        )
        .db()?;
        if let (PullRequestAction::Approve, Some(issue)) = (change.action, &change.pull_request.issue) {
            let repo = &change.pull_request.repo;
            if let Some(choice) = stored_choice(&tx, repo, issue)? {
                write_choice(&tx, repo, issue, &choice.after(IssueAction::Release, now))?;
            }
        }
        tx.commit().db()
    }

    fn refuse_pull_request_change(&self, id: u64, reason: &str) -> Result<()> {
        let tx = write_transaction(&self.conn)?;
        if change_taken_up(&tx, id)?.is_some() {
            write_state(&tx, id, &PullRequestChangeState::NotApplied { reason: reason.to_owned() })?;
        }
        tx.commit().db()
    }

    fn send_pull_request_change_again(&self, id: u64, undo: UndoTime) -> Result<PullRequestChange> {
        let tx = write_transaction(&self.conn)?;
        let change = change_with(&tx, id)?
            .filter(|change| matches!(change.state, PullRequestChangeState::NotApplied { .. }))
            .ok_or_else(|| Error::Validation("There is no such change to send again.".to_owned()))?;
        let state = PullRequestChangeState::Waiting;
        write_state(&tx, id, &state)?;
        tx.execute(
            "UPDATE pull_request_changes SET undo_until_ms = ?2, undo_ms = ?3 WHERE id = ?1",
            params![id_to_sql(id)?, ms_to_sql(undo.until_ms()), ms_to_sql(undo.length_ms)],
        )
        .db()?;
        tx.commit().db()?;
        Ok(PullRequestChange { undo_until_ms: undo.until_ms(), undo_ms: undo.length_ms, state, ..change })
    }

    fn refuse_unfinished_pull_request_changes(&self, reason: &str) -> Result<()> {
        let refused = to_json(&PullRequestChangeState::NotApplied { reason: reason.to_owned() })?;
        let [waiting, applying] = [PullRequestChangeState::Waiting, PullRequestChangeState::Applying];
        self.conn
            .execute(
                "UPDATE pull_request_changes SET state_json = ?1 WHERE state_json IN (?2, ?3)",
                [refused, to_json(&waiting)?, to_json(&applying)?],
            )
            .map(drop)
            .db()
    }

    fn drop_changes_of_closed_pull_requests(&self, repo: &RepoId, open: &BTreeSet<u64>) -> Result<()> {
        let tx = write_transaction(&self.conn)?;
        let changed = changes(&tx, "WHERE repo = ?1", [repo.to_string()])?;
        for change in changed.iter().filter(|change| !open.contains(&change.pull_request.number)) {
            tx.execute("DELETE FROM pull_request_changes WHERE id = ?1", [id_to_sql(change.id)?]).db()?;
        }
        tx.commit().db()
    }
}

fn write_state(conn: &Connection, id: u64, state: &PullRequestChangeState) -> Result<()> {
    conn.execute(
        "UPDATE pull_request_changes SET state_json = ?2 WHERE id = ?1",
        params![id_to_sql(id)?, to_json(state)?],
    )
    .map(drop)
    .db()
}

fn change_with(conn: &Connection, id: u64) -> Result<Option<PullRequestChange>> {
    Ok(changes(conn, "WHERE id = ?1", [id_to_sql(id)?])?.into_iter().next())
}

fn change_taken_up(conn: &Connection, id: u64) -> Result<Option<PullRequestChange>> {
    Ok(change_with(conn, id)?.filter(|change| change.state == PullRequestChangeState::Applying))
}

fn read_changes(conn: &Connection) -> Result<PullRequestChanges> {
    let keyed = |change: PullRequestChange| ((change.pull_request.repo.clone(), change.pull_request.number), change);
    Ok(changes(conn, "", [])?.into_iter().map(keyed).collect())
}

/// Returns the changes that `filter`, an SQL `WHERE` clause over `values`, picks.
fn changes(conn: &Connection, filter: &str, values: impl rusqlite::Params) -> Result<Vec<PullRequestChange>> {
    let sql = format!(
        "SELECT id, repo, pr_number, head_sha, tracker_kind, issue, action_json, undo_until_ms, undo_ms, applied_at,
                state_json
         FROM pull_request_changes {filter} ORDER BY id"
    );
    let mut stmt = conn.prepare(&sql).db()?;
    let rows = stmt.query_map(values, StoredChange::read).db()?;
    rows.map(|row| row.db()?.parse()).collect()
}

/// A row of `pull_request_changes`.
struct StoredChange {
    id: i64,
    repo: String,
    number: i64,
    head_sha: String,
    /// The tracker and the issue, or `None` for a pull request without an issue.
    issue: Option<(String, String)>,
    action: String,
    undo_until_ms: i64,
    undo_ms: i64,
    applied_at: Option<i64>,
    state: String,
}

impl StoredChange {
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        let (kind, issue): (Option<String>, Option<String>) = (row.get(4)?, row.get(5)?);
        Ok(Self {
            id: row.get(0)?,
            repo: row.get(1)?,
            number: row.get(2)?,
            head_sha: row.get(3)?,
            issue: kind.zip(issue),
            action: row.get(6)?,
            undo_until_ms: row.get(7)?,
            undo_ms: row.get(8)?,
            applied_at: row.get(9)?,
            state: row.get(10)?,
        })
    }

    fn parse(self) -> Result<PullRequestChange> {
        let issue = self.issue.map(|(kind, issue)| issue_key(&self.repo, &kind, &issue)).transpose()?;
        Ok(PullRequestChange {
            id: sql_to_id(self.id)?,
            pull_request: ShownPullRequest {
                repo: RepoId::parse(&self.repo)?,
                number: pr_number_from_sql(self.number)?,
                head_sha: self.head_sha,
                issue: issue.map(|(_, issue)| issue),
            },
            action: from_json(&self.action)?,
            undo_until_ms: sql_to_ms(self.undo_until_ms)?,
            undo_ms: sql_to_ms(self.undo_ms)?,
            applied_at: self.applied_at.map(sql_to_epoch).transpose()?,
            state: from_json(&self.state)?,
        })
    }
}

fn to_json(value: &impl Serialize) -> Result<String> {
    serde_json::to_string(value).map_err(|err| Error::Database(format!("a change of a pull request: {err}")))
}

fn from_json<T: DeserializeOwned>(json: &str) -> Result<T> {
    serde_json::from_str(json).map_err(|err| Error::Database(format!("a stored change of a pull request: {err}")))
}
