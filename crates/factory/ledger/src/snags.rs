use rusqlite::{Row, params};

use egregore_factory_rules::error::{Error, Result};
use egregore_factory_rules::ports::{SnagInput, SnagKind, SnagRecord};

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

    /// Lists the most recently updated snags.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] on query failure.
    pub fn list_recent_snags(&self, limit: usize) -> Result<Vec<SnagRecord>> {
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
