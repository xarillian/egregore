//! The output tokens that each role wrote on each harness.

use rusqlite::{Connection, Row};

use crate::error::{Error, Result};
use crate::role::{BESPOKE, OTHER, OUTSIDE};

/// The output tokens that one role wrote on one harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleOutput {
    pub harness: String,
    /// A role of [`crate::role`], with [`BESPOKE`] or [`OUTSIDE`] in place of [`OTHER`]. A subagent's tokens count for the
    /// role of its parent session.
    pub role: String,
    pub output_tokens: u64,
}

/// Returns what each role wrote on each harness from `since` on, an RFC 3339 time in UTC. The most tokens come first.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if the log cannot be read, or [`Error::Validation`] if it holds a negative count.
pub fn role_output_since(conn: &Connection, since: &str) -> Result<Vec<RoleOutput>> {
    let mut statement = conn.prepare(
        "SELECT sr.harness,
                CASE WHEN sr.role != ?2 THEN sr.role WHEN s.origin = 'egregore' THEN ?3 ELSE ?4 END AS agent,
                SUM(r.output_tokens) AS output_tokens
         FROM requests r JOIN sessions s ON s.id = r.session_id JOIN session_roles sr ON sr.session_id = s.id
         WHERE r.at >= ?1
         GROUP BY sr.harness, agent
         ORDER BY output_tokens DESC, sr.harness, agent",
    )?;
    let rows = statement.query_map([since, OTHER, BESPOKE, OUTSIDE], columns)?;
    rows.map(|row| {
        let (harness, role, output_tokens) = row?;
        let output_tokens = u64::try_from(output_tokens)
            .map_err(|err| Error::Validation(format!("{role} on {harness} wrote {output_tokens} tokens: {err}")))?;
        Ok(RoleOutput { harness, role, output_tokens })
    })
    .collect()
}

fn columns(row: &Row<'_>) -> rusqlite::Result<(String, String, i64)> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
}
