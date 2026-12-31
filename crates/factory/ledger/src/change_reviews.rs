//! The reviews of each change before its pull request opens, with their findings.

use egregore_contracts::time::rfc3339_utc;
use rusqlite::{Connection, Row, params};

use egregore_factory_rules::adversarial_review::{
    AgentModel, ChangeReview, ClaimedChange, Finding, FindingAnswer, FindingId, ReportedFinding, ReviewCase, ReviewId,
    ReviewQuestion, ReviewState,
};
use egregore_factory_rules::config::TrackerKind;
use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{ChangeReviewStore, IssueId, RepoId, ReviewRequest, UnreportedEnd};

use super::{DbResult as _, SqliteLedger, epoch_to_sql, sql_to_epoch, write_transaction};

const COLUMNS: &str = "issue, episode, number, branch, commit_sha, author_harness, author_model, reviewer_harness,
     reviewer_model, terminal, state, failed_starts, question_thread, question_case, answered_case,
     CAST(strftime('%s', delivered_at) AS INTEGER) AS delivered_at, CAST(strftime('%s', closed_at) AS INTEGER) AS closed_at";
const OF_REVIEW: &str = "repo = ?1 AND issue = ?2 AND episode = ?3 AND number = ?4";

impl ChangeReviewStore for SqliteLedger {
    fn request_review(&self, request: &ReviewRequest, at: u64) -> Result<()> {
        let ReviewRequest { id, branch, commit, author } = request;
        let ClaimedChange { repo, issue, episode } = &id.change;
        let tx = write_transaction(&self.conn)?;
        let withdrawn = format!("DELETE FROM change_reviews WHERE {OF_REVIEW} AND state = 'withdrawn'");
        tx.execute(&withdrawn, params![repo.to_string(), issue.to_string(), epoch_to_sql(*episode)?, id.number])
            .db()?;
        let stored = tx
            .execute(
                "INSERT OR IGNORE INTO change_reviews
                     (repo, issue, episode, number, branch, commit_sha, author_harness, author_model, state, requested_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'requested', ?9)",
                params![
                    repo.to_string(),
                    issue.to_string(),
                    epoch_to_sql(*episode)?,
                    id.number,
                    branch,
                    commit,
                    author.harness,
                    author.model,
                    rfc3339_utc(at)?
                ],
            )
            .db()?;
        if stored == 0 {
            return Err(Error::Validation(format!("review {} of {issue} was already requested", id.number)));
        }
        tx.commit().db()
    }

    fn reviews_of(&self, change: &ClaimedChange) -> Result<Vec<ChangeReview>> {
        let ClaimedChange { repo, issue, episode } = change;
        let query = format!(
            "SELECT {COLUMNS} FROM change_reviews WHERE repo = ?1 AND issue = ?2 AND episode = ?3 ORDER BY number"
        );
        let mut stmt = self.conn.prepare(&query).db()?;
        let of_change = params![repo.to_string(), issue.to_string(), epoch_to_sql(*episode)?];
        let rows = stmt.query_map(of_change, |row| Ok(self.review(repo, issue.clone(), row))).db()?;
        rows.map(|row| row.db()?).collect()
    }

    fn unfinished_reviews(&self, repo: &RepoId, tracker: TrackerKind) -> Result<Vec<ChangeReview>> {
        let query = format!(
            "SELECT {COLUMNS} FROM change_reviews AS review WHERE repo = ?1 AND EXISTS (
                 SELECT 1 FROM change_reviews AS open
                 WHERE open.repo = review.repo AND open.issue = review.issue AND open.episode = review.episode
                       AND (open.delivered_at IS NULL OR open.closed_at IS NULL)
             ) ORDER BY issue, episode, number"
        );
        let mut stmt = self.conn.prepare(&query).db()?;
        let read = |row: &Row<'_>| {
            let issue: String = row.get("issue").db()?;
            self.review(repo, IssueId::parse_for_tracker(&issue, tracker)?, row)
        };
        let rows = stmt.query_map([repo.to_string()], |row| Ok(read(row))).db()?;
        rows.map(|row| row.db()?).collect()
    }

    fn record_reviewer_start(&self, id: &ReviewId, reviewer: &AgentModel, terminal: &str, at: u64) -> Result<()> {
        let set = "state = 'running', reviewer_harness = ?5, reviewer_model = ?6, terminal = ?7, started_at = ?8,
                   failed_starts = 0, answered_case = NULL, closed_at = NULL";
        let AgentModel { harness, model } = reviewer;
        update(&self.conn, id, set, &[&harness, &model, &terminal, &rfc3339_utc(at)?]).map(drop)
    }

    fn record_failed_reviewer_start(&self, id: &ReviewId) -> Result<()> {
        update(&self.conn, id, "failed_starts = failed_starts + 1", &[]).map(drop)
    }

    fn record_report(&self, id: &ReviewId, findings: &[ReportedFinding], at: u64) -> Result<()> {
        let tx = write_transaction(&self.conn)?;
        let set = "state = 'reported', ended_at = ?5, question_thread = NULL,
                   question_case = NULL";
        if state_of(&tx, id)? != Some(ReviewState::Running) {
            return Err(Error::Validation(format!("review {} of {} is no longer open", id.number, id.change.issue)));
        }
        update(&tx, id, set, &[&rfc3339_utc(at)?])?;
        for (number, ReportedFinding { title, text }) in (1_u32..).zip(findings) {
            let ClaimedChange { repo, issue, episode } = &id.change;
            tx.execute(
                "INSERT INTO review_findings (repo, issue, episode, review, number, title, text)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![repo.to_string(), issue.to_string(), epoch_to_sql(*episode)?, id.number, number, title, text],
            )
            .db()?;
        }
        tx.commit().db()
    }

    fn answer_finding(&self, change: &ClaimedChange, finding: FindingId, answer: &FindingAnswer) -> Result<()> {
        let ClaimedChange { repo, issue, episode } = change;
        let (answer, reason) = match answer {
            FindingAnswer::ActedOn => (ACTED_ON, None),
            FindingAnswer::Declined { reason } => (DECLINED, Some(reason)),
        };
        let answered = self
            .conn
            .execute(
                "UPDATE review_findings SET answer = ?6, reason = ?7
                 WHERE repo = ?1 AND issue = ?2 AND episode = ?3 AND review = ?4 AND number = ?5",
                params![
                    repo.to_string(),
                    issue.to_string(),
                    epoch_to_sql(*episode)?,
                    finding.review,
                    finding.number,
                    answer,
                    reason
                ],
            )
            .db()?;
        if answered == 0 {
            return Err(Error::Validation(format!("the change for {issue} has no finding {finding}")));
        }
        Ok(())
    }

    fn record_review_question(&self, id: &ReviewId, question: &ReviewQuestion) -> Result<()> {
        let set = "question_thread = ?5, question_case = ?6";
        update(&self.conn, id, set, &[&question.thread, &question.case.as_str()]).map(drop)
    }

    fn close_review_question(&self, id: &ReviewId, answered: Option<ReviewCase>) -> Result<()> {
        let set = "question_thread = NULL, question_case = NULL, answered_case = ?5";
        update(&self.conn, id, set, &[&answered.map(ReviewCase::as_str)]).map(drop)
    }

    fn restart_review(&self, id: &ReviewId) -> Result<()> {
        let set = "state = 'requested', reviewer_harness = NULL, reviewer_model = NULL, terminal = NULL,
                   started_at = NULL, failed_starts = 0, question_thread = NULL, question_case = NULL";
        update(&self.conn, id, set, &[]).map(drop)
    }

    fn end_review(&self, id: &ReviewId, end: UnreportedEnd, at: u64) -> Result<()> {
        let state = match end {
            UnreportedEnd::Skipped => ReviewState::Skipped,
            UnreportedEnd::Withdrawn => ReviewState::Withdrawn,
        };
        let set = "state = ?5, ended_at = ?6, question_thread = NULL, question_case = NULL";
        update(&self.conn, id, set, &[&state.as_str(), &rfc3339_utc(at)?]).map(drop)
    }

    fn record_review_delivery(&self, id: &ReviewId, at: u64) -> Result<()> {
        update(&self.conn, id, "delivered_at = ?5", &[&rfc3339_utc(at)?]).map(drop)
    }

    fn record_reviewer_closed(&self, id: &ReviewId, at: u64) -> Result<()> {
        update(&self.conn, id, "closed_at = ?5", &[&rfc3339_utc(at)?]).map(drop)
    }
}

const ACTED_ON: &str = "acted_on";
const DECLINED: &str = "declined";

/// Applies `set` to review `id`. The parameters of `set` start at `?5`.
fn update(conn: &Connection, id: &ReviewId, set: &str, values: &[&dyn rusqlite::ToSql]) -> Result<usize> {
    let ClaimedChange { repo, issue, episode } = &id.change;
    let (repo, issue, episode) = (repo.to_string(), issue.to_string(), epoch_to_sql(*episode)?);
    let of_review: [&dyn rusqlite::ToSql; 4] = [&repo, &issue, &episode, &id.number];
    let params = [of_review.as_slice(), values].concat();
    conn.execute(&format!("UPDATE change_reviews SET {set} WHERE {OF_REVIEW}"), params.as_slice()).db()
}

fn state_of(conn: &Connection, id: &ReviewId) -> Result<Option<ReviewState>> {
    use rusqlite::OptionalExtension as _;

    let ClaimedChange { repo, issue, episode } = &id.change;
    let state: Option<String> = conn
        .query_row(
            &format!("SELECT state FROM change_reviews WHERE {OF_REVIEW}"),
            params![repo.to_string(), issue.to_string(), epoch_to_sql(*episode)?, id.number],
            |row| row.get(0),
        )
        .optional()
        .db()?;
    Ok(state.as_deref().and_then(ReviewState::parse))
}

impl SqliteLedger {
    fn review(&self, repo: &RepoId, issue: IssueId, row: &Row<'_>) -> Result<ChangeReview> {
        let episode = sql_to_epoch(row.get("episode").db()?)?;
        let id =
            ReviewId { change: ClaimedChange { repo: repo.clone(), issue, episode }, number: row.get("number").db()? };
        let invalid = |what: &str| Error::Database(format!("{id} has no valid {what}"));
        let case = |column: &str| {
            let text: Option<String> = row.get(column).db()?;
            text.map(|text| ReviewCase::parse(&text).ok_or_else(|| invalid(column))).transpose()
        };
        let time = |column: &str| row.get::<_, Option<i64>>(column).db()?.map(sql_to_epoch).transpose();
        let thread: Option<String> = row.get("question_thread").db()?;
        let reviewer: Option<String> = row.get("reviewer_harness").db()?;
        let reviewer_model = row.get("reviewer_model").db()?;
        Ok(ChangeReview {
            branch: row.get("branch").db()?,
            commit: row.get("commit_sha").db()?,
            author: AgentModel { harness: row.get("author_harness").db()?, model: row.get("author_model").db()? },
            reviewer: reviewer.map(|harness| AgentModel { harness, model: reviewer_model }),
            terminal: row.get("terminal").db()?,
            state: ReviewState::parse(&row.get::<_, String>("state").db()?).ok_or_else(|| invalid("state"))?,
            failed_starts: row.get("failed_starts").db()?,
            question: thread.zip(case("question_case")?).map(|(thread, case)| ReviewQuestion { thread, case }),
            answered_case: case("answered_case")?,
            delivered_at: time("delivered_at")?,
            closed_at: time("closed_at")?,
            findings: self.findings(&id)?,
            id,
        })
    }

    fn findings(&self, id: &ReviewId) -> Result<Vec<Finding>> {
        let ClaimedChange { repo, issue, episode } = &id.change;
        let mut stmt = self
            .conn
            .prepare(
                "SELECT number, title, text, answer, reason FROM review_findings
                 WHERE repo = ?1 AND issue = ?2 AND episode = ?3 AND review = ?4 ORDER BY number",
            )
            .db()?;
        let of_review = params![repo.to_string(), issue.to_string(), epoch_to_sql(*episode)?, id.number];
        let read = |row: &Row<'_>| {
            let finding = FindingId { review: id.number, number: row.get("number").db()? };
            let answer: Option<String> = row.get("answer").db()?;
            let answer = match (answer.as_deref(), row.get("reason").db()?) {
                (None, _) => None,
                (Some(ACTED_ON), _) => Some(FindingAnswer::ActedOn),
                (Some(DECLINED), Some(reason)) => Some(FindingAnswer::Declined { reason }),
                (Some(_), _) => return Err(Error::Database(format!("{id} has no valid answer to {finding}"))),
            };
            let reported = ReportedFinding { title: row.get("title").db()?, text: row.get("text").db()? };
            Ok(Finding { id: finding, reported, answer })
        };
        let rows = stmt.query_map(of_review, |row| Ok(read(row))).db()?;
        rows.map(|row| row.db()?).collect()
    }
}
