//! What the published tables take from the board: verdicts and answers, without what anyone wrote.

use egregore_contracts::error::Result;
use egregore_contracts::is_aeon_name;
use egregore_divining_domain::{AuthorRole, ParentKind, ParentRef};
use rusqlite::Row;
use rusqlite::types::Type;

use crate::{DbResult as _, DiviningStore};

/// The verdict on one spec revision. Times here and below are Unix epoch seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecVerdictGiven {
    pub repo: String,
    /// The issue in its display form, such as `#42` or `OPS-7`.
    pub issue: String,
    /// `approved` or `denied`.
    pub verdict: String,
    pub at: u64,
}

/// One answer to a request on the board or to a servitor's question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GivenAnswer {
    /// An [`AuthorRole`].
    pub answered_by: String,
    /// The kind of the verdict, or `answered` for a question that no thread put before the operator.
    pub answer: String,
    /// The repository of the spec or the question, as `owner/repo`.
    pub repo: Option<String>,
    /// The issue of the spec or the question in its display form, such as `#42` or `OPS-7`.
    pub issue: Option<String>,
    /// What the thread is about, such as `acme/app#7`, which may be a pull request.
    pub parent_ref: Option<ParentRef>,
    pub asked_at: u64,
    pub answered_at: u64,
}

impl DiviningStore {
    /// Returns every spec revision that has a verdict.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`](egregore_contracts::error::Error::Database) on SQLite failure.
    pub fn spec_verdicts(&self) -> Result<Vec<SpecVerdictGiven>> {
        let sql = "SELECT repo, issue, verdict, verdict_at FROM specs
                   WHERE verdict IS NOT NULL AND verdict_at IS NOT NULL";
        self.rows(sql, |row| {
            Ok(SpecVerdictGiven { repo: row.get(0)?, issue: row.get(1)?, verdict: row.get(2)?, at: row.get(3)? })
        })
    }

    /// Returns every verdict on an attachment, and every answer to a question that no such verdict gave. A question that
    /// egregore withdrew has a verdict of the factory and no answer.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`](egregore_contracts::error::Error::Database) on SQLite failure.
    pub fn given_answers(&self) -> Result<Vec<GivenAnswer>> {
        let mut answers = self.attachment_answers()?;
        answers.extend(self.direct_answers()?);
        Ok(answers)
    }

    fn attachment_answers(&self) -> Result<Vec<GivenAnswer>> {
        let sql = "SELECT v.actor_role, v.verdict,
                          COALESCE(q.repo, IIF(a.kind = 'spec_draft', a.payload_json ->> 'repo', NULL)),
                          COALESCE(q.issue, IIF(a.kind = 'spec_draft', a.payload_json ->> 'issue', NULL)),
                          t.parent_ref, COALESCE(m.created_at, t.created_at), v.resolved_at, t.parent_kind
                   FROM attachment_verdicts v
                   JOIN attachments a ON a.id = v.attachment_id
                   JOIN threads t ON t.id = a.thread_id
                   LEFT JOIN messages m ON m.id = a.message_id
                   LEFT JOIN questions q ON q.id = t.parent_ref
                   WHERE v.actor_role != 'factory'";
        self.rows(sql, |row| {
            Ok(GivenAnswer {
                answered_by: row.get(0)?,
                answer: row.get(1)?,
                repo: row.get(2)?,
                issue: row.get(3)?,
                parent_ref: parent_ref(row.get(4)?, row.get::<_, Option<String>>(7)?.as_deref())?,
                asked_at: row.get(5)?,
                answered_at: row.get(6)?,
            })
        })
    }

    /// Returns the answers to questions whose thread, if they have one, holds no verdict. A verdict answers the others.
    fn direct_answers(&self) -> Result<Vec<GivenAnswer>> {
        let sql = "SELECT answered_by, repo, issue, at, answered_at FROM questions
                   WHERE answered_by IS NOT NULL AND answered_at IS NOT NULL
                     AND NOT EXISTS (SELECT 1 FROM attachments a JOIN attachment_verdicts v ON v.attachment_id = a.id
                                     WHERE a.thread_id = questions.thread_id)";
        self.rows(sql, |row| {
            let name: String = row.get(0)?;
            let role = if is_aeon_name(&name) { AuthorRole::Aeon } else { AuthorRole::Operator };
            Ok(GivenAnswer {
                answered_by: role.as_str().to_owned(),
                answer: "answered".to_owned(),
                repo: Some(row.get(1)?),
                issue: Some(row.get(2)?),
                parent_ref: None,
                asked_at: row.get(3)?,
                answered_at: row.get(4)?,
            })
        })
    }

    fn rows<T>(&self, sql: &str, read: impl Fn(&Row<'_>) -> rusqlite::Result<T>) -> Result<Vec<T>> {
        let mut statement = self.conn.prepare(sql).db()?;
        statement.query_map([], |row| read(row)).db()?.collect::<rusqlite::Result<_>>().db()
    }
}

fn parent_ref(name: Option<String>, kind: Option<&str>) -> rusqlite::Result<Option<ParentRef>> {
    let kind = kind.map(ParentKind::parse).transpose();
    let kind = kind.map_err(|err| rusqlite::Error::FromSqlConversionFailure(7, Type::Text, Box::new(err)))?;
    Ok(name.map(|name| ParentRef { name, kind }))
}

#[cfg(test)]
mod tests {
    use egregore_divining_domain::{
        AttachmentPayload, AuthorRole, BoardId, NewAttachment, NewQuestion, NewThread, NewVerdict, ParentRef, Urgency,
        VerdictKind,
    };

    use super::GivenAnswer;
    use crate::DiviningStore;

    fn question() -> NewQuestion {
        NewQuestion {
            at: 100,
            agent: "scribe".to_owned(),
            repo: "acme/app".to_owned(),
            issue: "#42".to_owned(),
            question: "Which format?".to_owned(),
            why: "The issue names none.".to_owned(),
        }
    }

    #[test]
    fn a_question_on_the_board_that_is_answered_directly_counts_once() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let raised = store.ask(&question()).expect("ask");
        let thread = NewThread {
            tags: Vec::new(),
            id: None,
            board_id: BoardId::parse("general").expect("board"),
            author_id: "aeon".to_owned(),
            author_role: AuthorRole::Aeon,
            title: "Which format?".to_owned(),
            body: String::new(),
            urgency: Urgency::Normal,
            parent_ref: Some(ParentRef { name: raised.id.clone(), kind: None }),
            attachments: Vec::new(),
            created_at: 120,
        };
        store.post_thread(&thread).expect("raise");
        store.answer_question(&raised.id, "aeon", "JSON.", 160).expect("answer");

        // Execute
        let answers = store.given_answers().expect("answers");

        // Assert
        let given: Vec<_> = answers.iter().map(|given| (given.answered_by.as_str(), given.answered_at)).collect();
        assert_eq!(given, [("aeon", 160)]);
    }

    #[test]
    fn a_question_that_egregore_withdraws_counts_as_no_answer() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let poll = AttachmentPayload::Poll {
            question: "How does this work go on?".to_owned(),
            why_now: "Its agent stalled.".to_owned(),
            options: vec!["Start a new agent".to_owned(), "Send it back".to_owned()],
            recommendation: "Start a new agent".to_owned(),
        };
        let thread = NewThread {
            tags: Vec::new(),
            id: None,
            board_id: BoardId::parse("general").expect("board"),
            author_id: "factory".to_owned(),
            author_role: AuthorRole::Factory,
            title: "Stalled agent".to_owned(),
            body: String::new(),
            urgency: Urgency::Normal,
            parent_ref: None,
            attachments: vec![NewAttachment { id: None, payload: poll }],
            created_at: 120,
        };
        let attachment = store.post_thread(&thread).expect("ask").attachments[0].id.clone();

        // Execute
        let withdrawal = NewVerdict {
            actor_id: "factory".to_owned(),
            actor_role: AuthorRole::Factory,
            ..NewVerdict::by_operator(attachment, VerdictKind::Ack, 240)
        };
        store.submit_verdict(&withdrawal).expect("withdraw");

        // Assert
        assert_eq!(store.given_answers().expect("answers"), []);
    }

    #[test]
    fn a_question_that_the_operator_answers_on_the_board_counts_once_with_its_issue() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        let raised = store.ask(&question()).expect("ask");
        let direct = store.ask(&question()).expect("ask");
        store.ask(&question()).expect("ask without an answer");
        store.answer_question(&direct.id, "aeon", "JSON.", 160).expect("answer");
        let poll = AttachmentPayload::Poll {
            question: "Which?".to_owned(),
            why_now: "It is asked.".to_owned(),
            options: vec!["JSON".to_owned(), "TOML".to_owned()],
            recommendation: "JSON".to_owned(),
        };
        let thread = NewThread {
            tags: Vec::new(),
            id: None,
            board_id: BoardId::parse("general").expect("board"),
            author_id: "aeon".to_owned(),
            author_role: AuthorRole::Aeon,
            title: "Which format?".to_owned(),
            body: String::new(),
            urgency: Urgency::Normal,
            parent_ref: Some(ParentRef { name: raised.id.clone(), kind: None }),
            attachments: vec![NewAttachment { id: None, payload: poll }],
            created_at: 120,
        };
        let thread = store.post_thread(&thread).expect("raise");
        let attachment = thread.attachments[0].id.clone();
        let verdict = NewVerdict {
            choice: Some("JSON".to_owned()),
            ..NewVerdict::by_operator(attachment, VerdictKind::Choice, 240)
        };
        store.submit_verdict(&verdict).expect("verdict");

        // Execute
        let answers = store.given_answers().expect("answers");

        // Assert
        let answer = |answered_by: &str, answer: &str, parent_ref, asked_at, answered_at| GivenAnswer {
            answered_by: answered_by.to_owned(),
            answer: answer.to_owned(),
            repo: Some("acme/app".to_owned()),
            issue: Some("#42".to_owned()),
            parent_ref,
            asked_at,
            answered_at,
        };
        assert_eq!(
            answers,
            [
                answer("operator", "choice", Some(ParentRef { name: raised.id, kind: None }), 120, 240),
                answer("aeon", "answered", None, 100, 160)
            ]
        );
    }
}
