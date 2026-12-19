//! Versioned factory issue spec storage in `egregore.db`.

use egregore_contracts::error::{Error, Result};
use egregore_divining_domain::{NewSpec, SpecRecord};
use rusqlite::{OptionalExtension as _, Row, params};

use crate::{DiviningStore, db_err, to_i64, to_u32, to_u64};

impl DiviningStore {
    /// Saves a new revision of an issue spec, assigning the next monotonic revision number.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `repo`, `issue`, `author_id`, or `body` is empty, or
    /// [`Error::Database`] on SQLite failure.
    pub fn save_spec(&self, input: &NewSpec) -> Result<SpecRecord> {
        let repo = input.repo.trim();
        let issue = input.issue.trim();
        let author_id = input.author_id.trim();
        let body = input.body.trim();
        if repo.is_empty() || issue.is_empty() {
            return Err(Error::Validation("spec repo and issue must not be empty".to_owned()));
        }
        if author_id.is_empty() {
            return Err(Error::Validation("spec author_id must not be empty".to_owned()));
        }
        if body.is_empty() {
            return Err(Error::Validation("spec body must not be empty".to_owned()));
        }

        let episode_i = to_i64(input.episode, "episode")?;
        let created_i = to_i64(input.created_at, "created_at")?;

        let tx = self.conn.unchecked_transaction().map_err(|e| db_err(&e))?;
        let next_rev: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(revision), 0) + 1 FROM specs WHERE repo = ?1 AND issue = ?2 AND episode = ?3",
                params![repo, issue, episode_i],
                |r| r.get(0),
            )
            .map_err(|e| db_err(&e))?;
        let revision = to_u32(next_rev, "revision")?;
        let next_id: i64 =
            tx.query_row("SELECT COALESCE(MAX(rowid), 0) + 1 FROM specs", [], |r| r.get(0)).map_err(|e| db_err(&e))?;
        let id = format!("spec-{next_id}");

        tx.execute(
            "INSERT INTO specs (id, repo, issue, episode, revision, commit_sha, author_id, body, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![id, repo, issue, episode_i, next_rev, input.commit_sha.trim(), author_id, body, created_i],
        )
        .map_err(|e| db_err(&e))?;
        tx.commit().map_err(|e| db_err(&e))?;

        Ok(SpecRecord {
            id,
            repo: repo.to_owned(),
            issue: issue.to_owned(),
            episode: input.episode,
            revision,
            commit_sha: input.commit_sha.trim().to_owned(),
            author_id: author_id.to_owned(),
            body: body.to_owned(),
            created_at: input.created_at,
        })
    }

    /// Loads a spec revision by its `id`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn get_spec(&self, id: &str) -> Result<Option<SpecRecord>> {
        self.conn
            .query_row(
                "SELECT id, repo, issue, episode, revision, commit_sha, author_id, body, created_at
                 FROM specs WHERE id = ?1",
                params![id],
                decode_spec_row,
            )
            .optional()
            .map_err(|e| db_err(&e))?
            .map(convert_spec)
            .transpose()
    }

    /// Loads the latest spec revision for `(repo, issue)`, optionally scoped to `episode`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn latest_spec(&self, repo: &str, issue: &str, episode: Option<u64>) -> Result<Option<SpecRecord>> {
        let row = match episode {
            Some(ep) => self
                .conn
                .query_row(
                    "SELECT id, repo, issue, episode, revision, commit_sha, author_id, body, created_at
                     FROM specs
                     WHERE repo = ?1 AND issue = ?2 AND episode = ?3
                     ORDER BY revision DESC
                     LIMIT 1",
                    params![repo, issue, to_i64(ep, "episode")?],
                    decode_spec_row,
                )
                .optional()
                .map_err(|e| db_err(&e))?,
            None => self
                .conn
                .query_row(
                    "SELECT id, repo, issue, episode, revision, commit_sha, author_id, body, created_at
                     FROM specs
                     WHERE repo = ?1 AND issue = ?2
                     ORDER BY episode DESC, revision DESC
                     LIMIT 1",
                    params![repo, issue],
                    decode_spec_row,
                )
                .optional()
                .map_err(|e| db_err(&e))?,
        };
        row.map(convert_spec).transpose()
    }

    /// Lists all revisions of `(repo, issue, episode)` in ascending revision order.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn list_spec_revisions(&self, repo: &str, issue: &str, episode: u64) -> Result<Vec<SpecRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, repo, issue, episode, revision, commit_sha, author_id, body, created_at
                 FROM specs
                 WHERE repo = ?1 AND issue = ?2 AND episode = ?3
                 ORDER BY revision ASC",
            )
            .map_err(|e| db_err(&e))?;
        let rows = stmt
            .query_map(params![repo, issue, to_i64(episode, "episode")?], decode_spec_row)
            .map_err(|e| db_err(&e))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(convert_spec(row.map_err(|e| db_err(&e))?)?);
        }
        Ok(out)
    }

    /// Saves a new revision of the spec referenced by `attachment_id` (a `spec_draft`) and submits a
    /// `revise` verdict on that attachment in one flow.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if the attachment is missing or not a `spec_draft`, or
    /// [`Error::Database`] on SQLite failure.
    pub fn revise_spec_attachment(
        &self,
        attachment_id: &egregore_divining_domain::AttachmentId,
        actor_id: &str,
        actor_role: egregore_divining_domain::AuthorRole,
        body: &str,
        note: &str,
        resolved_at: u64,
    ) -> Result<(SpecRecord, egregore_divining_domain::AttachmentVerdict)> {
        let att_row: Option<(String, String)> = self
            .conn
            .query_row(
                "SELECT kind, payload_json FROM attachments WHERE id = ?1",
                params![attachment_id.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| db_err(&e))?;
        let Some((kind_raw, payload_json)) = att_row else {
            return Err(Error::Validation(format!("attachment `{attachment_id}` was not found")));
        };
        let kind = egregore_divining_domain::AttachmentKind::parse(&kind_raw)?;
        let egregore_divining_domain::AttachmentPayload::SpecDraft { repo, issue, episode, commit_sha, .. } =
            egregore_divining_domain::AttachmentPayload::from_json(kind, &payload_json)?
        else {
            return Err(Error::Validation(format!("attachment `{attachment_id}` is not a spec_draft")));
        };

        let saved = self.save_spec(&NewSpec {
            repo,
            issue,
            episode,
            commit_sha,
            author_id: actor_id.to_owned(),
            body: body.to_owned(),
            created_at: resolved_at,
        })?;
        let verdict = self.submit_verdict(&egregore_divining_domain::NewVerdict {
            attachment_id: attachment_id.clone(),
            actor_id: actor_id.to_owned(),
            actor_role,
            verdict: egregore_divining_domain::VerdictKind::Revise,
            choice: None,
            note: note.to_owned(),
            message_id: None,
            resolved_at,
        })?;
        Ok((saved, verdict))
    }
}

type RawSpecRow = (String, String, String, i64, i64, String, String, String, i64);

fn decode_spec_row(r: &Row<'_>) -> rusqlite::Result<RawSpecRow> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?))
}

fn convert_spec(row: RawSpecRow) -> Result<SpecRecord> {
    let (id, repo, issue, episode, revision, commit_sha, author_id, body, created_at) = row;
    Ok(SpecRecord {
        id,
        repo,
        issue,
        episode: to_u64(episode, "episode")?,
        revision: to_u32(revision, "revision")?,
        commit_sha,
        author_id,
        body,
        created_at: to_u64(created_at, "created_at")?,
    })
}
