use rusqlite::{OptionalExtension as _, params};

use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{DigestSnapshot, LedgerStore, SnagInput, SnagKind, SnagRecord};

use super::SqliteLedger;

impl SqliteLedger {
    pub(crate) fn do_upsert_snag(&self, fingerprint: &str, input: &SnagInput) -> Result<SnagRecord> {
        let row = self
            .conn
            .query_row(
                "INSERT INTO snags (fingerprint, kind, repo, model, summary, hypothesis)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(fingerprint) DO UPDATE SET
                     occurrences = snags.occurrences + 1,
                     model = excluded.model,
                     hypothesis = COALESCE(excluded.hypothesis, snags.hypothesis),
                     updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                 RETURNING fingerprint, kind, repo, model, summary, hypothesis, occurrences, github_issue_number, updated_at",
                params![fingerprint, input.kind.as_str(), input.repo, input.model, input.summary, input.hypothesis],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, i64>(6)?,
                        r.get::<_, Option<i64>>(7)?,
                        r.get::<_, String>(8)?,
                    ))
                },
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(SnagRecord {
            fingerprint: row.0,
            kind: parse_snag_kind(&row.1),
            repo: row.2,
            model: row.3,
            summary: row.4,
            hypothesis: row.5,
            occurrences: u64::try_from(row.6.max(0)).unwrap_or(1),
            github_issue_number: row.7.and_then(|n| u64::try_from(n).ok()),
            updated_at: row.8,
        })
    }

    pub(crate) fn do_link_snag_issue(&self, fingerprint: &str, issue_number: u64) -> Result<()> {
        let num = i64::try_from(issue_number)
            .map_err(|err| Error::Validation(format!("issue number out of range: {err}")))?;
        self.conn
            .execute(
                "UPDATE snags SET github_issue_number = ?1, updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') WHERE fingerprint = ?2",
                params![num, fingerprint],
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    pub(crate) fn do_list_recent_snags(&self, limit: usize) -> Result<Vec<SnagRecord>> {
        let limit_i = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self
            .conn
            .prepare(
                "SELECT fingerprint, kind, repo, model, summary, hypothesis, occurrences, github_issue_number, updated_at
                 FROM snags
                 ORDER BY updated_at DESC, id DESC
                 LIMIT ?1",
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        let mut rows = stmt.query([limit_i]).map_err(|err| Error::Database(err.to_string()))?;
        let mut out = Vec::new();
        while let Some(r) = rows.next().map_err(|err| Error::Database(err.to_string()))? {
            let kind_str: String = r.get(1).map_err(|err| Error::Database(err.to_string()))?;
            let occ: i64 = r.get(6).map_err(|err| Error::Database(err.to_string()))?;
            let issue_num: Option<i64> = r.get(7).map_err(|err| Error::Database(err.to_string()))?;
            out.push(SnagRecord {
                fingerprint: r.get(0).map_err(|err| Error::Database(err.to_string()))?,
                kind: parse_snag_kind(&kind_str),
                repo: r.get(2).map_err(|err| Error::Database(err.to_string()))?,
                model: r.get(3).map_err(|err| Error::Database(err.to_string()))?,
                summary: r.get(4).map_err(|err| Error::Database(err.to_string()))?,
                hypothesis: r.get(5).map_err(|err| Error::Database(err.to_string()))?,
                occurrences: u64::try_from(occ.max(0)).unwrap_or(1),
                github_issue_number: issue_num.and_then(|n| u64::try_from(n).ok()),
                updated_at: r.get(8).map_err(|err| Error::Database(err.to_string()))?,
            });
        }
        Ok(out)
    }

    pub(crate) fn do_last_digest_cursor(&self) -> Result<Option<String>> {
        self.conn
            .query_row("SELECT cursor_at FROM digests ORDER BY id DESC LIMIT 1", [], |r| r.get(0))
            .optional()
            .map_err(|err| Error::Database(err.to_string()))
    }

    pub(crate) fn do_record_digest_sent(&self, sent_at: &str, cursor_at: &str) -> Result<()> {
        self.conn
            .execute("INSERT INTO digests (sent_at, cursor_at) VALUES (?1, ?2)", params![sent_at, cursor_at])
            .map_err(|err| Error::Database(err.to_string()))?;
        Ok(())
    }

    pub(crate) fn do_digest_snapshot(&self, since_iso: Option<&str>) -> Result<DigestSnapshot> {
        let cutoff = since_iso.unwrap_or("1970-01-01T00:00:00Z");
        let runs_started: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM runs WHERE started_at >= ?1", [cutoff], |r| r.get(0))
            .map_err(|err| Error::Database(err.to_string()))?;
        let issue_triages: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM triage_verdicts WHERE kind = 'issue' AND created_at >= ?1",
                [cutoff],
                |r| r.get(0),
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        let review_triages: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM triage_verdicts WHERE kind = 'review' AND created_at >= ?1",
                [cutoff],
                |r| r.get(0),
            )
            .map_err(|err| Error::Database(err.to_string()))?;
        let ci_repairs: i64 = self
            .conn
            .query_row("SELECT COALESCE(SUM(repair_attempts), 0) FROM ci_failures", [], |r| r.get(0))
            .map_err(|err| Error::Database(err.to_string()))?;
        let override_stats = self.classifier_override_stats()?;
        let recent_snags = self.list_recent_snags(10)?;

        Ok(DigestSnapshot {
            since: since_iso.map(str::to_owned),
            runs_started: u64::try_from(runs_started.max(0)).unwrap_or(0),
            issue_triages: u64::try_from(issue_triages.max(0)).unwrap_or(0),
            review_triages: u64::try_from(review_triages.max(0)).unwrap_or(0),
            ci_repairs: u64::try_from(ci_repairs.max(0)).unwrap_or(0),
            override_stats,
            recent_snags,
        })
    }
}

fn parse_snag_kind(raw: &str) -> SnagKind {
    if raw.eq_ignore_ascii_case("improvement") { SnagKind::Improvement } else { SnagKind::Repair }
}
