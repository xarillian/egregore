//! Session-start context assembly combining instructions with SQLite pinned and hot facts.

use rusqlite::Connection;

use crate::error::Result;
use crate::log::{EVERYWHERE, PinnedFact, pinned_in, scope_title};
use crate::recall::{HotFact, hot_facts};
use crate::time::iso_days_ago;

/// Maximum pinned facts injected per scope (`everywhere` and the current project).
pub const PINNED_PER_SCOPE: usize = 5;
/// Lookback window in days when computing hot (most-accessed) facts.
pub const HOT_DAYS: i64 = 30;
/// Maximum hot facts injected for `everywhere`.
pub const HOT_EVERYWHERE_LIMIT: usize = 3;
/// Maximum hot facts injected for a project scope.
pub const HOT_PROJECT_LIMIT: usize = 5;

const INSTRUCTIONS: &str = include_str!("MEMORY_INSTRUCTIONS.md");

/// Combined pinned and hot facts for a single scope (`everywhere` or a project path).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeContext {
    pub scope: String,
    pub pinned: Vec<PinnedFact>,
    pub hot: Vec<HotFact>,
}

/// Builds the full Markdown prompt section injected into a starting coding-agent session.
///
/// # Errors
///
/// Returns [`crate::error::Error`] if querying SQLite or computing lookback timestamps fails.
pub fn session_context(conn: &Connection, project: &str, now_epoch_secs: i64, now_iso: &str) -> Result<String> {
    let mut sections = vec![INSTRUCTIONS.trim().replace("{{project}}", project)];
    let scopes = shown_by_scope(conn, project, now_epoch_secs, now_iso)?;
    if !scopes.is_empty() {
        sections.push(
            "Facts from the log. Each cites the events it came from; read them if a fact looks wrong.".to_owned(),
        );
        for scope in &scopes {
            let mut lines = vec![scope_title(&scope.scope).to_owned()];
            for p in &scope.pinned {
                lines.push(pinned_line(p));
            }
            for h in &scope.hot {
                lines.push(hot_line(h));
            }
            sections.push(lines.join("\n"));
        }
    }
    Ok(sections.join("\n\n"))
}

/// Collects pinned and hot facts for `everywhere` and `project` (dropping empty scopes).
///
/// # Errors
///
/// Returns [`crate::error::Error`] if querying SQLite fails.
pub fn shown_by_scope(
    conn: &Connection,
    project: &str,
    now_epoch_secs: i64,
    now_iso: &str,
) -> Result<Vec<ScopeContext>> {
    let since = iso_days_ago(now_epoch_secs, HOT_DAYS)?;
    let mut scopes = Vec::new();
    for scope in [EVERYWHERE, project] {
        let pinned = pinned_in(conn, scope, now_iso, PINNED_PER_SCOPE)?;
        let hot_limit = if scope == EVERYWHERE { HOT_EVERYWHERE_LIMIT } else { HOT_PROJECT_LIMIT };
        let hot = hot_facts(conn, scope, &since, now_iso, hot_limit)?;
        if !pinned.is_empty() || !hot.is_empty() {
            scopes.push(ScopeContext { scope: scope.to_owned(), pinned, hot });
        }
    }
    Ok(scopes)
}

/// Formats one pinned fact bullet for `SessionStart` or `memory pinned`.
#[must_use]
pub fn pinned_line(fact: &PinnedFact) -> String {
    let cited = format_citations(&fact.sources);
    format!("- [fact {}, pinned] {}{}", fact.id, fact.fact, cited)
}

/// Formats one hot fact bullet for `SessionStart` or `memory pinned`.
#[must_use]
pub fn hot_line(fact: &HotFact) -> String {
    let cited = format_citations(&fact.sources);
    let noun = if fact.sessions == 1 { "session" } else { "sessions" };
    format!("- [fact {}, looked up in {} {}] {}{}", fact.id, fact.sessions, noun, fact.fact, cited)
}

fn format_citations(sources: &[i64]) -> String {
    if sources.is_empty() {
        return String::new();
    }
    let joined: Vec<String> = sources.iter().map(i64::to_string).collect();
    format!(" [events {}]", joined.join(", "))
}
