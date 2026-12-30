//! The `questions` servitors put to the aeon.

use egregore_contracts::error::{Error, Result};
use egregore_divining_domain::{Answer, AttachmentVerdict, NewQuestion, QUESTION_ID_PREFIX, Question};
use rusqlite::{Connection, OptionalExtension as _, Row, params};

use crate::{DbResult, DiviningStore, to_i64, to_u64, write_transaction};

const QUESTION_SELECT: &str = "SELECT id, at, agent, repo, issue, question, why, thread_id, answer, answered_by, \
                               answered_at FROM questions";

impl DiviningStore {
    /// Records a servitor's question.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if the question leaves out who asks, what, or why, or [`Error::Database`] on
    /// SQLite failure.
    pub fn ask(&self, asked: &NewQuestion) -> Result<Question> {
        asked.validate()?;
        let tx = write_transaction(&self.conn)?;
        let next: i64 =
            self.conn.query_row("SELECT COALESCE(MAX(rowid), 0) + 1 FROM questions", [], |row| row.get(0)).db()?;
        let id = format!("{QUESTION_ID_PREFIX}{next}");
        self.conn
            .execute(
                "INSERT INTO questions (id, at, agent, repo, issue, question, why) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    id,
                    to_i64(asked.at, "at")?,
                    asked.agent.trim(),
                    asked.repo.trim(),
                    asked.issue.trim(),
                    asked.question.trim(),
                    asked.why.trim(),
                ],
            )
            .db()?;
        tx.commit().db()?;
        self.expect_question(&id)
    }

    /// Answers question `id` as `by`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if the answer is empty, the question does not exist, or it already has an answer,
    /// or [`Error::Database`] on SQLite failure.
    pub fn answer_question(&self, id: &str, by: &str, text: &str, at: u64) -> Result<Question> {
        if text.trim().is_empty() {
            return Err(Error::Validation("an answer must not be empty".to_owned()));
        }
        let tx = write_transaction(&self.conn)?;
        let question = self.expect_question(id)?;
        if let Some(answer) = question.answer {
            return Err(Error::Validation(format!("{} already answered question `{id}`", answer.by)));
        }
        self.conn
            .execute(
                "UPDATE questions SET answer = ?2, answered_by = ?3, answered_at = ?4 WHERE id = ?1 AND answer IS NULL",
                params![id, text.trim(), by.trim(), to_i64(at, "answered_at")?],
            )
            .db()?;
        tx.commit().db()?;
        self.expect_question(id)
    }

    /// Lists every question, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn questions(&self) -> Result<Vec<Question>> {
        let mut stmt = self.conn.prepare(&format!("{QUESTION_SELECT} ORDER BY rowid")).db()?;
        let rows = stmt.query_map([], read_question).db()?.collect::<rusqlite::Result<Vec<_>>>().db()?;
        rows.into_iter().collect()
    }

    /// Returns the questions asked about `issue` of `repo`, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] when the questions cannot be read.
    pub fn questions_about(&self, repo: &str, issue: &str) -> Result<Vec<Question>> {
        let sql = format!("{QUESTION_SELECT} WHERE repo = ?1 AND issue = ?2 ORDER BY rowid");
        let mut stmt = self.conn.prepare(&sql).db()?;
        let rows = stmt.query_map(params![repo, issue], read_question).db()?;
        rows.collect::<rusqlite::Result<Vec<_>>>().db()?.into_iter().collect()
    }

    /// Returns the question `id`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] when no question has that ID, and [`Error::Database`] on SQLite failure.
    pub fn expect_question(&self, id: &str) -> Result<Question> {
        self.conn
            .query_row(&format!("{QUESTION_SELECT} WHERE id = ?1"), params![id], read_question)
            .optional()
            .db()?
            .ok_or_else(|| Error::Validation(format!("question `{id}` was not found")))?
    }
}

/// Points the open question `parent_ref` names, if it names one, at the thread that puts it before the operator.
pub(crate) fn raise_question(conn: &Connection, parent_ref: Option<&str>, thread_id: &str) -> Result<()> {
    conn.execute(
        "UPDATE questions SET thread_id = ?2 WHERE id = ?1 AND answer IS NULL",
        params![parent_ref, thread_id],
    )
    .db()?;
    Ok(())
}

/// Answers the question `thread_id` put before the operator, if any, with their verdict on it.
pub(crate) fn answer_from_verdict(conn: &Connection, thread_id: &str, verdict: &AttachmentVerdict) -> Result<()> {
    let choice = verdict.choice.as_deref().unwrap_or_else(|| verdict.verdict.as_str());
    let answer = if verdict.note.is_empty() { choice.to_owned() } else { format!("{choice}. {}", verdict.note) };
    conn.execute(
        "UPDATE questions SET answer = ?2, answered_by = ?3, answered_at = ?4 WHERE thread_id = ?1 AND answer IS NULL",
        params![thread_id, answer, verdict.actor_id, to_i64(verdict.resolved_at, "answered_at")?],
    )
    .db()?;
    Ok(())
}

fn read_question(row: &Row<'_>) -> rusqlite::Result<Result<Question>> {
    let asked_at: i64 = row.get(1)?;
    let answer: Option<(String, String, i64)> = match row.get::<_, Option<String>>(8)? {
        Some(text) => Some((text, row.get(9)?, row.get(10)?)),
        None => None,
    };
    let question = Question {
        id: row.get(0)?,
        at: 0,
        agent: row.get(2)?,
        repo: row.get(3)?,
        issue: row.get(4)?,
        question: row.get(5)?,
        why: row.get(6)?,
        thread_id: row.get(7)?,
        answer: None,
    };
    Ok(to_u64(asked_at, "at")
        .and_then(|at| Ok(Question { at, answer: answer.map(read_answer).transpose()?, ..question })))
}

fn read_answer((text, by, at): (String, String, i64)) -> Result<Answer> {
    Ok(Answer { text, by, at: to_u64(at, "answered_at")? })
}

#[cfg(test)]
mod tests {
    use egregore_divining_domain::{
        AttachmentPayload, AuthorRole, BoardId, NewAttachment, NewQuestion, NewThread, NewVerdict, ParentRef, Urgency,
        VerdictKind,
    };

    use crate::DiviningStore;
    use crate::tests::{new_database, while_another_connection_runs};

    fn asked() -> NewQuestion {
        NewQuestion {
            at: 100,
            agent: "42-ldthmrgp".to_owned(),
            repo: "acme/app".to_owned(),
            issue: "#42".to_owned(),
            question: "Which pull requests count as external?".to_owned(),
            why: "The criterion names them without defining them.".to_owned(),
        }
    }

    #[test]
    fn a_question_takes_one_answer_and_stays_off_the_board() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let question = store.ask(&asked()).expect("ask");

        // Execute
        let answered = store.answer_question(&question.id, "aeon", " Those from forks. ", 160).expect("answer");
        let again = store.answer_question(&question.id, "aeon", "All of them.", 170);

        // Assert
        let answer = answered.answer.as_ref().expect("answer");
        assert_eq!((answer.text.as_str(), answer.by.as_str(), answer.at), ("Those from forks.", "aeon", 160));
        assert!(again.is_err(), "an answer stands");
        assert_eq!(store.questions().expect("questions"), [answered]);
        assert!(store.list_threads(None, egregore_divining_domain::ThreadFilter::All).expect("threads").is_empty());
    }

    #[test]
    fn a_question_asked_while_another_connection_asks_one_gets_an_id_of_its_own() {
        // Setup
        let path = new_database("busy-ask");
        let store = DiviningStore::open(&path).expect("store");
        let other_question = "INSERT INTO questions (id, at, agent, repo, issue, question, why)
                              VALUES ('q-1', 90, 'servitor-2', 'acme/app', '#7', 'Which?', 'It is asked.')";

        // Execute
        let question = while_another_connection_runs(&path, other_question, || store.ask(&asked()));

        // Assert
        let question = question.expect("ask");
        let ids: Vec<String> = store.questions().expect("questions").into_iter().map(|asked| asked.id).collect();
        assert_eq!(ids, ["q-1".to_owned(), question.id]);
    }

    #[test]
    fn an_answer_given_while_another_connection_answers_is_refused() {
        // Setup
        let path = new_database("busy-answer");
        let store = DiviningStore::open(&path).expect("store");
        let question = store.ask(&asked()).expect("ask");
        let other_answer = "UPDATE questions SET answer = 'All of them.', answered_by = 'operator', answered_at = 150";

        // Execute
        let answered = while_another_connection_runs(&path, other_answer, || {
            store.answer_question(&question.id, "aeon", "Those from forks.", 160)
        });

        // Assert
        assert!(answered.is_err_and(|err| err.to_string().contains("operator already answered")));
    }

    #[test]
    fn the_questions_about_an_issue_leave_out_those_of_other_issues_and_repositories() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let first = store.ask(&asked()).expect("ask");
        store.ask(&NewQuestion { issue: "#7".to_owned(), ..asked() }).expect("ask about another issue");
        store.ask(&NewQuestion { repo: "acme/web".to_owned(), ..asked() }).expect("ask in another repository");
        let second = store.ask(&NewQuestion { at: 120, ..asked() }).expect("ask again");

        // Execute
        let about = store.questions_about("acme/app", "#42").expect("questions");

        // Assert
        assert_eq!(about, [first, second]);
    }

    #[test]
    fn a_question_without_words_is_refused() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");

        // Execute
        let refused = store.ask(&NewQuestion { why: " ".to_owned(), ..asked() });

        // Assert
        assert!(refused.is_err_and(|err| err.to_string().contains("why")));
    }

    #[test]
    fn the_operators_verdict_on_a_raised_question_answers_it() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let question = store.ask(&asked()).expect("ask");
        let other = store.ask(&asked()).expect("ask another");
        let raised = NewThread {
            tags: Vec::new(),
            id: None,
            board_id: BoardId::parse("general").expect("board"),
            author_id: "aeon".to_owned(),
            author_role: AuthorRole::Aeon,
            title: "Which pull requests count as external?".to_owned(),
            body: String::new(),
            urgency: Urgency::Normal,
            parent_ref: Some(ParentRef { name: question.id.clone(), kind: None }),
            attachments: vec![NewAttachment {
                id: None,
                payload: AttachmentPayload::Poll {
                    question: "Which?".to_owned(),
                    why_now: "It is asked.".to_owned(),
                    options: vec!["forks".to_owned(), "all".to_owned()],
                    recommendation: "forks".to_owned(),
                },
            }],
            created_at: 120,
        };
        let thread = store.post_thread(&raised).expect("raise");
        let raised_on = store.questions().expect("questions").first().and_then(|q| q.thread_id.clone());

        // Execute
        let verdict = NewVerdict {
            choice: Some("forks".to_owned()),
            note: "Bots too.".to_owned(),
            ..NewVerdict::by_operator(thread.attachments[0].id.clone(), VerdictKind::Choice, 200)
        };
        store.submit_verdict(&verdict).expect("verdict");

        // Assert
        assert_eq!(raised_on.as_deref(), Some(thread.summary.id.as_str()));
        let answers: Vec<Option<String>> =
            store.questions().expect("questions").into_iter().map(|q| q.answer.map(|answer| answer.text)).collect();
        assert_eq!(answers, [Some("forks. Bots too.".to_owned()), None], "{} stays open", other.id);
    }
}
