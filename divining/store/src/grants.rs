//! The files the operator let each agent change: the paths of approved `file_request` attachments on the threads the
//! agent started. The sandbox mounts these writable over the read-only guardrails.

use std::collections::BTreeSet;

use egregore_contracts::error::Result;
use egregore_divining_domain::{AttachmentKind, AttachmentPayload};

use crate::{DiviningStore, db_err};

impl DiviningStore {
    /// Returns the paths of every approved file request on the threads `author` started.
    ///
    /// # Errors
    ///
    /// Returns [`egregore_contracts::Error::Database`] on `SQLite` failure, or a validation error for a malformed payload.
    pub fn approved_files(&self, author: &str) -> Result<BTreeSet<String>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT a.payload_json FROM attachments a
                 JOIN threads t ON t.id = a.thread_id
                 JOIN attachment_verdicts v ON v.attachment_id = a.id
                 WHERE a.kind = 'file_request' AND v.verdict = 'approve' AND t.author_id = ?1",
            )
            .map_err(|e| db_err(&e))?;
        let payloads = stmt
            .query_map([author], |r| r.get::<_, String>(0))
            .map_err(|e| db_err(&e))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| db_err(&e))?;
        let mut files = BTreeSet::new();
        for json in payloads {
            if let AttachmentPayload::FileRequest { files: requested } =
                AttachmentPayload::from_json(AttachmentKind::FileRequest, &json)?
            {
                files.extend(requested.into_iter().map(|file| file.path));
            }
        }
        Ok(files)
    }
}

#[cfg(test)]
mod tests {
    use egregore_contracts::ids::BoardId;
    use egregore_divining_domain::{
        AttachmentPayload, AuthorRole, NewAttachment, NewThread, NewVerdict, RequestedFile, Urgency, VerdictKind,
    };

    use crate::DiviningStore;

    fn request(store: &DiviningStore, author: &str, path: &str, verdict: Option<VerdictKind>) {
        let thread = store
            .post_thread(&NewThread {
                id: None,
                board_id: BoardId::parse("general").expect("board"),
                author_id: author.to_owned(),
                author_role: AuthorRole::Servitor,
                title: format!("May I change {path}?"),
                body: "Needed for the fix".to_owned(),
                urgency: Urgency::Blocking,
                parent_ref: None,
                attachments: vec![NewAttachment {
                    id: None,
                    payload: AttachmentPayload::FileRequest {
                        files: vec![RequestedFile { path: path.to_owned(), reason: "fix".to_owned() }],
                    },
                }],
                created_at: 1_000,
            })
            .expect("post");
        if let Some(verdict) = verdict {
            let attachment = thread.attachments.first().expect("attachment").id.clone();
            let resolution = NewVerdict {
                attachment_id: attachment,
                actor_id: "xarillian".to_owned(),
                actor_role: AuthorRole::Operator,
                verdict,
                choice: None,
                note: String::new(),
                message_id: None,
                resolved_at: 1_010,
            };
            store.submit_verdict(&resolution).expect("verdict");
        }
    }

    #[test]
    fn an_agent_may_change_only_the_files_approved_on_its_own_threads() {
        // Setup
        let store = DiviningStore::open_in_memory().expect("store");
        request(&store, "ldthmrgp", ".github/workflows/ci.yml", Some(VerdictKind::Approve));
        request(&store, "ldthmrgp", ".agents/egregore.toml", Some(VerdictKind::Refuse));
        request(&store, "ldthmrgp", ".githooks/pre-commit", None);
        request(&store, "qzvbnkpw", ".claude/settings.json", Some(VerdictKind::Approve));

        // Execute
        let granted = store.approved_files("ldthmrgp").expect("grants");

        // Assert
        assert_eq!(granted.into_iter().collect::<Vec<_>>(), [".github/workflows/ci.yml"]);
    }
}
