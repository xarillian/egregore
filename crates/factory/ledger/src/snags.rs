use rusqlite::{OptionalExtension as _, Params, Row, params};

use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{DigestSnapshot, LedgerStore, SnagInput, SnagKind, SnagRecord};

use super::{DbResult as _, SqliteLedger};

impl SqliteLedger {
    pub(crate) fn do_upsert_snag(&self, fingerprint: &str, input: &SnagInput) -> Result<SnagRecord> {
        self.conn
            .query_row(
                "INSERT INTO snags (fingerprint, kind, repo, model, summary, hypothesis, reporter)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(fingerprint) DO UPDATE SET
                     occurrences = snags.occurrences + 1,
                     model = excluded.model,
                     hypothesis = COALESCE(excluded.hypothesis, snags.hypothesis),
                     reporter = COALESCE(excluded.reporter, snags.reporter),
                     updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now')
                 RETURNING fingerprint, kind, repo, model, summary, hypothesis, occurrences, github_issue_number, updated_at, reporter",
                params![fingerprint, input.kind.as_str(), input.repo, input.model, input.summary, input.hypothesis, input.reporter],
                snag_from_row,
            )
            .db()
    }

    pub(crate) fn do_link_snag_issue(&self, fingerprint: &str, issue_number: u64) -> Result<()> {
        let num = i64::try_from(issue_number)
            .map_err(|err| Error::Validation(format!("issue number out of range: {err}")))?;
        self.conn
            .execute(
                "UPDATE snags SET github_issue_number = ?1, updated_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now') WHERE fingerprint = ?2",
                params![num, fingerprint],
            )
            .db()?;
        Ok(())
    }

    pub(crate) fn do_list_recent_snags(&self, limit: usize) -> Result<Vec<SnagRecord>> {
        let limit_i = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self
            .conn
            .prepare(
                "SELECT fingerprint, kind, repo, model, summary, hypothesis, occurrences, github_issue_number, updated_at, reporter
                 FROM snags
                 ORDER BY updated_at DESC, id DESC
                 LIMIT ?1",
            )
            .db()?;
        let rows = stmt.query_map([limit_i], snag_from_row).db()?;
        rows.collect::<rusqlite::Result<_>>().db()
    }

    pub(crate) fn do_last_digest_cursor(&self) -> Result<Option<String>> {
        self.conn.query_row("SELECT cursor_at FROM digests ORDER BY id DESC LIMIT 1", [], |r| r.get(0)).optional().db()
    }

    pub(crate) fn do_record_digest_sent(&self, sent_at: &str, cursor_at: &str) -> Result<()> {
        self.conn
            .execute("INSERT INTO digests (sent_at, cursor_at) VALUES (?1, ?2)", params![sent_at, cursor_at])
            .db()?;
        Ok(())
    }

    pub(crate) fn do_digest_snapshot(&self, since_iso: Option<&str>) -> Result<DigestSnapshot> {
        let cutoff = since_iso.unwrap_or("1970-01-01T00:00:00Z");
        let runs_started = self.count("SELECT COUNT(*) FROM runs WHERE started_at >= ?1", [cutoff])?;
        let issue_triages =
            self.count("SELECT COUNT(*) FROM triage_verdicts WHERE kind = 'issue' AND created_at >= ?1", [cutoff])?;
        let review_triages =
            self.count("SELECT COUNT(*) FROM triage_verdicts WHERE kind = 'review' AND created_at >= ?1", [cutoff])?;
        let ci_repairs = self.count("SELECT COALESCE(SUM(repair_attempts), 0) FROM ci_failures", [])?;
        let override_stats = self.classifier_override_stats()?;
        let recent_snags = self.list_recent_snags(10)?;

        Ok(DigestSnapshot {
            since: since_iso.map(str::to_owned),
            runs_started,
            issue_triages,
            review_triages,
            ci_repairs,
            override_stats,
            recent_snags,
        })
    }

    /// Runs a query that selects one count, reading a negative count as zero.
    fn count(&self, sql: &str, params: impl Params) -> Result<u64> {
        let count: i64 = self.conn.query_row(sql, params, |r| r.get(0)).db()?;
        Ok(u64::try_from(count).unwrap_or(0))
    }
}

/// Reads a snag selected as `fingerprint, kind, repo, model, summary, hypothesis, occurrences, github_issue_number,
/// updated_at, reporter`.
fn snag_from_row(row: &Row<'_>) -> rusqlite::Result<SnagRecord> {
    let kind: String = row.get(1)?;
    let occurrences: i64 = row.get(6)?;
    let issue_number: Option<i64> = row.get(7)?;
    Ok(SnagRecord {
        fingerprint: row.get(0)?,
        kind: parse_snag_kind(&kind),
        repo: row.get(2)?,
        model: row.get(3)?,
        summary: row.get(4)?,
        hypothesis: row.get(5)?,
        occurrences: u64::try_from(occurrences.max(0)).unwrap_or(1),
        github_issue_number: issue_number.and_then(|n| u64::try_from(n).ok()),
        updated_at: row.get(8)?,
        reporter: row.get(9)?,
    })
}

fn parse_snag_kind(raw: &str) -> SnagKind {
    if raw.eq_ignore_ascii_case("improvement") { SnagKind::Improvement } else { SnagKind::Repair }
}
