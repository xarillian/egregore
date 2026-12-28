//! One read-only SQL statement over the factory's database.

use std::path::Path;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};

use egregore_factory_rules::error::{Error, Result};

use super::DbResult as _;

/// The rows a statement returned, as text. A `NULL` is empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

/// A connection that cannot write to the database it reads.
#[derive(Debug)]
pub struct StateReader {
    conn: Connection,
}

impl StateReader {
    /// Opens the database at `path` without creating or migrating it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Database`] when there is no readable database at `path`.
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).db()?;
        Ok(Self { conn })
    }

    /// Runs `sql` and returns every row.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Validation`] when `sql` could write, and [`Error::Database`] when it is not one valid
    /// statement.
    pub fn query(&self, sql: &str) -> Result<Table> {
        let mut statement = self.conn.prepare(sql).db()?;
        if !statement.readonly() {
            return Err(Error::Validation("`egregore state` only reads, and this statement writes".to_owned()));
        }
        let columns: Vec<String> = statement.column_names().map(str::to_owned).collect();
        let rows = statement
            .query_map([], |row| (0..columns.len()).map(|column| row.get_ref(column).map(cell)).collect())
            .db()?
            .collect::<rusqlite::Result<_>>()
            .db()?;
        Ok(Table { columns, rows })
    }
}

fn cell(value: ValueRef<'_>) -> String {
    match value {
        ValueRef::Null => String::new(),
        ValueRef::Integer(number) => number.to_string(),
        ValueRef::Real(number) => number.to_string(),
        ValueRef::Text(text) => String::from_utf8_lossy(text).into_owned(),
        ValueRef::Blob(bytes) => format!("<{} bytes>", bytes.len()),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use egregore_factory_rules::daemon::work_state::WaitsOn;
    use egregore_factory_rules::ports::{RepoId, StateStore as _, WaitObservation};

    use super::{StateReader, Table};
    use crate::SqliteLedger;

    fn database(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("egregore-state-{name}-{}.db", std::process::id()));
        drop(std::fs::remove_file(&path));
        path
    }

    #[test]
    fn a_statement_returns_its_columns_and_rows_as_text() {
        // Setup
        let path = database("read");
        let ledger = SqliteLedger::open(&path).expect("ledger");
        let wait = WaitObservation {
            work: "#8".to_owned(),
            condition: "open_blockers".to_owned(),
            waits_on: WaitsOn::Egregore,
            reason: "blocked by #7".to_owned(),
            until: None,
        };
        ledger.observe_waits(&RepoId::parse("acme/app").expect("repo"), &[wait], 0).expect("wait");

        // Execute
        let read =
            StateReader::open(&path).and_then(|state| state.query("SELECT work, reason, NULL AS n, 2 FROM waits"));

        // Assert
        let text = |cells: [&str; 4]| cells.map(str::to_owned).to_vec();
        let expected =
            Table { columns: text(["work", "reason", "n", "2"]), rows: vec![text(["#8", "blocked by #7", "", "2"])] };
        assert_eq!(read.expect("rows"), expected);
    }

    #[test]
    fn a_write_a_second_statement_or_a_missing_database_is_refused() {
        // Setup
        let path = database("refuse");
        drop(SqliteLedger::open(&path).expect("ledger"));
        let state = StateReader::open(&path).expect("reader");

        // Execute
        let write = state.query("DELETE FROM changes");
        let two = state.query("SELECT 1; SELECT 2");
        let missing = StateReader::open(&database("missing"));

        // Assert
        assert!(write.expect_err("a write").to_string().contains("only reads"));
        assert!(two.is_err(), "{two:?}");
        assert!(missing.is_err());
    }
}
