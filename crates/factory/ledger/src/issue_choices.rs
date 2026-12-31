//! What the operator chose about single issues, and the last change of each.

use rusqlite::{Connection, OptionalExtension as _, Row, Transaction, params};

use egregore_contracts::issue_control::IssueActionKind;
use egregore_contracts::too_late_to_undo;
use egregore_factory_rules::config::TrackerKind;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{
    ChosenIssues, IssueAction, IssueChange, IssueChangeState, IssueChoice, IssueChoiceStore, IssueId, RepoId, UndoTime,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::state::{id_to_sql, sql_to_id};
use super::{DbResult as _, SqliteLedger, StateReader, write_transaction};

/// An issue that the ledger has as open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenIssue {
    pub repo: RepoId,
    /// The issue as its tracker writes it, such as `#12` or `OPS-7`.
    pub issue: String,
    pub title: String,
}

impl StateReader {
    /// Returns the choice about each issue, with its last change.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure or a stored row that does not parse.
    pub fn chosen_issues(&self) -> Result<ChosenIssues> {
        read_chosen_issues(&self.conn)
    }

    /// Returns the open issues of every repository, the last updated first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] when the issues cannot be read.
    pub fn open_issues(&self) -> Result<Vec<OpenIssue>> {
        let sql = "SELECT repo, issue, title FROM issues WHERE state = 'open' ORDER BY updated_at DESC, repo, issue";
        let mut stmt = self.conn.prepare(sql).db()?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?))).db()?;
        rows.map(|row| {
            let (repo, issue, title) = row.db()?;
            Ok(OpenIssue { repo: RepoId::parse(&repo)?, issue, title })
        })
        .collect()
    }
}

impl IssueChoiceStore for SqliteLedger {
    fn chosen_issues(&self) -> Result<ChosenIssues> {
        read_chosen_issues(&self.conn)
    }

    fn change_issue(&self, repo: &RepoId, issue: &IssueId, action: IssueAction, undo: UndoTime) -> Result<IssueChange> {
        let tx = write_transaction(&self.conn)?;
        let change = record_change(&tx, repo, issue, action, undo)?;
        tx.commit().db()?;
        Ok(change)
    }

    fn bring_back_removed(&self, repo: &RepoId, undo: UndoTime) -> Result<Vec<IssueChange>> {
        let tx = write_transaction(&self.conn)?;
        let chosen = read_chosen_issues(&tx)?;
        let removed = chosen.iter().filter(|((owner, _), chosen)| owner == repo && chosen.is_left_out());
        let changes = removed
            .map(|((_, issue), _)| record_change(&tx, repo, issue, IssueAction::BringBack, undo))
            .collect::<Result<_>>()?;
        tx.commit().db()?;
        Ok(changes)
    }

    fn settle_issue_change(&self, id: u64) -> Result<Option<IssueChange>> {
        let tx = write_transaction(&self.conn)?;
        let waiting = change_with(&tx, id)?.filter(|change| change.state == IssueChangeState::Waiting);
        let settled = waiting.map(|change| apply(&tx, change)).transpose()?;
        tx.commit().db()?;
        Ok(settled)
    }

    fn undo_issue_change(&self, id: u64, now_ms: u64) -> Result<IssueChange> {
        let tx = write_transaction(&self.conn)?;
        let change = change_with(&tx, id)?.ok_or_else(too_late_to_undo)?;
        if change.state == IssueChangeState::Applied {
            if change.undo_until_ms <= now_ms {
                return Err(too_late_to_undo());
            }
            write_choice(&tx, &change.repo, &change.issue, &change.before)?;
        }
        tx.execute("DELETE FROM issue_changes WHERE id = ?1", [id_to_sql(id)?]).db()?;
        tx.commit().db()?;
        Ok(change)
    }

    fn send_issue_change_again(&self, id: u64, undo: UndoTime) -> Result<IssueChange> {
        let tx = write_transaction(&self.conn)?;
        let change = change_with(&tx, id)?
            .filter(|change| change.state == IssueChangeState::NotApplied)
            .ok_or_else(|| Error::Validation("There is no such change to send again.".to_owned()))?;
        let change = IssueChange {
            undo_until_ms: undo.until_ms(),
            undo_ms: undo.length_ms,
            state: IssueChangeState::Waiting,
            ..change
        };
        tx.execute(
            "UPDATE issue_changes SET undo_until_ms = ?2, undo_ms = ?3, state = ?4 WHERE id = ?1",
            params![
                id_to_sql(id)?,
                ms_to_sql(change.undo_until_ms),
                ms_to_sql(change.undo_ms),
                state_name(change.state)
            ],
        )
        .db()?;
        tx.commit().db()?;
        Ok(change)
    }

    fn mark_issue_changes_not_applied(&self) -> Result<()> {
        let states = [IssueChangeState::NotApplied, IssueChangeState::Waiting].map(state_name);
        self.conn.execute("UPDATE issue_changes SET state = ?1 WHERE state = ?2", states).map(drop).db()
    }

    fn take_start(&self, repo: &RepoId, issue: &IssueId) -> Result<()> {
        let tx = write_transaction(&self.conn)?;
        let mut change = change_of(&tx, repo, issue)?;
        // The claim does what a start still waits to do.
        let waits = |change: &IssueChange| {
            change.state == IssueChangeState::Waiting && change.action.kind() == IssueActionKind::Start
        };
        if change.as_ref().is_some_and(waits) {
            change = change.map(|start| apply(&tx, start)).transpose()?;
        }
        if let Some(choice) = stored_choice(&tx, repo, issue)? {
            write_choice(&tx, repo, issue, &choice.claimed())?;
        }
        // An undo must not bring the start back.
        if let Some(change) = change {
            let before = to_json(&change.before.claimed())?;
            tx.execute(
                "UPDATE issue_changes SET before_json = ?2 WHERE id = ?1",
                params![id_to_sql(change.id)?, before],
            )
            .db()?;
        }
        tx.commit().db()
    }

    fn drop_choices_of_closed_issues(&self, repo: &RepoId) -> Result<()> {
        let tx = write_transaction(&self.conn)?;
        for table in ["issue_choices", "issue_changes"] {
            // `pull_requests.issue` holds `7` where the other tables hold `#7`.
            let sql = format!(
                "DELETE FROM {table} WHERE repo = ?1
                 AND issue IN (SELECT issue FROM issues WHERE repo = ?1 AND state = 'closed')
                 AND ltrim(issue, '#') NOT IN (
                     SELECT CAST(issue AS TEXT) FROM pull_requests
                     WHERE repo = ?1 AND state = 'open' AND issue IS NOT NULL
                 )"
            );
            tx.execute(&sql, [repo.to_string()]).db()?;
        }
        tx.commit().db()
    }
}

/// Settles or replaces the earlier change of `issue`, records `action`, and applies it unless it waits.
fn record_change(
    tx: &Transaction<'_>,
    repo: &RepoId,
    issue: &IssueId,
    action: IssueAction,
    undo: UndoTime,
) -> Result<IssueChange> {
    if let Some(earlier) = change_of(tx, repo, issue)?.filter(|change| change.is_settled_by(action.kind())) {
        apply(tx, earlier)?;
    }
    let kind = issue.tracker().as_str();
    let key = params![repo.to_string(), kind, issue.to_string()];
    tx.execute("DELETE FROM issue_changes WHERE repo = ?1 AND tracker_kind = ?2 AND issue = ?3", key).db()?;
    let before = stored_choice(tx, repo, issue)?.unwrap_or_default();
    let state = if action.waits() { IssueChangeState::Waiting } else { IssueChangeState::Applied };
    tx.execute(
        "INSERT INTO issue_changes (repo, tracker_kind, issue, action_json, before_json, undo_until_ms, undo_ms, state)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            repo.to_string(),
            kind,
            issue.to_string(),
            to_json(&action)?,
            to_json(&before)?,
            ms_to_sql(undo.until_ms()),
            ms_to_sql(undo.length_ms),
            state_name(state)
        ],
    )
    .db()?;
    // Read the ID before the choice is written, which inserts a row too.
    let id = sql_to_id(tx.last_insert_rowid())?;
    if !action.waits() {
        write_choice(tx, repo, issue, &before.after(action, undo.from_secs()))?;
    }
    Ok(IssueChange {
        id,
        repo: repo.clone(),
        issue: issue.clone(),
        action,
        before,
        undo_until_ms: undo.until_ms(),
        undo_ms: undo.length_ms,
        state,
    })
}

/// Applies the waiting `change` to the choice and returns it as applied.
fn apply(tx: &Transaction<'_>, change: IssueChange) -> Result<IssueChange> {
    let before = stored_choice(tx, &change.repo, &change.issue)?.unwrap_or_default();
    let after = before.after(change.action, change.undo_until_ms / 1000);
    write_choice(tx, &change.repo, &change.issue, &after)?;
    let state = IssueChangeState::Applied;
    // What waited for its undo time can no longer be undone, even when a newer change ends that time early.
    tx.execute(
        "UPDATE issue_changes SET state = ?2, undo_until_ms = 0 WHERE id = ?1",
        params![id_to_sql(change.id)?, state_name(state)],
    )
    .db()?;
    Ok(IssueChange { state, undo_until_ms: 0, ..change })
}

pub(crate) fn write_choice(tx: &Transaction<'_>, repo: &RepoId, issue: &IssueId, choice: &IssueChoice) -> Result<()> {
    tx.execute(
        "INSERT OR REPLACE INTO issue_choices (repo, tracker_kind, issue, choice_json) VALUES (?1, ?2, ?3, ?4)",
        params![repo.to_string(), issue.tracker().as_str(), issue.to_string(), to_json(choice)?],
    )
    .map(drop)
    .db()
}

pub(crate) fn stored_choice(conn: &Connection, repo: &RepoId, issue: &IssueId) -> Result<Option<IssueChoice>> {
    let json: Option<String> = conn
        .query_row(
            "SELECT choice_json FROM issue_choices WHERE repo = ?1 AND tracker_kind = ?2 AND issue = ?3",
            params![repo.to_string(), issue.tracker().as_str(), issue.to_string()],
            |row| row.get(0),
        )
        .optional()
        .db()?;
    json.map(|json| from_json(&json)).transpose()
}

fn read_chosen_issues(conn: &Connection) -> Result<ChosenIssues> {
    let mut chosen = ChosenIssues::new();
    let mut stmt = conn.prepare("SELECT repo, tracker_kind, issue, choice_json FROM issue_choices").db()?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, String>(3)?))).db()?;
    for row in rows {
        let (repo, kind, issue, json): (String, String, String, String) = row.db()?;
        chosen.entry(issue_key(&repo, &kind, &issue)?).or_default().choice = from_json(&json)?;
    }
    for change in changes(conn, "", [])? {
        let key = (change.repo.clone(), change.issue.clone());
        chosen.entry(key).or_default().change = Some(change);
    }
    Ok(chosen)
}

fn change_with(conn: &Connection, id: u64) -> Result<Option<IssueChange>> {
    Ok(changes(conn, "WHERE id = ?1", [id_to_sql(id)?])?.into_iter().next())
}

fn change_of(conn: &Connection, repo: &RepoId, issue: &IssueId) -> Result<Option<IssueChange>> {
    let kind = issue.tracker().as_str().to_owned();
    let key = [repo.to_string(), kind, issue.to_string()];
    Ok(changes(conn, "WHERE repo = ?1 AND tracker_kind = ?2 AND issue = ?3", key)?.into_iter().next())
}

/// Returns the changes that `filter`, an SQL `WHERE` clause over `values`, picks.
fn changes(conn: &Connection, filter: &str, values: impl rusqlite::Params) -> Result<Vec<IssueChange>> {
    let sql = format!(
        "SELECT id, repo, tracker_kind, issue, action_json, before_json, undo_until_ms, undo_ms, state
         FROM issue_changes {filter} ORDER BY id"
    );
    let mut stmt = conn.prepare(&sql).db()?;
    let rows = stmt.query_map(values, StoredChange::read).db()?;
    rows.map(|row| row.db()?.parse()).collect()
}

/// A row of `issue_changes`.
struct StoredChange {
    id: i64,
    repo: String,
    kind: String,
    issue: String,
    action: String,
    before: String,
    undo_until_ms: i64,
    undo_ms: i64,
    state: String,
}

impl StoredChange {
    fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            repo: row.get(1)?,
            kind: row.get(2)?,
            issue: row.get(3)?,
            action: row.get(4)?,
            before: row.get(5)?,
            undo_until_ms: row.get(6)?,
            undo_ms: row.get(7)?,
            state: row.get(8)?,
        })
    }

    fn parse(self) -> Result<IssueChange> {
        let (repo, issue) = issue_key(&self.repo, &self.kind, &self.issue)?;
        Ok(IssueChange {
            id: sql_to_id(self.id)?,
            repo,
            issue,
            action: from_json(&self.action)?,
            before: from_json(&self.before)?,
            undo_until_ms: sql_to_ms(self.undo_until_ms)?,
            undo_ms: sql_to_ms(self.undo_ms)?,
            state: parse_state(&self.state)?,
        })
    }
}

pub(crate) fn issue_key(repo: &str, kind: &str, issue: &str) -> Result<(RepoId, IssueId)> {
    let kind = TrackerKind::parse(kind)
        .ok_or_else(|| Error::Database(format!("unknown tracker kind `{kind}` in a choice about an issue")))?;
    Ok((RepoId::parse(repo)?, IssueId::parse_for_tracker(issue, kind)?))
}

const fn state_name(state: IssueChangeState) -> &'static str {
    match state {
        IssueChangeState::Waiting => "waiting",
        IssueChangeState::Applied => "applied",
        IssueChangeState::NotApplied => "not_applied",
    }
}

fn parse_state(raw: &str) -> Result<IssueChangeState> {
    [IssueChangeState::Waiting, IssueChangeState::Applied, IssueChangeState::NotApplied]
        .into_iter()
        .find(|state| state_name(*state) == raw)
        .ok_or_else(|| Error::Database(format!("unknown state `{raw}` of a change of an issue")))
}

pub(crate) fn to_json(value: &impl Serialize) -> Result<String> {
    serde_json::to_string(value).map_err(|err| Error::Database(format!("a choice of the operator: {err}")))
}

pub(crate) fn from_json<T: DeserializeOwned>(json: &str) -> Result<T> {
    serde_json::from_str(json).map_err(|err| Error::Database(format!("a stored choice of the operator: {err}")))
}

/// Converts a time in milliseconds. A time past what SQLite holds is stored as the latest it holds.
pub(crate) fn ms_to_sql(ms: u64) -> i64 {
    i64::try_from(ms).unwrap_or(i64::MAX)
}

pub(crate) fn sql_to_ms(ms: i64) -> Result<u64> {
    u64::try_from(ms).map_err(|err| Error::Database(format!("a negative time of a change: {err}")))
}
