//! Versioned factory issue spec storage in `egregore.db`.

use egregore_contracts::error::{Error, Result};
use egregore_contracts::{SpecReview, SpecRuling, SpecVerdict};
use egregore_divining_domain::{
    AttachmentId, AttachmentKind, AttachmentPayload, AttachmentVerdict, AuthorRole, NewSpec, NewVerdict, SpecRecord,
    VerdictKind,
};
use rusqlite::{Connection, OptionalExtension as _, Row, params};

use crate::threads::record_verdict;
use crate::{DbResult, DiviningStore, to_i64, to_u32, to_u64, write_transaction};

impl DiviningStore {
    /// Saves a new revision of an issue spec, assigning the next monotonic revision number.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if `repo`, `issue`, `author_id`, or `body` is empty, or the episode's latest revision
    /// waits for the operator on the board, or [`Error::Database`] on SQLite failure.
    pub fn save_spec(&self, input: &NewSpec) -> Result<SpecRecord> {
        let tx = write_transaction(&self.conn)?;
        if let Some(latest) = self.latest_spec(input.repo.trim(), input.issue.trim(), Some(input.episode))?
            && self.spec_review(&latest.id)? == SpecReview::WithOperator
        {
            return Err(Error::Validation(format!(
                "spec `{}` waits for the operator on the board, so no new revision replaces it",
                latest.id
            )));
        }
        let saved = insert_spec(&tx, input)?;
        tx.commit().db()?;
        Ok(saved)
    }

    /// Loads a spec revision by its `id`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on SQLite failure.
    pub fn get_spec(&self, id: &str) -> Result<Option<SpecRecord>> {
        self.conn
            .query_row(&format!("{SPEC_SELECT} WHERE id = ?1"), params![id], decode_spec_row)
            .optional()
            .db()?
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
            Some(ep) => self.conn.query_row(
                &format!(
                    "{SPEC_SELECT} WHERE repo = ?1 AND issue = ?2 AND episode = ?3 ORDER BY revision DESC LIMIT 1"
                ),
                params![repo, issue, to_i64(ep, "episode")?],
                decode_spec_row,
            ),
            None => self.conn.query_row(
                &format!("{SPEC_SELECT} WHERE repo = ?1 AND issue = ?2 ORDER BY episode DESC, revision DESC LIMIT 1"),
                params![repo, issue],
                decode_spec_row,
            ),
        };
        row.optional().db()?.map(convert_spec).transpose()
    }

    /// Returns where the review of spec revision `id` stands.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if there is no such spec, or [`Error::Database`] on SQLite failure.
    pub fn spec_review(&self, id: &str) -> Result<SpecReview> {
        read_review(&self.conn, id)?.ok_or_else(|| Error::Validation(format!("spec `{id}` was not found")))
    }

    /// Records `ruling` on spec revision `id`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if there is no such spec, a denial gives no reason, the revision already has a
    /// ruling, a newer revision replaced it, or it waits for the operator on the board, or [`Error::Database`] on SQLite
    /// failure.
    pub fn rule_on_spec(&self, id: &str, ruling: &SpecRuling) -> Result<()> {
        if ruling.verdict == SpecVerdict::Denied {
            check_reason(&ruling.reason)?;
        }
        let tx = write_transaction(&self.conn)?;
        if self.spec_review(id)? == SpecReview::WithOperator {
            return Err(Error::Validation(format!(
                "spec `{id}` waits for the operator on the board, and only their verdict there settles it"
            )));
        }
        refuse_settled(&tx, id)?;
        settle(&tx, id, ruling)?;
        tx.commit().db()
    }

    /// Saves a new, approved revision of the spec referenced by `attachment_id` (a `spec_draft`) and submits a
    /// `revise` verdict on that attachment.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] if the attachment is missing or not a `spec_draft`, or
    /// [`Error::Database`] on SQLite failure.
    pub fn revise_spec_attachment(
        &self,
        attachment_id: &AttachmentId,
        actor_id: &str,
        actor_role: AuthorRole,
        body: &str,
        note: &str,
        resolved_at: u64,
    ) -> Result<(SpecRecord, AttachmentVerdict)> {
        let tx = write_transaction(&self.conn)?;
        let revision = Revision { attachment_id, actor_id, actor_role, body, note, resolved_at };
        let revised = revise_attachment(&tx, &revision)?;
        tx.commit().db()?;
        Ok(revised)
    }
}

/// Saves `input` as [`DiviningStore::save_spec`] does, in the transaction `conn` holds.
fn insert_spec(conn: &Connection, input: &NewSpec) -> Result<SpecRecord> {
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

    let next_rev: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(revision), 0) + 1 FROM specs WHERE repo = ?1 AND issue = ?2 AND episode = ?3",
            params![repo, issue, episode_i],
            |r| r.get(0),
        )
        .db()?;
    let revision = to_u32(next_rev, "revision")?;
    let next_id: i64 = conn.query_row("SELECT COALESCE(MAX(rowid), 0) + 1 FROM specs", [], |r| r.get(0)).db()?;
    let id = format!("spec-{next_id}");

    conn.execute(
        "INSERT INTO specs (id, repo, issue, episode, revision, commit_sha, author_id, body, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![id, repo, issue, episode_i, next_rev, input.commit_sha.trim(), author_id, body, created_i],
    )
    .db()?;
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

/// A revised spec for a `spec_draft` attachment, and who revised it.
pub(crate) struct Revision<'a> {
    pub(crate) attachment_id: &'a AttachmentId,
    pub(crate) actor_id: &'a str,
    pub(crate) actor_role: AuthorRole,
    pub(crate) body: &'a str,
    pub(crate) note: &'a str,
    pub(crate) resolved_at: u64,
}

/// Writes `revision` as [`DiviningStore::revise_spec_attachment`] does, in the transaction `conn` holds.
pub(crate) fn revise_attachment(conn: &Connection, revision: &Revision<'_>) -> Result<(SpecRecord, AttachmentVerdict)> {
    let &Revision { attachment_id, actor_id, actor_role, body, note, resolved_at } = revision;
    let att_row: Option<(String, String)> = conn
        .query_row("SELECT kind, payload_json FROM attachments WHERE id = ?1", params![attachment_id.as_str()], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()
        .db()?;
    let Some((kind_raw, payload_json)) = att_row else {
        return Err(Error::Validation(format!("attachment `{attachment_id}` was not found")));
    };
    let kind = AttachmentKind::parse(&kind_raw)?;
    let AttachmentPayload::SpecDraft { repo, issue, episode, commit_sha, .. } =
        AttachmentPayload::from_json(kind, &payload_json)?
    else {
        return Err(Error::Validation(format!("attachment `{attachment_id}` is not a spec_draft")));
    };

    let saved = insert_spec(
        conn,
        &NewSpec {
            repo,
            issue,
            episode,
            commit_sha,
            author_id: actor_id.to_owned(),
            body: body.to_owned(),
            created_at: resolved_at,
        },
    )?;
    let verdict = record_verdict(
        conn,
        &NewVerdict {
            attachment_id: attachment_id.clone(),
            actor_id: actor_id.to_owned(),
            actor_role,
            verdict: VerdictKind::Revise,
            choice: None,
            note: note.to_owned(),
            message_id: None,
            resolved_at,
        },
    )?;
    let approval = SpecRuling {
        verdict: SpecVerdict::Approved,
        by: actor_id.to_owned(),
        reason: note.to_owned(),
        at: resolved_at,
    };
    settle(conn, &saved.id, &approval)?;
    Ok((saved, verdict))
}

/// Checks that a new board thread may put spec revision `id` before the operator. An `id` with no stored spec passes.
pub(crate) fn check_postable(conn: &Connection, id: &str) -> Result<()> {
    if read_review(conn, id)? == Some(SpecReview::WithOperator) {
        return Err(Error::Validation(format!("spec `{id}` already waits for the operator on the board")));
    }
    refuse_settled(conn, id)
}

/// Settles the spec revision behind a `spec_draft` attachment with the operator's verdict on it. Anything but an
/// approval denies the revision.
pub(crate) fn settle_from_verdict(conn: &Connection, verdict: &AttachmentVerdict) -> Result<()> {
    let id: Option<String> = conn
        .query_row(
            "SELECT json_extract(payload_json, '$.spec_id') FROM attachments WHERE id = ?1 AND kind = 'spec_draft'",
            params![verdict.attachment_id.as_str()],
            |row| row.get(0),
        )
        .optional()
        .db()?;
    let Some(id) = id else { return Ok(()) };
    if verdict.verdict == VerdictKind::Refuse {
        check_reason(&verdict.note)?;
    }
    let approved = verdict.verdict == VerdictKind::Approve;
    let ruling = SpecRuling {
        verdict: if approved { SpecVerdict::Approved } else { SpecVerdict::Denied },
        by: verdict.actor_id.clone(),
        reason: verdict.note.clone(),
        at: verdict.resolved_at,
    };
    settle(conn, &id, &ruling)
}

/// Checks that a denial tells the spec agent what to change.
fn check_reason(reason: &str) -> Result<()> {
    if reason.trim().is_empty() {
        return Err(Error::Validation("a denied spec needs a reason".to_owned()));
    }
    Ok(())
}

fn settle(conn: &Connection, id: &str, ruling: &SpecRuling) -> Result<()> {
    conn.execute(
        "UPDATE specs SET verdict = ?2, verdict_by = ?3, verdict_reason = ?4, verdict_at = ?5 WHERE id = ?1",
        params![id, ruling.verdict.as_str(), ruling.by, ruling.reason.trim(), to_i64(ruling.at, "verdict_at")?],
    )
    .db()?;
    Ok(())
}

/// Refuses spec revision `id` when it already has a ruling or a newer revision replaced it.
fn refuse_settled(conn: &Connection, id: &str) -> Result<()> {
    if let Some(SpecReview::Ruled(ruling)) = read_review(conn, id)? {
        let verdict = ruling.verdict.as_str();
        return Err(Error::Validation(format!("{} already {verdict} spec `{id}`", ruling.by)));
    }
    let newer: Option<String> = conn
        .query_row(
            "SELECT newer.id FROM specs s JOIN specs newer ON newer.repo = s.repo AND newer.issue = s.issue
                 AND (newer.episode, newer.revision) > (s.episode, s.revision)
             WHERE s.id = ?1 ORDER BY newer.episode DESC, newer.revision DESC LIMIT 1",
            params![id],
            |row| row.get(0),
        )
        .optional()
        .db()?;
    match newer {
        Some(newer) => Err(Error::Validation(format!("spec `{newer}` replaced spec `{id}`"))),
        None => Ok(()),
    }
}

/// Returns where the review of spec revision `id` stands, or `None` when no such spec is stored.
fn read_review(conn: &Connection, id: &str) -> Result<Option<SpecReview>> {
    let row: Option<(Option<RawRuling>, bool)> = conn
        .query_row(
            "SELECT verdict, verdict_by, verdict_reason, verdict_at, EXISTS (
                 SELECT 1 FROM attachments a
                 JOIN threads t ON t.id = a.thread_id
                 LEFT JOIN attachment_verdicts v ON v.attachment_id = a.id
                 WHERE a.kind = 'spec_draft' AND json_extract(a.payload_json, '$.spec_id') = specs.id
                     AND v.attachment_id IS NULL AND t.status = 'open')
             FROM specs WHERE id = ?1",
            params![id],
            |row| Ok((read_ruling(row)?, row.get(4)?)),
        )
        .optional()
        .db()?;
    row.map(|(ruling, on_board)| match ruling {
        Some((verdict, by, reason, at)) => Ok(SpecReview::Ruled(SpecRuling {
            verdict: SpecVerdict::parse(&verdict)?,
            by,
            reason,
            at: to_u64(at, "verdict_at")?,
        })),
        None if on_board => Ok(SpecReview::WithOperator),
        None => Ok(SpecReview::WithAeon),
    })
    .transpose()
}

type RawRuling = (String, String, String, i64);

fn read_ruling(row: &Row<'_>) -> rusqlite::Result<Option<RawRuling>> {
    let verdict: Option<String> = row.get(0)?;
    verdict.map(|verdict| Ok((verdict, row.get(1)?, row.get(2)?, row.get(3)?))).transpose()
}

const SPEC_SELECT: &str =
    "SELECT id, repo, issue, episode, revision, commit_sha, author_id, body, created_at FROM specs";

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
