//! One-shot, idempotent migrator from legacy `egregore.db` tables into `divining.db`.

use std::path::Path;

use egregore_contracts::error::{Error, Result};
use egregore_contracts::ids::{BoardId, MessageId, ThreadId};
use egregore_contracts::operator_name;
use egregore_divining_domain::{
    AttachmentId, AttachmentPayload, AuthorRole, ExternalLink, NewAttachment, NewReply, NewThread, NewVerdict,
    RequestedFile, Urgency, VerdictKind,
};
use rusqlite::{Connection, OpenFlags, params};

use crate::{DiviningStore, db_err, to_u64};

/// Summary counts produced by migrating legacy decision and spec review tables.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MigrationReport {
    pub decisions_migrated: u64,
    pub decisions_skipped: u64,
    pub notifications_migrated: u64,
    pub cursors_migrated: u64,
    pub spec_reviews_migrated: u64,
    pub spec_reviews_skipped: u64,
}

/// Opens `legacy_db_path` read-only and migrates `decisions`, `decision_notifications`,
/// `notification_cursors`, and `spec_reviews` into `target`.
///
/// # Errors
///
/// Returns [`Error::Database`] on SQLite read/write errors or [`Error::Validation`] if legacy
/// JSON payloads or identifiers cannot be decoded.
pub fn migrate_from_legacy_ledger(legacy_db_path: &Path, target: &DiviningStore) -> Result<MigrationReport> {
    let conn = Connection::open_with_flags(legacy_db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| db_err(&e))?;
    migrate_from_connection(&conn, target)
}

/// Migrates legacy tables from an already-open SQLite `Connection` into `target`.
///
/// # Errors
///
/// Returns [`Error::Database`] on SQLite errors or [`Error::Validation`] if legacy rows are malformed.
pub fn migrate_from_connection(legacy: &Connection, target: &DiviningStore) -> Result<MigrationReport> {
    let mut report = MigrationReport::default();
    if table_exists(legacy, "decisions")? {
        migrate_decisions(legacy, target, &mut report)?;
    }
    if table_exists(legacy, "decision_notifications")? {
        migrate_notifications(legacy, target, &mut report)?;
    }
    if table_exists(legacy, "notification_cursors")? {
        migrate_cursors(legacy, target, &mut report)?;
    }
    if table_exists(legacy, "spec_reviews")? {
        migrate_spec_reviews(legacy, target, &mut report)?;
    }
    Ok(report)
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool> {
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1", params![name], |r| r.get(0))
        .map_err(|e| db_err(&e))?;
    Ok(count > 0)
}

fn table_has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})")).map_err(|e| db_err(&e))?;
    let names = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(|e| db_err(&e))?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| db_err(&e))?;
    Ok(names.iter().any(|n| n == column))
}

fn sanitize_segment(raw: &str) -> String {
    raw.chars().map(|ch| if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') { ch } else { '-' }).collect()
}

fn migrate_decisions(legacy: &Connection, target: &DiviningStore, report: &mut MigrationReport) -> Result<()> {
    let has_why = table_has_column(legacy, "decisions", "why")?;
    let has_files = table_has_column(legacy, "decisions", "files_json")?;
    let why_col = if has_why { "why" } else { "''" };
    let files_col = if has_files { "files_json" } else { "'[]'" };
    let sql = format!(
        "SELECT id, repo, issue, terminal, question, {why_col}, options_json, recommendation, context, {files_col},
                asked_at, answer, answered_at
         FROM decisions ORDER BY id ASC"
    );
    let mut stmt = legacy.prepare(&sql).map_err(|e| db_err(&e))?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, String>(9)?,
                r.get::<_, i64>(10)?,
                r.get::<_, Option<String>>(11)?,
                r.get::<_, Option<i64>>(12)?,
            ))
        })
        .map_err(|e| db_err(&e))?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| db_err(&e))?;

    for (
        id,
        repo,
        issue,
        terminal,
        question,
        why,
        options_json,
        recommendation,
        context,
        files_json,
        asked_at,
        answer,
        answered_at,
    ) in rows
    {
        let thread_id = ThreadId::parse(&format!("legacy-decision-{id}"))?;
        if target.thread_exists(&thread_id)? {
            report.decisions_skipped = report.decisions_skipped.saturating_add(1);
            continue;
        }
        let board_id = BoardId::parse(&sanitize_segment(&repo))?;
        let created_at = to_u64(asked_at, "asked_at")?;
        let files: Vec<RequestedFile> = serde_json::from_str(&files_json)
            .map_err(|err| Error::Database(format!("invalid legacy files_json on decision {id}: {err}")))?;
        let options: Vec<String> = serde_json::from_str(&options_json)
            .map_err(|err| Error::Database(format!("invalid legacy options_json on decision {id}: {err}")))?;

        let att_id = AttachmentId::parse(&format!("legacy-decision-{id}-att"))?;
        let payload = if !files.is_empty() {
            AttachmentPayload::FileRequest { files }
        } else if options.len() >= 2 {
            AttachmentPayload::Poll { question: question.clone(), why_now: why, options, recommendation }
        } else {
            AttachmentPayload::Note { text: question.clone(), context: context.clone() }
        };

        let title = if question.trim().is_empty() { format!("Decision #{id}") } else { question.trim().to_owned() };
        let author_role = if terminal == "aeon" { AuthorRole::Aeon } else { AuthorRole::Servitor };
        target.ensure_board(board_id.as_str(), &repo, &format!("Migrated board for {repo}"), created_at)?;
        target.post_thread(&NewThread {
            tags: Vec::new(),
            id: Some(thread_id.clone()),
            board_id,
            author_id: if terminal.trim().is_empty() { "legacy".to_owned() } else { terminal },
            author_role,
            title,
            body: context,
            urgency: Urgency::Normal,
            parent_ref: Some(format!("{repo}#{issue}")),
            attachments: vec![NewAttachment { id: Some(att_id.clone()), payload: payload.clone() }],
            created_at,
        })?;

        if let Some(answer_text) = answer {
            let resolved_at = to_u64(answered_at.unwrap_or(asked_at), "answered_at")?;
            let msg_id = MessageId::parse(&format!("legacy-decision-{id}-answer"))?;
            let (msg, _seq) = target.add_reply(&NewReply {
                id: Some(msg_id),
                thread_id,
                parent_message_id: None,
                author_id: operator_name(),
                author_role: AuthorRole::Operator,
                body: if answer_text.trim().is_empty() { "(empty)".to_owned() } else { answer_text.clone() },
                created_at: resolved_at,
            })?;
            let (verdict, choice) = verdict_from_legacy_answer(&payload, &answer_text);
            target.submit_verdict(&NewVerdict {
                attachment_id: att_id,
                actor_id: operator_name(),
                actor_role: AuthorRole::Operator,
                verdict,
                choice,
                note: answer_text,
                message_id: Some(msg.id),
                resolved_at,
            })?;
        }
        report.decisions_migrated = report.decisions_migrated.saturating_add(1);
    }
    Ok(())
}

fn verdict_from_legacy_answer(payload: &AttachmentPayload, answer: &str) -> (VerdictKind, Option<String>) {
    let trimmed = answer.trim();
    match payload {
        AttachmentPayload::FileRequest { .. } => {
            let lower = trimmed.to_lowercase();
            if lower.starts_with("refuse") { (VerdictKind::Refuse, None) } else { (VerdictKind::Approve, None) }
        }
        AttachmentPayload::Poll { .. } => {
            if trimmed.is_empty() {
                (VerdictKind::Ack, None)
            } else {
                (VerdictKind::Choice, Some(trimmed.to_owned()))
            }
        }
        AttachmentPayload::SpecDraft { .. } => {
            let lower = trimmed.to_lowercase();
            if lower.starts_with("revise") { (VerdictKind::Revise, None) } else { (VerdictKind::Approve, None) }
        }
        AttachmentPayload::Note { .. } => (VerdictKind::Ack, None),
    }
}

fn migrate_notifications(legacy: &Connection, target: &DiviningStore, report: &mut MigrationReport) -> Result<()> {
    let mut stmt = legacy
        .prepare("SELECT decision_id, channel, external_channel_id, external_message_id FROM decision_notifications")
        .map_err(|e| db_err(&e))?;
    let rows = stmt
        .query_map([], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?))
        })
        .map_err(|e| db_err(&e))?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| db_err(&e))?;

    for (decision_id, channel, external_channel_id, external_message_id) in rows {
        let thread_id = ThreadId::parse(&format!("legacy-decision-{decision_id}"))?;
        if !target.thread_exists(&thread_id)? {
            continue;
        }
        target.record_external_link(&ExternalLink {
            thread_id,
            message_id: None,
            bridge: channel,
            external_channel_id,
            external_message_id,
        })?;
        report.notifications_migrated = report.notifications_migrated.saturating_add(1);
    }
    Ok(())
}

fn migrate_cursors(legacy: &Connection, target: &DiviningStore, report: &mut MigrationReport) -> Result<()> {
    let mut stmt = legacy
        .prepare("SELECT channel, external_channel_id, cursor FROM notification_cursors")
        .map_err(|e| db_err(&e))?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
        .map_err(|e| db_err(&e))?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| db_err(&e))?;

    for (channel, external_channel_id, cursor) in rows {
        target.set_bridge_cursor(&channel, &external_channel_id, &cursor)?;
        report.cursors_migrated = report.cursors_migrated.saturating_add(1);
    }
    Ok(())
}

fn migrate_spec_reviews(legacy: &Connection, target: &DiviningStore, report: &mut MigrationReport) -> Result<()> {
    let mut stmt = legacy
        .prepare("SELECT repo, issue, episode, outcome, reviewed_at FROM spec_reviews ORDER BY reviewed_at ASC")
        .map_err(|e| db_err(&e))?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })
        .map_err(|e| db_err(&e))?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| db_err(&e))?;

    for (repo, issue, episode, outcome, reviewed_at) in rows {
        let slug = format!("legacy-spec-{}-{}-{}", sanitize_segment(&repo), sanitize_segment(&issue), episode);
        let thread_id = ThreadId::parse(&slug)?;
        if target.thread_exists(&thread_id)? {
            report.spec_reviews_skipped = report.spec_reviews_skipped.saturating_add(1);
            continue;
        }
        let board_id = BoardId::parse(&sanitize_segment(&repo))?;
        let ts = to_u64(reviewed_at, "reviewed_at")?;
        let ep = to_u64(episode, "episode")?;
        let att_id = AttachmentId::parse(&format!("{slug}-att"))?;
        target.ensure_board(board_id.as_str(), &repo, &format!("Migrated board for {repo}"), ts)?;
        target.post_thread(&NewThread {
            tags: Vec::new(),
            id: Some(thread_id),
            board_id,
            author_id: "factory".to_owned(),
            author_role: AuthorRole::Factory,
            title: format!("Spec review: {repo} {issue} (episode {ep})"),
            body: format!("Migrated legacy spec review outcome: {outcome}"),
            urgency: Urgency::Normal,
            parent_ref: Some(format!("{repo}#{issue}")),
            attachments: vec![NewAttachment {
                id: Some(att_id.clone()),
                payload: AttachmentPayload::SpecDraft {
                    repo: repo.clone(),
                    issue: issue.clone(),
                    episode: ep,
                    spec_id: String::new(),
                    revision: 0,
                    spec_path: format!("migrated/{issue}/episode-{ep}.md"),
                    commit_sha: String::new(),
                },
            }],
            created_at: ts,
        })?;
        let verdict = if outcome.eq_ignore_ascii_case("revised") { VerdictKind::Revise } else { VerdictKind::Approve };
        target.submit_verdict(&NewVerdict {
            attachment_id: att_id,
            actor_id: operator_name(),
            actor_role: AuthorRole::Operator,
            verdict,
            choice: None,
            note: outcome,
            message_id: None,
            resolved_at: ts,
        })?;
        report.spec_reviews_migrated = report.spec_reviews_migrated.saturating_add(1);
    }
    Ok(())
}
