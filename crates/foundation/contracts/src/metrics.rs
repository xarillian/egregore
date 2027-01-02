//! The tables that a metrics query can read, and what the query and its answer hold.

use std::time::Duration;

/// How long one query may take, the copy of the tables it reads included.
pub const QUERY_TIME_LIMIT: Duration = Duration::from_secs(5);
/// How many SQLite virtual machine steps pass between two looks at the clock while a read has a deadline.
pub const STEPS_PER_CLOCK_CHECK: i32 = 10_000;

/// How many rows one answer holds at most.
pub const MAX_ROWS: usize = 2_000;

/// What a column holds when it is not `NULL`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnKind {
    Text,
    Integer,
    Real,
}

/// One column that a query can name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublishedColumn {
    pub name: &'static str,
    pub kind: ColumnKind,
}

/// One table that a query can read. `egregore.d.ts` declares the same tables with a comment on each column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublishedTable {
    pub name: &'static str,
    pub columns: &'static [PublishedColumn],
}

const fn text(name: &'static str) -> PublishedColumn {
    PublishedColumn { name, kind: ColumnKind::Text }
}

const fn integer(name: &'static str) -> PublishedColumn {
    PublishedColumn { name, kind: ColumnKind::Integer }
}

const fn real(name: &'static str) -> PublishedColumn {
    PublishedColumn { name, kind: ColumnKind::Real }
}

/// Every published table. A mod relies on these names, so a rename or a removal breaks it.
pub const PUBLISHED_TABLES: &[PublishedTable] = &[
    PublishedTable {
        name: "skill_uses",
        columns: &[
            text("day"),
            text("skill"),
            text("agent"),
            text("harness"),
            text("project"),
            text("issue"),
            integer("uses"),
        ],
    },
    PublishedTable {
        name: "tokens",
        columns: &[
            text("day"),
            text("model"),
            text("agent"),
            text("harness"),
            text("project"),
            text("issue"),
            integer("requests"),
            integer("input"),
            integer("cache_read"),
            integer("cache_write"),
            integer("output"),
        ],
    },
    PublishedTable {
        name: "sessions",
        columns: &[text("day"), text("agent"), text("harness"), text("project"), text("issue"), integer("sessions")],
    },
    PublishedTable {
        name: "tool_calls",
        columns: &[
            text("day"),
            text("tool"),
            text("agent"),
            text("harness"),
            text("project"),
            text("issue"),
            integer("calls"),
            integer("succeeded"),
            integer("failed"),
        ],
    },
    PublishedTable {
        name: "reviews",
        columns: &[
            text("day"),
            text("review"),
            text("result"),
            text("project"),
            text("issue"),
            text("pull_request"),
            integer("reviews"),
        ],
    },
    PublishedTable {
        name: "answers",
        columns: &[
            text("day"),
            text("answered_by"),
            text("answer"),
            text("project"),
            text("issue"),
            integer("answers"),
            real("minutes"),
        ],
    },
    PublishedTable {
        name: "snags",
        columns: &[text("day"), text("kind"), text("model"), text("project"), integer("snags")],
    },
    PublishedTable {
        name: "issues",
        columns: &[text("issue"), text("project"), text("title"), text("state"), text("opened"), text("closed")],
    },
    PublishedTable {
        name: "pull_requests",
        columns: &[
            text("pull_request"),
            text("issue"),
            text("project"),
            text("title"),
            text("state"),
            text("opened"),
            text("merged"),
        ],
    },
    PublishedTable {
        name: "runs",
        columns: &[
            text("issue"),
            text("pull_request"),
            text("project"),
            text("step"),
            text("harness"),
            text("model"),
            text("started"),
            text("ended"),
            text("outcome"),
        ],
    },
    PublishedTable {
        name: "step_changes",
        columns: &[text("issue"), text("project"), text("step"), text("waits_on"), text("since"), text("until")],
    },
    PublishedTable { name: "skills", columns: &[text("skill")] },
    PublishedTable { name: "usage_limits", columns: &[text("time"), text("harness"), text("resets")] },
];

/// One `select` on the published tables, and the values of its parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetricsQuery {
    pub sql: String,
    /// The value of `:since`, as `YYYY-MM-DD`.
    pub since: Option<String>,
    /// The value of `:project`: an `owner/repo`, or a value of a `project` column.
    pub project: Option<String>,
}

/// What a query returned.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricsAnswer {
    pub columns: Vec<String>,
    /// Each row holds one value per column.
    pub rows: Vec<Vec<MetricsValue>>,
    /// Whether [`MAX_ROWS`] or the size limit of one answer left rows out.
    pub cut_short: bool,
}

#[derive(Debug, Clone, PartialEq, PartialOrd)]
pub enum MetricsValue {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
}
