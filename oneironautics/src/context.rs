//! Session-start context assembly combining instructions with SQLite pinned and frequently read notes.

use rusqlite::Connection;

use crate::error::Result;
use crate::log::{EVERYWHERE, PinnedNote, pinned_in, scope_title, short_date};
use crate::recall::{HotNote, hot_notes};
use crate::time::iso_days_ago;

/// Maximum pinned notes injected per scope (`everywhere` and the current project).
pub const PINNED_PER_SCOPE: usize = 5;
/// Lookback window in days when computing frequently read notes.
pub const HOT_DAYS: i64 = 30;
/// Maximum frequently read notes injected for `everywhere`.
pub const HOT_EVERYWHERE_LIMIT: usize = 3;
/// Maximum frequently read notes injected for a project scope.
pub const HOT_PROJECT_LIMIT: usize = 5;

const INSTRUCTIONS: &str = include_str!("prompts/MEMORY_INSTRUCTIONS.md");
const NOTES_PREAMBLE: &str = include_str!("prompts/NOTES_PREAMBLE.md");

/// Combined pinned and frequently read notes for a single scope (`everywhere` or a project path).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeContext {
    pub scope: String,
    pub pinned: Vec<PinnedNote>,
    pub hot: Vec<HotNote>,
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
        sections.push(NOTES_PREAMBLE.trim().to_owned());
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

/// Collects pinned and frequently read notes for `everywhere` and `project` (dropping empty scopes).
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
        let hot = hot_notes(conn, scope, &since, now_iso, hot_limit)?;
        if !pinned.is_empty() || !hot.is_empty() {
            scopes.push(ScopeContext { scope: scope.to_owned(), pinned, hot });
        }
    }
    Ok(scopes)
}

/// Formats one pinned note bullet for `SessionStart` or `memory pinned`.
#[must_use]
pub fn pinned_line(note: &PinnedNote) -> String {
    let cited = format_citations(&note.sources);
    let date = short_date(&note.written_at);
    format!("- [note {}, {date}, pinned] {}{}", note.id, note.note, cited)
}

/// Formats one frequently read note bullet for `SessionStart` or `memory pinned`.
#[must_use]
pub fn hot_line(note: &HotNote) -> String {
    let cited = format_citations(&note.sources);
    let date = short_date(&note.written_at);
    let noun = if note.sessions == 1 { "session" } else { "sessions" };
    format!("- [note {}, {date}, looked up in {} {}] {}{}", note.id, note.sessions, noun, note.note, cited)
}

fn format_citations(sources: &[i64]) -> String {
    if sources.is_empty() {
        return String::new();
    }
    let joined: Vec<String> = sources.iter().map(i64::to_string).collect();
    format!(" [events {}]", joined.join(", "))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::log::{
        EVERYWHERE, PinnedNote, WriteNoteInput, forget_note, open_log, pin_note, prune_expired_pins, scope_title,
        short_date, write_note,
    };
    use crate::mask::Masker;
    use crate::recall::HotNote;

    use super::{hot_line, pinned_line, session_context, shown_by_scope};

    struct IdentityMasker;
    impl Masker for IdentityMasker {
        fn mask_secrets(&self, texts: &[String]) -> crate::error::Result<Vec<String>> {
            Ok(texts.to_vec())
        }
    }

    #[test]
    fn line_formatters_render_citations_singular_plural_and_dates() {
        // Setup
        let pinned = PinnedNote {
            id: 4,
            project: EVERYWHERE.to_owned(),
            note: "Use query".to_owned(),
            written_at: "2026-12-19T01:02:03Z".to_owned(),
            pinned_at: "2026-12-19T01:02:03Z".to_owned(),
            expires_at: None,
            sources: vec![10, 12],
        };
        let hot_one = HotNote {
            id: 5,
            note: "One session".to_owned(),
            written_at: "2026-12-19T01:02:03Z".to_owned(),
            sessions: 1,
            sources: vec![],
        };
        let hot_many = HotNote {
            id: 6,
            note: "Two sessions".to_owned(),
            written_at: "2026-12-19T01:02:03Z".to_owned(),
            sessions: 2,
            sources: vec![99],
        };

        // Execute
        let p = pinned_line(&pinned);
        let h1 = hot_line(&hot_one);
        let h2 = hot_line(&hot_many);

        // Assert
        assert_eq!(p, "- [note 4, 2026-12-19, pinned] Use query [events 10, 12]");
        assert_eq!(h1, "- [note 5, 2026-12-19, looked up in 1 session] One session");
        assert_eq!(h2, "- [note 6, 2026-12-19, looked up in 2 sessions] Two sessions [events 99]");
        assert_eq!(scope_title(EVERYWHERE), EVERYWHERE);
        assert_eq!(scope_title("/repo/app"), "app");
        assert_eq!(short_date("2026-12-19T00:00:00Z"), "2026-12-19");
        assert_eq!(short_date("short"), "short");
    }

    #[test]
    fn session_context_assembles_pinned_and_hot_notes_and_prunes_expired_pins() {
        // Setup
        let mut conn = open_log(Path::new(":memory:")).expect("open");
        conn.execute(
            "INSERT INTO sessions (id, harness, project, cwd) VALUES ('s1', 'claude', '/repo/app', '/repo/app')",
            [],
        )
        .expect("s1");
        conn.execute(
            "INSERT INTO events (session_id, seq, at, kind, content) VALUES ('s1', 1, '2026-12-18T00:00:00Z', 'user', 'ev1')",
            [],
        )
        .expect("ev1");
        let n1 = write_note(
            &mut conn,
            &IdentityMasker,
            &WriteNoteInput {
                project: EVERYWHERE,
                note: "Global note",
                sources: &[1],
                supersedes_id: None,
                session_id: None,
                at: "2026-12-18T00:00:00Z",
            },
        )
        .expect("n1");
        pin_note(&conn, n1.id, "2026-12-18T00:00:00Z", None, "2026-12-18T00:00:00Z").expect("pin n1");
        let n2 = write_note(
            &mut conn,
            &IdentityMasker,
            &WriteNoteInput {
                project: "/repo/app",
                note: "Expiring note",
                sources: &[1],
                supersedes_id: None,
                session_id: None,
                at: "2026-12-18T00:00:00Z",
            },
        )
        .expect("n2");
        pin_note(&conn, n2.id, "2026-12-18T00:00:00Z", Some("2026-12-18T12:00:00Z"), "2026-12-18T00:00:00Z")
            .expect("pin n2");
        let n3 = write_note(
            &mut conn,
            &IdentityMasker,
            &WriteNoteInput {
                project: "/repo/app",
                note: "Hot project note",
                sources: &[1],
                supersedes_id: None,
                session_id: None,
                at: "2026-12-18T00:00:00Z",
            },
        )
        .expect("n3");
        conn.execute(
            "INSERT INTO accesses (note_id, session_id, at) VALUES (?1, 'sess-1', '2026-12-18T10:00:00Z'), (?1, 'sess-2', '2026-12-18T11:00:00Z')",
            [n3.id],
        )
        .expect("accesses");

        // Execute
        let pruned = prune_expired_pins(&conn, "2026-12-19T00:00:00Z").expect("prune");
        let scopes = shown_by_scope(&conn, "/repo/app", 1_797_700_000, "2026-12-19T00:00:00Z").expect("scopes");
        let rendered = session_context(&conn, "/repo/app", 1_797_700_000, "2026-12-19T00:00:00Z").expect("ctx");
        let forgot = forget_note(&conn, n1.id).expect("forget");
        let forgot_again = forget_note(&conn, n1.id).expect("forget again");

        // Assert
        assert_eq!(pruned, 1);
        assert_eq!(scopes.len(), 2);
        assert_eq!(scopes[0].pinned.len(), 1);
        assert_eq!(scopes[1].hot.len(), 1);
        assert!(rendered.contains("Global note"));
        assert!(rendered.contains("Hot project note"));
        assert!(!rendered.contains("Expiring note"));
        assert!(forgot);
        assert!(!forgot_again);
    }
}
