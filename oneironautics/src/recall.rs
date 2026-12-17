//! FTS5 keyword recall, hybrid reciprocal-rank-fusion search, session listing, and hot-fact ranking.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension as _, params};

use crate::embeddings::{CHUNK_CHARS, Embedder, nearest};
use crate::error::{Error, Result};
use crate::log::{EVERYWHERE, sources_of};

const SNIPPET_TOKENS: usize = 16;
const EXCERPT_CHARS: usize = 160;
const CANDIDATES: usize = 50;
const FUSION_K: usize = 60;

const COMMON_WORDS: [&str; 100] = [
    "a", "about", "after", "again", "all", "also", "am", "an", "and", "any", "are", "as", "at", "be", "because",
    "been", "before", "being", "but", "by", "can", "could", "did", "do", "does", "doing", "done", "for", "from", "get",
    "got", "had", "has", "have", "he", "her", "here", "him", "his", "how", "i", "if", "in", "into", "is", "it", "its",
    "just", "me", "my", "no", "not", "now", "of", "on", "once", "only", "or", "our", "out", "over", "she", "should",
    "so", "some", "such", "than", "that", "the", "their", "them", "then", "there", "these", "they", "this", "those",
    "to", "too", "under", "until", "up", "us", "very", "was", "we", "were", "what", "when", "where", "which", "while",
    "who", "whom", "why", "will", "with", "would", "you", "your",
];

/// Matched fact snippet returned by FTS5 or semantic search.
#[derive(Debug, Clone, PartialEq)]
pub struct FactMatch {
    pub id: i64,
    pub project: String,
    pub superseded_by: Option<i64>,
    pub snippet: String,
    pub score: f64,
}

/// Matched session event snippet returned by FTS5 or semantic search.
#[derive(Debug, Clone, PartialEq)]
pub struct EventMatch {
    pub id: i64,
    pub session_id: String,
    pub seq: i64,
    pub at: String,
    pub kind: String,
    pub tool: Option<String>,
    pub project: String,
    pub snippet: String,
    pub score: f64,
}

/// Combined fact and event matches from search.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SearchResults {
    pub facts: Vec<FactMatch>,
    pub events: Vec<EventMatch>,
}

/// Event row rendered by `read <event id> [--around n]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowEvent {
    pub id: i64,
    pub session_id: String,
    pub seq: i64,
    pub at: String,
    pub kind: String,
    pub tool: Option<String>,
    pub content: String,
    pub harness: String,
    pub project: String,
}

/// Session summary rendered by `list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    pub id: String,
    pub harness: String,
    pub project: String,
    pub title: Option<String>,
    pub parent_session_id: Option<String>,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub events: i64,
    pub first_prompt: Option<String>,
}

/// Uncited event read across multiple sessions, returned by `candidates`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateEvent {
    pub id: i64,
    pub session_id: String,
    pub seq: i64,
    pub at: String,
    pub kind: String,
    pub tool: Option<String>,
    pub content: String,
    pub project: String,
    pub sessions: i64,
}

/// Frequently read active fact returned by [`hot_facts`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotFact {
    pub id: i64,
    pub fact: String,
    pub sessions: i64,
    pub sources: Vec<i64>,
}

/// Event-kind distribution row returned inside [`DescribeStats`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KindCount {
    pub kind: String,
    pub events: i64,
}

/// Project-harness summary row returned inside [`DescribeStats`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectSessionStat {
    pub project: String,
    pub harness: String,
    pub sessions: i64,
    pub first: String,
    pub last: String,
}

/// Fact-count summary row returned inside [`DescribeStats`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectFactStat {
    pub project: String,
    pub facts: i64,
    pub superseded: i64,
}

/// Complete schema DDL and summary metrics returned by [`describe`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DescribeStats {
    pub tables: Vec<String>,
    pub kinds: Vec<KindCount>,
    pub projects: Vec<ProjectSessionStat>,
    pub facts: Vec<ProjectFactStat>,
}

/// Builds an FTS5 `OR` query from natural-language words while ignoring stopwords when possible.
///
/// # Errors
///
/// Returns [`Error::Validation`] if `text` contains no word characters.
pub fn any_word_of(text: &str) -> Result<String> {
    let words: Vec<String> =
        text.split(|c: char| !c.is_alphanumeric() && c != '_').filter(|w| !w.is_empty()).map(str::to_owned).collect();
    if words.is_empty() {
        return Err(Error::Validation("give at least one word to search for".to_owned()));
    }
    let stopwords: HashSet<&'static str> = COMMON_WORDS.into_iter().collect();
    let telling: Vec<&String> = words.iter().filter(|w| !stopwords.contains(w.to_ascii_lowercase().as_str())).collect();
    let chosen: Vec<&String> = if telling.is_empty() { words.iter().collect() } else { telling };
    Ok(chosen.into_iter().map(|w| format!("\"{w}\"")).collect::<Vec<_>>().join(" OR "))
}

/// Searches `facts_fts` and `events_fts` directly using an FTS5 match expression.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if query compilation or execution fails.
pub fn search_fts(conn: &Connection, query: &str, project: Option<&str>, limit: usize) -> Result<SearchResults> {
    let limit_i = i64::try_from(limit).unwrap_or(i64::MAX);
    let facts_sql = format!(
        "SELECT f.id, f.project, f.superseded_by, snippet(facts_fts, 0, '[', ']', ' … ', {SNIPPET_TOKENS}), rank
         FROM facts_fts JOIN facts f ON f.id = facts_fts.rowid
         WHERE facts_fts MATCH ?1 AND (?2 IS NULL OR f.project IN (?2, '{EVERYWHERE}'))
         ORDER BY rank LIMIT ?3"
    );
    let mut facts = Vec::new();
    {
        let mut stmt = conn.prepare(&facts_sql)?;
        let rows = stmt.query_map(params![query, project, limit_i], |r| {
            Ok(FactMatch {
                id: r.get(0)?,
                project: r.get(1)?,
                superseded_by: r.get(2)?,
                snippet: r.get(3)?,
                score: r.get(4)?,
            })
        })?;
        for row in rows {
            facts.push(row?);
        }
    }

    let events_sql = format!(
        "SELECT e.id, e.session_id, e.seq, e.at, e.kind, e.tool, s.project,
                snippet(events_fts, 0, '[', ']', ' … ', {SNIPPET_TOKENS}), rank
         FROM events_fts
         JOIN events e ON e.id = events_fts.rowid
         JOIN sessions s ON s.id = e.session_id
         WHERE events_fts MATCH ?1 AND (?2 IS NULL OR s.project = ?2)
         ORDER BY rank LIMIT ?3"
    );
    let mut events = Vec::new();
    {
        let mut stmt = conn.prepare(&events_sql)?;
        let rows = stmt.query_map(params![query, project, limit_i], |r| {
            Ok(EventMatch {
                id: r.get(0)?,
                session_id: r.get(1)?,
                seq: r.get(2)?,
                at: r.get(3)?,
                kind: r.get(4)?,
                tool: r.get(5)?,
                project: r.get(6)?,
                snippet: r.get(7)?,
                score: r.get(8)?,
            })
        })?;
        for row in rows {
            events.push(row?);
        }
    }

    Ok(SearchResults { facts, events })
}

#[derive(Debug, Clone)]
enum RankedKind {
    Fact(Option<FactMatch>),
    Event { chunk: i64, cached: Option<EventMatch> },
}

#[derive(Debug, Clone)]
struct RankedCandidate {
    key: String,
    id: i64,
    kind: RankedKind,
    fusion: f64,
}

/// Search mode controlling whether keyword FTS5 matches are included alongside vector search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchMode {
    Hybrid,
    MeaningOnly,
}

/// Combines keyword FTS5 matches and semantic nearest-neighbor matches via reciprocal rank fusion.
///
/// # Errors
///
/// Returns [`Error::Validation`], [`Error::Sqlite`], or [`Error::EmbedderFailed`].
pub fn search_words(
    conn: &Connection,
    words: &str,
    project: Option<&str>,
    limit: usize,
    embedder: Option<&dyn Embedder>,
    mode: SearchMode,
) -> Result<SearchResults> {
    let mut rankings: Vec<Vec<(String, i64, RankedKind)>> = Vec::new();

    if mode == SearchMode::Hybrid {
        let fts_query = any_word_of(words)?;
        let kw = search_fts(conn, &fts_query, project, CANDIDATES)?;
        let mut kw_items: Vec<(f64, String, i64, RankedKind)> = Vec::new();
        for fact in kw.facts {
            kw_items.push((fact.score, format!("fact {}", fact.id), fact.id, RankedKind::Fact(Some(fact))));
        }
        for event in kw.events {
            kw_items.push((
                event.score,
                format!("event {}", event.id),
                event.id,
                RankedKind::Event { chunk: 0, cached: Some(event) },
            ));
        }
        kw_items.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(Ordering::Equal));
        rankings.push(kw_items.into_iter().map(|(_, k, id, kind)| (k, id, kind)).collect());
    }

    if let Some(emb) = embedder {
        let qvecs = emb.embed_queries(&[words])?;
        if let Some(qvec) = qvecs.first() {
            let near = nearest(conn, qvec, emb.model_name(), project, CANDIDATES)?;
            let mut sem_items: Vec<(f64, String, i64, RankedKind)> = Vec::new();
            for fact in near.facts {
                sem_items.push((fact.score, format!("fact {}", fact.id), fact.id, RankedKind::Fact(None)));
            }
            for event in near.events {
                sem_items.push((
                    event.score,
                    format!("event {}", event.id),
                    event.id,
                    RankedKind::Event { chunk: event.chunk, cached: None },
                ));
            }
            sem_items.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal));
            rankings.push(sem_items.into_iter().map(|(_, k, id, kind)| (k, id, kind)).collect());
        }
    }

    let mut fused: HashMap<String, RankedCandidate> = HashMap::new();
    for ranking in rankings {
        for (rank, (key, id, kind)) in ranking.into_iter().enumerate() {
            let weight = 1.0 / usize_to_f64_saturated(FUSION_K + rank + 1);
            fused
                .entry(key.clone())
                .and_modify(|existing| {
                    existing.fusion += weight;
                    match (&existing.kind, &kind) {
                        (RankedKind::Fact(None), RankedKind::Fact(Some(_))) => existing.kind = kind.clone(),
                        (RankedKind::Event { cached: None, .. }, RankedKind::Event { cached: Some(_), .. }) => {
                            existing.kind = kind.clone();
                        }
                        (RankedKind::Fact(_), _) | (RankedKind::Event { .. }, _) => {}
                    }
                })
                .or_insert(RankedCandidate { key, id, kind, fusion: weight });
        }
    }

    let mut ordered: Vec<RankedCandidate> = fused.into_values().collect();
    ordered.sort_by(|a, b| b.fusion.partial_cmp(&a.fusion).unwrap_or(Ordering::Equal).then_with(|| a.key.cmp(&b.key)));
    ordered.truncate(limit);

    let mut out = SearchResults::default();
    for item in ordered {
        match item.kind {
            RankedKind::Fact(Some(m)) => out.facts.push(m),
            RankedKind::Fact(None) => out.facts.push(fact_excerpt(conn, item.id)?),
            RankedKind::Event { cached: Some(m), .. } => out.events.push(m),
            RankedKind::Event { chunk, cached: None } => out.events.push(event_excerpt(conn, item.id, chunk)?),
        }
    }
    Ok(out)
}

fn usize_to_f64_saturated(val: usize) -> f64 {
    f64::from(u32::try_from(val).unwrap_or(u32::MAX))
}

fn fact_excerpt(conn: &Connection, id: i64) -> Result<FactMatch> {
    let (project, superseded_by, text): (String, Option<i64>, String) =
        conn.query_row("SELECT project, superseded_by, fact FROM facts WHERE id = ?1", [id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    Ok(FactMatch { id, project, superseded_by, snippet: excerpt(&text, 0), score: 0.0 })
}

fn event_excerpt(conn: &Connection, id: i64, chunk: i64) -> Result<EventMatch> {
    let (session_id, seq, at, kind, tool, project, content): (
        String,
        i64,
        String,
        String,
        Option<String>,
        String,
        String,
    ) = conn.query_row(
        "SELECT e.session_id, e.seq, e.at, e.kind, e.tool, s.project, e.content
         FROM events e JOIN sessions s ON s.id = e.session_id WHERE e.id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
    )?;
    let chunk_u = usize::try_from(chunk.max(0)).unwrap_or(0);
    Ok(EventMatch { id, session_id, seq, at, kind, tool, project, snippet: excerpt(&content, chunk_u), score: 0.0 })
}

fn excerpt(text: &str, chunk: usize) -> String {
    let start = chunk.saturating_mul(CHUNK_CHARS);
    let prefix = if start > 0 { "… " } else { "" };
    let body: String = text.chars().skip(start).take(EXCERPT_CHARS).collect();
    let total_chars = text.chars().count();
    let suffix = if total_chars > start.saturating_add(EXCERPT_CHARS) { " …" } else { "" };
    format!("{prefix}{body}{suffix}")
}

/// Loads `event_id` together with `around` neighboring events in the same session.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if querying fails.
pub fn event_window(conn: &Connection, event_id: i64, around: i64) -> Result<Vec<WindowEvent>> {
    let focus: Option<(String, i64)> = conn
        .query_row("SELECT session_id, seq FROM events WHERE id = ?1", [event_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((session_id, seq)) = focus else {
        return Ok(Vec::new());
    };
    let mut stmt = conn.prepare(
        "SELECT e.id, e.session_id, e.seq, e.at, e.kind, e.tool, e.content, s.harness, s.project
         FROM events e JOIN sessions s ON s.id = e.session_id
         WHERE e.session_id = ?1 AND e.seq BETWEEN ?2 AND ?3
         ORDER BY e.seq",
    )?;
    let rows = stmt.query_map(params![session_id, seq.saturating_sub(around), seq.saturating_add(around)], |r| {
        Ok(WindowEvent {
            id: r.get(0)?,
            session_id: r.get(1)?,
            seq: r.get(2)?,
            at: r.get(3)?,
            kind: r.get(4)?,
            tool: r.get(5)?,
            content: r.get(6)?,
            harness: r.get(7)?,
            project: r.get(8)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Returns distinct fact IDs citing any event in `event_ids`.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] or [`Error::Json`] if querying fails.
pub fn facts_citing(conn: &Connection, event_ids: &[i64]) -> Result<Vec<i64>> {
    let json = serde_json::to_string(event_ids)?;
    let mut stmt =
        conn.prepare("SELECT DISTINCT fact_id FROM fact_sources WHERE event_id IN (SELECT value FROM json_each(?1))")?;
    let rows = stmt.query_map([json], |r| r.get::<_, i64>(0))?;
    let mut out = Vec::new();
    for id in rows {
        out.push(id?);
    }
    Ok(out)
}

/// Returns active (non-superseded) fact IDs citing `event_id`.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if querying fails.
pub fn active_facts_citing(conn: &Connection, event_id: i64) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT fs.fact_id
         FROM fact_sources fs
         JOIN facts f ON f.id = fs.fact_id
         WHERE fs.event_id = ?1 AND f.superseded_by IS NULL
         ORDER BY fs.fact_id",
    )?;
    let rows = stmt.query_map([event_id], |r| r.get::<_, i64>(0))?;
    let mut out = Vec::new();
    for id in rows {
        out.push(id?);
    }
    Ok(out)
}

/// Returns IDs of facts superseded by `fact_id`.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if querying fails.
pub fn supersedes(conn: &Connection, fact_id: i64) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare("SELECT id FROM facts WHERE superseded_by = ?1 ORDER BY id")?;
    let rows = stmt.query_map([fact_id], |r| r.get::<_, i64>(0))?;
    let mut out = Vec::new();
    for id in rows {
        out.push(id?);
    }
    Ok(out)
}

/// Lists recent sessions optionally filtered by `project` and `since` date/timestamp.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if querying fails.
pub fn list_sessions(
    conn: &Connection,
    project: Option<&str>,
    since: Option<&str>,
    limit: usize,
) -> Result<Vec<SessionSummary>> {
    let limit_i = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut stmt = conn.prepare(
        "SELECT s.id, s.harness, s.project, s.title, s.parent_session_id, s.started_at, s.ended_at, COUNT(e.id),
                (SELECT content FROM events WHERE session_id = s.id AND kind = 'user' ORDER BY seq LIMIT 1)
         FROM sessions s LEFT JOIN events e ON e.session_id = s.id
         WHERE (?1 IS NULL OR s.project = ?1) AND (?2 IS NULL OR s.started_at >= ?2)
         GROUP BY s.id
         ORDER BY COALESCE(s.started_at, MIN(e.at)) DESC
         LIMIT ?3",
    )?;
    let rows = stmt.query_map(params![project, since, limit_i], |r| {
        Ok(SessionSummary {
            id: r.get(0)?,
            harness: r.get(1)?,
            project: r.get(2)?,
            title: r.get(3)?,
            parent_session_id: r.get(4)?,
            started_at: r.get(5)?,
            ended_at: r.get(6)?,
            events: r.get(7)?,
            first_prompt: r.get(8)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Returns DDL statements and high-level counts describing the database.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if querying fails.
pub fn describe(conn: &Connection) -> Result<DescribeStats> {
    let mut tables = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT sql FROM sqlite_master
             WHERE (type = 'table' AND name IN ('sessions', 'events', 'requests', 'event_reads', 'facts', 'fact_sources', 'accesses', 'event_vectors', 'fact_vectors', 'pins'))
                OR type = 'view'
             ORDER BY type, name",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for sql in rows {
            tables.push(sql?);
        }
    }

    let mut kinds = Vec::new();
    {
        let mut stmt = conn.prepare("SELECT kind, COUNT(*) FROM events GROUP BY kind ORDER BY COUNT(*) DESC")?;
        let rows = stmt.query_map([], |r| Ok(KindCount { kind: r.get(0)?, events: r.get(1)? }))?;
        for row in rows {
            kinds.push(row?);
        }
    }

    let mut projects = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT s.project, s.harness, COUNT(DISTINCT s.id), MIN(e.at), MAX(e.at)
             FROM sessions s JOIN events e ON e.session_id = s.id
             GROUP BY s.project, s.harness ORDER BY MAX(e.at) DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(ProjectSessionStat {
                project: r.get(0)?,
                harness: r.get(1)?,
                sessions: r.get(2)?,
                first: r.get(3)?,
                last: r.get(4)?,
            })
        })?;
        for row in rows {
            projects.push(row?);
        }
    }

    let mut facts = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT project, COUNT(*), COALESCE(SUM(superseded_by IS NOT NULL), 0) FROM facts GROUP BY project",
        )?;
        let rows = stmt
            .query_map([], |r| Ok(ProjectFactStat { project: r.get(0)?, facts: r.get(1)?, superseded: r.get(2)? }))?;
        for row in rows {
            facts.push(row?);
        }
    }

    Ok(DescribeStats { tables, kinds, projects, facts })
}

/// Records at most one access per `(fact_id, session_id)` so repeated reads in a single session do not inflate rank.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if the upsert fails.
pub fn record_access(conn: &Connection, fact_ids: &[i64], session_id: &str, at: &str) -> Result<()> {
    let mut stmt = conn.prepare(
        "INSERT INTO accesses (fact_id, session_id, at) VALUES (?1, ?2, ?3)
         ON CONFLICT (fact_id, session_id) DO UPDATE SET at = excluded.at",
    )?;
    let unique: HashSet<i64> = fact_ids.iter().copied().collect();
    for id in unique {
        stmt.execute(params![id, session_id, at])?;
    }
    Ok(())
}

/// Records that `session_id` read `event_id` at `at`.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if insertion fails.
pub fn record_event_read(conn: &Connection, event_id: i64, session_id: &str, at: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO event_reads (event_id, session_id, at) VALUES (?1, ?2, ?3)
         ON CONFLICT (event_id, session_id) DO UPDATE SET at = excluded.at",
        params![event_id, session_id, at],
    )?;
    Ok(())
}

/// Returns how many distinct sessions read `event_id` at or after `since`.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if querying fails.
pub fn event_read_sessions(conn: &Connection, event_id: i64, since: &str) -> Result<i64> {
    let count = conn.query_row(
        "SELECT COUNT(*) FROM event_reads WHERE event_id = ?1 AND at >= ?2",
        params![event_id, since],
        |r| r.get(0),
    )?;
    Ok(count)
}

/// Lists frequently read events not yet cited by any active fact.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if querying fails.
pub fn hot_uncited_events(
    conn: &Connection,
    project: Option<&str>,
    since: &str,
    min_sessions: i64,
    limit: usize,
) -> Result<Vec<CandidateEvent>> {
    let limit_i = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut stmt = conn.prepare(
        "SELECT e.id, e.session_id, e.seq, e.at, e.kind, e.tool, e.content, s.project, COUNT(er.session_id) AS sessions
         FROM events e
         JOIN sessions s ON s.id = e.session_id
         JOIN event_reads er ON er.event_id = e.id
         WHERE (?1 IS NULL OR s.project = ?1)
           AND er.at >= ?2
           AND NOT EXISTS (
             SELECT 1 FROM fact_sources fs
             JOIN facts f ON f.id = fs.fact_id
             WHERE fs.event_id = e.id AND f.superseded_by IS NULL
           )
         GROUP BY e.id
         HAVING sessions >= ?3
         ORDER BY sessions DESC, MAX(er.at) DESC
         LIMIT ?4",
    )?;
    let rows = stmt.query_map(params![project, since, min_sessions, limit_i], |r| {
        Ok(CandidateEvent {
            id: r.get(0)?,
            session_id: r.get(1)?,
            seq: r.get(2)?,
            at: r.get(3)?,
            kind: r.get(4)?,
            tool: r.get(5)?,
            content: r.get(6)?,
            project: r.get(7)?,
            sessions: r.get(8)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Queries the most-accessed non-superseded facts for `scope` since `since`, excluding active pins.
///
/// # Errors
///
/// Returns [`Error::Sqlite`] if querying fails.
pub fn hot_facts(conn: &Connection, scope: &str, since: &str, now_iso: &str, limit: usize) -> Result<Vec<HotFact>> {
    let limit_i = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut stmt = conn.prepare(
        "SELECT f.id, f.fact, COUNT(a.session_id) AS sessions
         FROM facts f
         JOIN accesses a ON a.fact_id = f.id
         WHERE f.project = ?1
           AND f.superseded_by IS NULL
           AND a.at >= ?2
           AND f.id NOT IN (
             SELECT fact_id FROM pins WHERE expires_at IS NULL OR expires_at > ?3
           )
         GROUP BY f.id
         ORDER BY sessions DESC, MAX(a.at) DESC
         LIMIT ?4",
    )?;
    let rows = stmt.query_map(params![scope, since, now_iso, limit_i], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, fact, sessions) = row?;
        let sources = sources_of(conn, id)?;
        out.push(HotFact { id, fact, sessions, sources });
    }
    Ok(out)
}
