//! What the published tables take from the memory log: how often skills and tools were used, by which sessions, and for
//! how many tokens. No row holds the content of an event or the title of a session.

use std::time::Instant;

use egregore_contracts::metrics::STEPS_PER_CLOCK_CHECK;
use rusqlite::functions::FunctionFlags;
use rusqlite::types::{Type, ValueRef};
use rusqlite::{Connection, Row};

use crate::error::Result;

/// The session that an event or a request belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionWork {
    pub harness: String,
    /// The directory of the project's main checkout, or the one the session ran in outside a repository.
    pub project: String,
    /// The issue in its display form, such as `#42` or `OPS-7`.
    pub issue: Option<String>,
    /// A role of [`crate::role`]. A subagent has the role of its parent session.
    pub role: String,
    /// `egregore` or `outside`, or `None` when unknown.
    pub origin: Option<String>,
}

/// How often sessions of one kind of work used a skill in one day.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillUses {
    pub day: String,
    pub skill: Option<String>,
    pub work: SessionWork,
    pub uses: u64,
}

/// The requests that sessions of one kind of work made to a model in one day.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelTokens {
    pub day: String,
    pub model: String,
    pub work: SessionWork,
    pub requests: u64,
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
}

/// How many sessions of one kind of work started in one day.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedSessions {
    pub day: String,
    pub work: SessionWork,
    pub sessions: u64,
}

/// How often sessions of one kind of work called a tool in one day. A call with no recorded outcome counts in neither
/// `succeeded` nor `failed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCalls {
    pub day: String,
    pub tool: Option<String>,
    pub work: SessionWork,
    pub calls: u64,
    pub succeeded: u64,
    pub failed: u64,
}

/// The `SELECT` columns of [`SessionWork`], in the order that [`session_work`] reads them.
const WORK_SELECT: &str =
    "s.harness, s.project, s.issue, COALESCE(parent.role, s.role, 'other') AS effective_role, s.origin";
/// The `GROUP BY` expressions corresponding to [`WORK_SELECT`].
const WORK_GROUP: &str = "s.harness, s.project, s.issue, effective_role, s.origin";
/// Joins the parent session so a subagent inherits its parent's role without scanning `sessions` twice.
const PARENT_ROLE_JOIN: &str = "LEFT JOIN sessions parent ON parent.id = s.parent_session_id";

/// Reads the log by calendar day. Every read leaves out what has no readable time.
#[derive(Debug)]
pub struct MetricsReader {
    conn: Connection,
}

impl MetricsReader {
    /// Returns a reader of `conn` whose reads stop with an error at `deadline`. `day_of` returns the calendar day, such
    /// as `2026-12-22`, of an RFC 3339 time, or `None` for text that is no time.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`](crate::error::Error::Sqlite) if SQLite does not take the function or the deadline.
    pub fn new(
        mut conn: Connection,
        deadline: Instant,
        day_of: impl Fn(&str) -> Option<String> + Send + 'static,
    ) -> Result<Self> {
        let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
        conn.create_scalar_function("day_of", 1, flags, move |ctx| match ctx.get_raw(0) {
            ValueRef::Null => Ok(None),
            ValueRef::Text(bytes) => {
                let time = std::str::from_utf8(bytes)
                    .map_err(|err| rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(err)))?;
                Ok(day_of(time))
            }
            other @ (ValueRef::Integer(_) | ValueRef::Real(_) | ValueRef::Blob(_)) => {
                Err(rusqlite::Error::InvalidParameterType(0, other.data_type()))
            }
        })?;
        conn.progress_handler(STEPS_PER_CLOCK_CHECK, Some(move || Instant::now() >= deadline))?;
        Ok(Self { conn })
    }

    /// Returns how often each skill was used.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`](crate::error::Error::Sqlite) if the log cannot be read or the read runs too long.
    pub fn skill_uses(&self) -> Result<Vec<SkillUses>> {
        let sql = format!(
            "SELECT day_of(e.at) AS day, {WORK_SELECT}, e.tool, COUNT(*)
             FROM events e JOIN sessions s ON s.id = e.session_id {PARENT_ROLE_JOIN}
             WHERE e.kind = 'skill' AND day IS NOT NULL
             GROUP BY day, {WORK_GROUP}, e.tool"
        );
        self.rows(&sql, |row| {
            Ok(SkillUses { day: row.get(0)?, work: session_work(row)?, skill: row.get(6)?, uses: row.get(7)? })
        })
    }

    /// Returns each distinct named skill used at a readable time.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`](crate::error::Error::Sqlite) if the log cannot be read or the read runs too long.
    pub fn used_skills(&self) -> Result<Vec<String>> {
        let sql = "SELECT DISTINCT e.tool
                   FROM events e
                   WHERE e.kind = 'skill' AND e.tool IS NOT NULL AND day_of(e.at) IS NOT NULL";
        self.rows(sql, |row| row.get(0))
    }

    /// Returns the tokens of the requests to each model.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`](crate::error::Error::Sqlite) if the log cannot be read or the read runs too long.
    pub fn tokens(&self) -> Result<Vec<ModelTokens>> {
        let sql = format!(
            "SELECT day_of(r.at) AS day, {WORK_SELECT}, r.model, COUNT(*), SUM(r.input_tokens),
                    SUM(r.cache_read_tokens), SUM(r.cache_write_tokens), SUM(r.output_tokens)
             FROM requests r JOIN sessions s ON s.id = r.session_id {PARENT_ROLE_JOIN}
             WHERE day IS NOT NULL
             GROUP BY day, {WORK_GROUP}, r.model"
        );
        self.rows(&sql, |row| {
            Ok(ModelTokens {
                day: row.get(0)?,
                work: session_work(row)?,
                model: row.get(6)?,
                requests: row.get(7)?,
                input: row.get(8)?,
                cache_read: row.get(9)?,
                cache_write: row.get(10)?,
                output: row.get(11)?,
            })
        })
    }

    /// Returns how many sessions started. A session with no start time is left out.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`](crate::error::Error::Sqlite) if the log cannot be read or the read runs too long.
    pub fn sessions(&self) -> Result<Vec<StartedSessions>> {
        let sql = format!(
            "SELECT day_of(s.started_at) AS day, {WORK_SELECT}, COUNT(*)
             FROM sessions s {PARENT_ROLE_JOIN}
             WHERE day IS NOT NULL
             GROUP BY day, {WORK_GROUP}"
        );
        self.rows(&sql, |row| Ok(StartedSessions { day: row.get(0)?, work: session_work(row)?, sessions: row.get(6)? }))
    }

    /// Returns how often each tool was called, and how the calls ended.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Sqlite`](crate::error::Error::Sqlite) if the log cannot be read or the read runs too long.
    pub fn tool_calls(&self) -> Result<Vec<ToolCalls>> {
        // Take one result per call: a transcript can repeat the result of a call. Without `MATERIALIZED`, SQLite looks
        // the result up again for each count.
        let sql = format!(
            "WITH calls AS MATERIALIZED (
                 SELECT c.session_id, day_of(c.at) AS day, c.tool,
                        (SELECT r.outcome FROM events r
                         WHERE r.session_id = c.session_id AND r.call_id = c.call_id AND r.kind = 'tool_result'
                         ORDER BY r.outcome IS NULL, r.seq LIMIT 1) AS outcome
                 FROM events c WHERE c.kind = 'tool_call'
             )
             SELECT c.day, {WORK_SELECT}, c.tool, COUNT(*),
                    COUNT(*) FILTER (WHERE c.outcome = 'succeeded'), COUNT(*) FILTER (WHERE c.outcome = 'failed')
             FROM calls c JOIN sessions s ON s.id = c.session_id {PARENT_ROLE_JOIN}
             WHERE c.day IS NOT NULL
             GROUP BY c.day, {WORK_GROUP}, c.tool"
        );
        self.rows(&sql, |row| {
            Ok(ToolCalls {
                day: row.get(0)?,
                work: session_work(row)?,
                tool: row.get(6)?,
                calls: row.get(7)?,
                succeeded: row.get(8)?,
                failed: row.get(9)?,
            })
        })
    }

    fn rows<T>(&self, sql: &str, read: impl Fn(&Row<'_>) -> rusqlite::Result<T>) -> Result<Vec<T>> {
        let mut statement = self.conn.prepare(sql)?;
        let rows = statement.query_map([], |row| read(row))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }
}

fn session_work(row: &Row<'_>) -> rusqlite::Result<SessionWork> {
    Ok(SessionWork {
        harness: row.get(1)?,
        project: row.get(2)?,
        issue: row.get(3)?,
        role: row.get(4)?,
        origin: row.get(5)?,
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use rusqlite::Connection;

    use super::{MetricsReader, SessionWork, ToolCalls};
    use crate::log::open_log;

    fn log(rows: &str) -> Connection {
        let log = open_log(Path::new(":memory:")).expect("log");
        log.execute_batch(rows).expect("rows");
        log
    }

    fn reader(log: Connection) -> MetricsReader {
        MetricsReader::new(log, Instant::now() + Duration::from_secs(60), day_of).expect("reader")
    }

    /// Returns the day that `time` holds as written.
    fn day_of(time: &str) -> Option<String> {
        time.split_once('T').map(|(day, _)| day.to_owned())
    }

    fn work(role: &str, issue: Option<&str>) -> SessionWork {
        SessionWork {
            harness: "claude".to_owned(),
            project: "/p".to_owned(),
            issue: issue.map(str::to_owned),
            role: role.to_owned(),
            origin: Some("egregore".to_owned()),
        }
    }

    #[test]
    fn a_tool_call_counts_once_by_its_recorded_outcome_and_a_subagent_counts_for_its_parents_role() {
        // Setup
        let log = log("INSERT INTO sessions (id, harness, project, cwd, role, parent_session_id, issue, origin)
             VALUES ('s', 'claude', '/p', '/p', 'spec', NULL, '#7', 'egregore'),
                    ('sub', 'claude', '/p', '/p', 'other', 's', '#7', 'egregore');
             INSERT INTO events (session_id, seq, at, kind, tool, call_id, content, outcome)
             VALUES ('s', 0, '2026-12-22T10:00:00Z', 'tool_call', 'Bash', 'c1', 'ls', NULL),
                    ('s', 1, '2026-12-22T10:00:01Z', 'tool_result', 'Bash', 'c1', 'a file', 'succeeded'),
                    ('s', 2, '2026-12-22T10:00:02Z', 'tool_result', 'Bash', 'c1', 'a file', 'succeeded'),
                    ('s', 3, '2026-12-22T10:00:03Z', 'tool_call', 'Bash', 'c2', 'cat', NULL),
                    ('s', 4, '2026-12-22T10:00:04Z', 'tool_result', 'Bash', 'c2', 'no file', 'failed'),
                    ('sub', 0, '2026-12-22T10:00:05Z', 'tool_call', 'Bash', 'c1', 'pwd', NULL),
                    ('s', 5, '2026-12-23T10:00:00Z', 'tool_call', 'Bash', 'c3', 'ls', NULL),
                    ('s', 6, '', 'tool_call', 'Bash', 'c4', 'ls', NULL);");
        let reader = reader(log);

        // Execute
        let calls = reader.tool_calls().expect("tool calls");

        // Assert
        let on = |day: &str, calls, succeeded, failed| ToolCalls {
            day: day.to_owned(),
            tool: Some("Bash".to_owned()),
            work: work("spec", Some("#7")),
            calls,
            succeeded,
            failed,
        };
        assert_eq!(calls, [on("2026-12-22", 3, 1, 1), on("2026-12-23", 1, 0, 0)]);
    }

    #[test]
    fn skills_tokens_and_sessions_are_summed_by_day_and_a_session_without_a_start_is_left_out() {
        // Setup
        let log = log("INSERT INTO sessions (id, harness, project, cwd, role, started_at, origin)
             VALUES ('a', 'claude', '/p', '/p', 'aeon', '2026-12-22T09:00:00Z', 'egregore'),
                    ('b', 'claude', '/p', '/p', 'aeon', '2026-12-22T19:00:00Z', 'egregore'),
                    ('c', 'claude', '/p', '/p', 'aeon', NULL, 'egregore');
             INSERT INTO events (session_id, seq, at, kind, tool, content)
             VALUES ('a', 0, '2026-12-22T10:00:00Z', 'skill', 'mending', 'x'),
                    ('b', 0, '2026-12-22T20:00:00Z', 'skill', 'mending', 'y'),
                    ('b', 1, '2026-12-22T20:00:00Z', 'user', NULL, 'z');
             INSERT INTO requests (session_id, request_key, at, model, input_tokens, cache_read_tokens,
                                   cache_write_tokens, output_tokens)
             VALUES ('a', '1', '2026-12-22T10:00:00Z', 'opus', 1, 2, 3, 4),
                    ('b', '1', '2026-12-22T11:00:00Z', 'opus', 10, 20, 30, 40);");
        let reader = reader(log);

        // Execute
        let skills = reader.skill_uses().expect("skills");
        let tokens = reader.tokens().expect("tokens");
        let sessions = reader.sessions().expect("sessions");

        // Assert
        let aeon = work("aeon", None);
        let skills: Vec<_> = skills.iter().map(|row| (row.skill.as_deref(), &row.work, row.uses)).collect();
        assert_eq!(skills, [(Some("mending"), &aeon, 2)]);
        let [tokens] = tokens.as_slice() else { panic!("one row: {tokens:?}") };
        let sums = (tokens.requests, tokens.input, tokens.cache_read, tokens.cache_write, tokens.output);
        assert_eq!((&tokens.work, sums), (&aeon, (2, 11, 22, 33, 44)));
        let sessions: Vec<_> = sessions.iter().map(|row| (&*row.day, row.sessions)).collect();
        assert_eq!(sessions, [("2026-12-22", 2)]);
    }

    #[test]
    fn a_read_past_the_deadline_is_stopped() {
        // Setup
        let mut log = log("INSERT INTO sessions (id, harness, project, cwd) VALUES ('s', 'claude', '/p', '/p');");
        let tx = log.transaction().expect("transaction");
        for seq in 0..20_000 {
            tx.execute(
                "INSERT INTO events (session_id, seq, at, kind, tool, content)
                 VALUES ('s', ?1, '2026-12-22T10:00:00Z', 'skill', 'mending', '')",
                [seq],
            )
            .expect("event");
        }
        tx.commit().expect("commit");

        // Execute
        let stopped = MetricsReader::new(log, Instant::now(), day_of).expect("reader").skill_uses();

        // Assert
        assert!(stopped.is_err(), "{stopped:?}");
    }

    #[test]
    fn used_skills_returns_distinct_named_skills_with_readable_times_and_uses_covering_indexes() {
        // Setup
        let log = log("INSERT INTO sessions (id, harness, project, cwd) VALUES ('s', 'claude', '/p', '/p');
             INSERT INTO events (session_id, seq, at, kind, tool, content) VALUES
                 ('s', 0, '2026-12-22T10:00:00Z', 'skill', 'mending', ''),
                 ('s', 1, '2026-12-22T11:00:00Z', 'skill', 'mending', ''),
                 ('s', 2, '2026-12-22T12:00:00Z', 'skill', 'truesight', ''),
                 ('s', 3, '2026-12-22T13:00:00Z', 'skill', NULL, ''),
                 ('s', 4, '', 'skill', 'unreadable', '');");
        let reader = reader(log);

        // Execute
        let mut used = reader.used_skills().expect("used skills");
        used.sort();
        let plan = |sql: &str| {
            reader.rows(&format!("EXPLAIN QUERY PLAN {sql}"), |row| row.get::<_, String>(3)).expect("plan").join("\n")
        };
        let used_plan = plan(
            "SELECT DISTINCT e.tool FROM events e
             WHERE e.kind = 'skill' AND e.tool IS NOT NULL AND day_of(e.at) IS NOT NULL",
        );
        let tool_plan = plan(
            "WITH calls AS MATERIALIZED (
                 SELECT c.session_id, day_of(c.at) AS day, c.tool,
                        (SELECT r.outcome FROM events r
                         WHERE r.session_id = c.session_id AND r.call_id = c.call_id AND r.kind = 'tool_result'
                         ORDER BY r.outcome IS NULL, r.seq LIMIT 1) AS outcome
                 FROM events c WHERE c.kind = 'tool_call'
             )
             SELECT c.day, c.tool FROM calls c",
        );

        // Assert
        assert_eq!(used, ["mending", "truesight"]);
        assert!(used_plan.contains("COVERING INDEX idx_events_skill"), "{used_plan}");
        assert!(tool_plan.contains("COVERING INDEX idx_events_tool_call"), "{tool_plan}");
        assert!(tool_plan.contains("COVERING INDEX idx_events_tool_result"), "{tool_plan}");
        assert!(!tool_plan.contains("TEMP B-TREE FOR ORDER BY"), "{tool_plan}");
    }
}
