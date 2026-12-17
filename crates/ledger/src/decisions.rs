use rusqlite::{OptionalExtension as _, params};

use egregore_domain::config::{ForgeKind, TrackerKind};
use egregore_domain::error::{Error, Result};
use egregore_domain::ports::{
    DecisionAnswer, DecisionFilter, DecisionLinks, DecisionNotificationRecord, DecisionRecord, DeliveryStatus, IssueId,
    NewDecision, RepoId, RequestedFile,
};

use super::{SqliteLedger, epoch_to_sql, sql_to_epoch};

impl SqliteLedger {
    pub(crate) fn do_record_decision(&self, decision: &NewDecision) -> Result<u64> {
        let tracker_kind = issue_tracker_kind(&decision.issue);
        let options_json = serde_json::to_string(&decision.options)
            .map_err(|err| Error::Database(format!("failed to encode decision options: {err}")))?;
        let files_json = serde_json::to_string(&decision.files)
            .map_err(|err| Error::Database(format!("failed to encode requested files: {err}")))?;
        let asked_at = epoch_to_sql(decision.asked_at_epoch_secs)?;
        let links = &decision.links;
        self.conn
            .execute(
                "INSERT INTO decisions
                 (repo, tracker_kind, issue, terminal, question, why, options_json, recommendation, context,
                  files_json, forge, repo_web_url, issue_url, issue_title, asked_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
                params![
                    decision.repo.to_string(),
                    tracker_kind.as_str(),
                    decision.issue.to_string(),
                    decision.terminal,
                    decision.question,
                    decision.why,
                    options_json,
                    decision.recommendation,
                    decision.context,
                    files_json,
                    links.forge.map(ForgeKind::as_str),
                    links.repo_web_url,
                    links.issue_url,
                    links.issue_title,
                    asked_at,
                ],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        u64::try_from(self.conn.last_insert_rowid())
            .map_err(|err| Error::Database(format!("invalid decision rowid: {err}")))
    }

    pub(crate) fn do_get_decision(&self, id: u64) -> Result<Option<DecisionRecord>> {
        let row = self
            .conn
            .query_row(
                &format!("SELECT {DECISION_COLUMNS} FROM decisions WHERE id = ?1"),
                params![decision_id_param(id)?],
                RawDecisionRow::read,
            )
            .optional()
            .map_err(|err| Error::Database(err.to_string()))?;
        row.map(decode_decision_row).transpose()
    }

    pub(crate) fn do_list_decisions(&self, filter: DecisionFilter) -> Result<Vec<DecisionRecord>> {
        let filter_clause = match filter {
            DecisionFilter::PendingOnly => "WHERE answer IS NULL",
            DecisionFilter::All => "",
        };
        let sql = format!("SELECT {DECISION_COLUMNS} FROM decisions {filter_clause} ORDER BY asked_at ASC, id ASC");
        let mut stmt = self.conn.prepare(&sql).map_err(|err| Error::Database(err.to_string()))?;
        let rows = stmt.query_map([], RawDecisionRow::read).map_err(|err| Error::Database(err.to_string()))?;
        let mut decisions = Vec::new();
        for row in rows {
            let raw = row.map_err(|err| Error::Database(err.to_string()))?;
            decisions.push(decode_decision_row(raw)?);
        }
        Ok(decisions)
    }

    pub(crate) fn do_pending_decisions_count(&self, repo: &RepoId, issue: &IssueId) -> Result<u64> {
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM decisions WHERE repo = ?1 AND tracker_kind = ?2 AND issue = ?3 AND answer IS NULL",
                params![repo.to_string(), issue_tracker_kind(issue).as_str(), issue.to_string()],
                |r| r.get(0),
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        u64::try_from(count.max(0)).map_err(|err| Error::Database(format!("negative count: {err}")))
    }

    pub(crate) fn do_record_decision_answer(
        &self,
        id: u64,
        answer: &str,
        answered_at_epoch_secs: u64,
        delivery: DeliveryStatus,
    ) -> Result<()> {
        let changed = self
            .conn
            .execute(
                "UPDATE decisions
                 SET answer = ?1, answered_at = ?2, delivery = ?3
                 WHERE id = ?4 AND answer IS NULL",
                params![answer, epoch_to_sql(answered_at_epoch_secs)?, delivery.as_str(), decision_id_param(id)?],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        if changed != 1 {
            return Err(Error::Database(format!("decision {id} could not be updated as pending")));
        }
        Ok(())
    }

    pub(crate) fn do_set_decision_delivery(&self, id: u64, delivery: DeliveryStatus) -> Result<()> {
        let changed = self
            .conn
            .execute(
                "UPDATE decisions SET delivery = ?1 WHERE id = ?2 AND answer IS NOT NULL",
                params![delivery.as_str(), decision_id_param(id)?],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        if changed != 1 {
            return Err(Error::Database(format!("decision {id} could not update delivery status")));
        }
        Ok(())
    }

    pub(crate) fn do_record_decision_notification(&self, record: &DecisionNotificationRecord) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO decision_notifications (decision_id, channel, external_channel_id, external_message_id)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(decision_id, channel) DO UPDATE SET
                     external_channel_id = excluded.external_channel_id,
                     external_message_id = excluded.external_message_id",
                params![
                    decision_id_param(record.decision_id)?,
                    record.channel,
                    record.external_channel_id,
                    record.external_message_id,
                ],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    pub(crate) fn do_list_decision_notifications(&self, channel: &str) -> Result<Vec<DecisionNotificationRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT decision_id, channel, external_channel_id, external_message_id
                 FROM decision_notifications
                 WHERE channel = ?1
                 ORDER BY decision_id ASC",
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        let mut rows = stmt.query([channel]).map_err(|err| Error::Database(err.to_string()))?;
        let mut records = Vec::new();
        while let Some(r) = rows.next().map_err(|err| Error::Database(err.to_string()))? {
            let raw_id: i64 = r.get(0).map_err(|err| Error::Database(err.to_string()))?;
            let decision_id =
                u64::try_from(raw_id).map_err(|err| Error::Database(format!("invalid decision ID: {err}")))?;
            records.push(DecisionNotificationRecord {
                decision_id,
                channel: r.get(1).map_err(|err| Error::Database(err.to_string()))?,
                external_channel_id: r.get(2).map_err(|err| Error::Database(err.to_string()))?,
                external_message_id: r.get(3).map_err(|err| Error::Database(err.to_string()))?,
            });
        }
        Ok(records)
    }

    pub(crate) fn do_notification_cursor(&self, channel: &str, external_channel_id: &str) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT cursor FROM notification_cursors WHERE channel = ?1 AND external_channel_id = ?2",
                params![channel, external_channel_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|err| Error::Database(err.to_string()))
    }

    pub(crate) fn do_set_notification_cursor(
        &self,
        channel: &str,
        external_channel_id: &str,
        cursor: &str,
    ) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO notification_cursors (channel, external_channel_id, cursor)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(channel, external_channel_id) DO UPDATE SET cursor = excluded.cursor",
                params![channel, external_channel_id, cursor],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }
}

/// Columns [`RawDecisionRow::read`] reads, in its order.
const DECISION_COLUMNS: &str = "id, repo, tracker_kind, issue, terminal, question, why, options_json, recommendation, \
                                context, files_json, forge, repo_web_url, issue_url, issue_title, asked_at, answer, \
                                answered_at, delivery";

struct RawDecisionRow {
    id: i64,
    repo: String,
    tracker_kind: String,
    issue: String,
    terminal: String,
    question: String,
    why: String,
    options_json: String,
    recommendation: String,
    context: String,
    files_json: String,
    forge: Option<String>,
    repo_web_url: Option<String>,
    issue_url: Option<String>,
    issue_title: Option<String>,
    asked_at: i64,
    answer: Option<String>,
    answered_at: Option<i64>,
    delivery: Option<String>,
}

impl RawDecisionRow {
    fn read(r: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: r.get(0)?,
            repo: r.get(1)?,
            tracker_kind: r.get(2)?,
            issue: r.get(3)?,
            terminal: r.get(4)?,
            question: r.get(5)?,
            why: r.get(6)?,
            options_json: r.get(7)?,
            recommendation: r.get(8)?,
            context: r.get(9)?,
            files_json: r.get(10)?,
            forge: r.get(11)?,
            repo_web_url: r.get(12)?,
            issue_url: r.get(13)?,
            issue_title: r.get(14)?,
            asked_at: r.get(15)?,
            answer: r.get(16)?,
            answered_at: r.get(17)?,
            delivery: r.get(18)?,
        })
    }
}

pub(crate) fn issue_tracker_kind(issue: &IssueId) -> TrackerKind {
    match issue {
        IssueId::GitHub(_) => TrackerKind::GitHub,
        IssueId::GitLab(_) => TrackerKind::GitLab,
        IssueId::Forgejo(_) => TrackerKind::Forgejo,
        IssueId::Linear(_) => TrackerKind::Linear,
    }
}

fn decision_id_param(id: u64) -> Result<i64> {
    i64::try_from(id).map_err(|err| Error::Validation(format!("decision ID out of range: {err}")))
}

fn decode_decision_row(raw: RawDecisionRow) -> Result<DecisionRecord> {
    let id = u64::try_from(raw.id).map_err(|err| Error::Database(format!("invalid decision ID: {err}")))?;
    let repo = RepoId::parse(&raw.repo)?;
    let kind = TrackerKind::parse(&raw.tracker_kind)
        .ok_or_else(|| Error::Database(format!("unknown tracker kind `{}` in decision {id}", raw.tracker_kind)))?;
    let issue = IssueId::parse_for_tracker(&raw.issue, kind)?;
    let options: Vec<String> = serde_json::from_str(&raw.options_json)
        .map_err(|err| Error::Database(format!("invalid options JSON in decision {id}: {err}")))?;
    let files: Vec<RequestedFile> = serde_json::from_str(&raw.files_json)
        .map_err(|err| Error::Database(format!("invalid files JSON in decision {id}: {err}")))?;
    let forge = raw
        .forge
        .as_deref()
        .map(|kind| {
            ForgeKind::parse(kind).ok_or_else(|| Error::Database(format!("unknown forge `{kind}` in decision {id}")))
        })
        .transpose()?;
    let asked_at_epoch_secs = sql_to_epoch(raw.asked_at)?;
    let answer = match (raw.answer, raw.answered_at, raw.delivery) {
        (None, None, None) => None,
        (Some(text), Some(answered_at), Some(delivery_raw)) => {
            let delivery = DeliveryStatus::parse(&delivery_raw)
                .ok_or_else(|| Error::Database(format!("unknown delivery status `{delivery_raw}` in decision {id}")))?;
            Some(DecisionAnswer { text, answered_at_epoch_secs: sql_to_epoch(answered_at)?, delivery })
        }
        _ => {
            return Err(Error::Database(format!("partially populated answer columns in decision {id}")));
        }
    };
    Ok(DecisionRecord {
        id,
        repo,
        issue,
        terminal: raw.terminal,
        question: raw.question,
        why: raw.why,
        options,
        recommendation: raw.recommendation,
        context: raw.context,
        files,
        links: DecisionLinks {
            forge,
            repo_web_url: raw.repo_web_url,
            issue_url: raw.issue_url,
            issue_title: raw.issue_title,
        },
        asked_at_epoch_secs,
        answer,
    })
}
