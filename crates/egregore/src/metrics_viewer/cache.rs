//! Caches populated published tables across queries and invalidates them when the backing stores or config change.

use std::collections::BTreeSet;
use std::fs::{self, Metadata};
use std::io;
use std::path::Path;
use std::sync::Arc;

use egregore_contracts::Result;
use egregore_factory_rules::daemon::DaemonConfig;
use rusqlite::{Connection, OpenFlags};

use super::names::{ProjectNames, RecordedWork};
use super::published::PublishedDatabase;

/// Tables backed solely by `memory.db`.
const MEMORY_TABLES: [&str; 4] = ["skill_uses", "tokens", "sessions", "tool_calls"];
/// Tables backed by `egregore.db` (the SQLite ledger and divining board).
const LEDGER_TABLES: [&str; 8] =
    ["reviews", "answers", "snags", "issues", "pull_requests", "runs", "step_changes", "usage_limits"];

/// Whether a backing SQLite database changed since the previous poll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StoreChange {
    Unchanged,
    Changed,
}

/// Identifies a file on disk so deleting or replacing a SQLite database invalidates its probe connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(not(unix))]
    len: u64,
    #[cfg(not(unix))]
    modified: Option<std::time::SystemTime>,
}

impl FileIdentity {
    fn of(meta: &Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            Self { dev: meta.dev(), ino: meta.ino() }
        }
        #[cfg(not(unix))]
        {
            Self { len: meta.len(), modified: meta.modified().ok() }
        }
    }
}

/// Keeps a read-only SQLite handle to detect commits from any other connection via `PRAGMA data_version`.
#[derive(Debug, Default)]
enum StoreProbe {
    #[default]
    Missing,
    Open {
        id: FileIdentity,
        conn: Connection,
        version: i64,
    },
}

impl StoreProbe {
    /// Checks whether the SQLite file at `path` was created, removed, replaced, or written to since the last poll.
    fn poll(&mut self, path: &Path) -> StoreChange {
        let meta = match fs::metadata(path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return match self {
                    Self::Missing => StoreChange::Unchanged,
                    Self::Open { .. } => {
                        *self = Self::Missing;
                        StoreChange::Changed
                    }
                };
            }
            Err(_) => {
                *self = Self::Missing;
                return StoreChange::Changed;
            }
        };
        let id = FileIdentity::of(&meta);
        if let Self::Open { id: prev_id, conn, version } = self
            && *prev_id == id
        {
            match data_version(conn) {
                Ok(current) if current == *version => return StoreChange::Unchanged,
                Ok(current) => {
                    *version = current;
                    return StoreChange::Changed;
                }
                Err(_) => {
                    *self = Self::Missing;
                    return StoreChange::Changed;
                }
            }
        }
        *self = match open_probe(path) {
            Ok((conn, version)) => Self::Open { id, conn, version },
            Err(_) => Self::Missing,
        };
        StoreChange::Changed
    }
}

fn open_probe(path: &Path) -> rusqlite::Result<(Connection, i64)> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    conn.execute_batch("PRAGMA busy_timeout = 5000;")?;
    let version = data_version(&conn)?;
    Ok((conn, version))
}

fn data_version(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("PRAGMA data_version", [], |row| row.get(0))
}

/// Persistent in-memory published tables shared across `MetricsViewer` queries until a backing source changes.
#[derive(Debug)]
pub(super) struct MetricsCache {
    pub(super) database: PublishedDatabase,
    pub(super) filled: BTreeSet<&'static str>,
    memory_probe: StoreProbe,
    ledger_probe: StoreProbe,
    config: Option<Arc<DaemonConfig>>,
    pub(super) names: ProjectNames,
    /// Distinct named skills recorded in `memory.db`, invalidated with `memory_probe`.
    pub(super) used_skills: Option<BTreeSet<String>>,
    /// The last skill set written to the `skills` table.
    pub(super) published_skills: Option<BTreeSet<String>>,
    /// Issue and pull request lookup shared by `reviews`, `answers`, and `runs`, invalidated with `ledger_probe`.
    pub(super) recorded_work: Option<RecordedWork>,
}

impl MetricsCache {
    pub(super) fn new() -> Result<Self> {
        Ok(Self {
            database: PublishedDatabase::new()?,
            filled: BTreeSet::new(),
            memory_probe: StoreProbe::Missing,
            ledger_probe: StoreProbe::Missing,
            config: None,
            names: ProjectNames::new(&[]),
            used_skills: None,
            published_skills: None,
            recorded_work: None,
        })
    }

    /// Invalidates cached tables whose config or backing SQLite store changed since the previous query.
    pub(super) fn sync(&mut self, db_path: &Path, memory_path: &Path, config: &Arc<DaemonConfig>) -> Result<()> {
        if self.config.as_ref().is_none_or(|prev| !Arc::ptr_eq(prev, config)) {
            let all: Vec<&str> = self.filled.iter().copied().collect();
            self.database.clear(&all)?;
            self.filled.clear();
            self.published_skills = None;
            self.names = ProjectNames::new(&config.projects);
            self.config = Some(Arc::clone(config));
        }
        if self.memory_probe.poll(memory_path) == StoreChange::Changed {
            self.invalidate(&MEMORY_TABLES)?;
            self.used_skills = None;
        }
        if self.ledger_probe.poll(db_path) == StoreChange::Changed {
            self.invalidate(&LEDGER_TABLES)?;
            self.recorded_work = None;
        }
        Ok(())
    }

    pub(super) fn missing_from(&self, tables: &BTreeSet<&'static str>) -> BTreeSet<&'static str> {
        tables.iter().copied().filter(|table| !self.filled.contains(table)).collect()
    }

    fn invalidate(&mut self, tables: &[&'static str]) -> Result<()> {
        let present: Vec<&str> = tables.iter().copied().filter(|table| self.filled.remove(table)).collect();
        self.database.clear(&present)
    }
}
