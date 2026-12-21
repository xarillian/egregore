//! Authorizer-guarded ad-hoc SQL queries over `memory.db` with schema hints on missing tables/columns.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use egregore_fulltext::websearch;
use rusqlite::Connection;
use rusqlite::functions::FunctionFlags;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::types::ValueRef;

use crate::error::{Error, Result};
use crate::log::table_columns;
use crate::mask::Masker;

const READABLE_PRAGMAS: [&str; 5] = ["data_version", "table_info", "table_xinfo", "foreign_key_list", "index_list"];
const CORE_TABLES: [&str; 14] = [
    "sessions",
    "events",
    "events_fts",
    "requests",
    "notes",
    "notes_fts",
    "note_sources",
    "pins",
    "accesses",
    "event_reads",
    "attention_events",
    "attention_threads",
    "salience_signals",
    "dream_runs",
];

/// Result returned by [`run_query`].
#[derive(Debug, Clone, PartialEq)]
pub struct QueryResult {
    pub rows: Option<Vec<serde_json::Map<String, serde_json::Value>>>,
    pub changes: usize,
    pub wrote: bool,
}

/// Executes one authorizer-guarded SQL statement over `conn`.
///
/// Permits read queries, inserts into `notes`/`note_sources`, and updates to `notes.superseded_by`
/// (plus FTS5 shadow triggers). Secrets are masked inside write SQL before execution. Statements can call
/// `websearch(text)`, which returns the FTS5 `MATCH` expression for a query in web-search syntax.
///
/// # Errors
///
/// Returns [`Error::Sqlite`], [`Error::Validation`], or [`Error::Mask`] if preparation,
/// authorization, secret masking, or execution fails.
pub fn run_query(conn: &mut Connection, sql: &str, masker: &dyn Masker) -> Result<QueryResult> {
    conn.execute_batch("PRAGMA foreign_keys = ON")?;
    register_websearch(conn)?;
    let res = run_guarded(conn, sql, masker);
    let clear_res = conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
    clear_res?;
    res
}

fn register_websearch(conn: &Connection) -> Result<()> {
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC | FunctionFlags::SQLITE_INNOCUOUS;
    conn.create_scalar_function("websearch", 1, flags, |ctx| Ok(websearch(&ctx.get::<String>(0)?)))?;
    Ok(())
}

fn run_guarded(conn: &mut Connection, sql: &str, masker: &dyn Masker) -> Result<QueryResult> {
    let writes_flag = install_authorizer(conn)?;
    let mut effective_sql = sql.to_owned();
    let mut stmt = match conn.prepare(&effective_sql) {
        Ok(stmt) => stmt,
        Err(err) => return Err(enrich_schema_error(conn, &err)),
    };

    if writes_flag.load(Ordering::Relaxed) {
        let masked = masker.mask_secrets(&[effective_sql.clone()])?;
        if let Some(m) = masked.into_iter().next()
            && m != effective_sql
        {
            drop(stmt);
            effective_sql = m;
            writes_flag.store(false, Ordering::Relaxed);
            stmt = match conn.prepare(&effective_sql) {
                Ok(stmt) => stmt,
                Err(err) => return Err(enrich_schema_error(conn, &err)),
            };
        }
    }

    let wrote = writes_flag.load(Ordering::Relaxed);
    let col_count = stmt.column_count();
    if col_count > 0 {
        let col_names: Vec<String> = (0..col_count).map(|i| stmt.column_name(i).unwrap_or("").to_owned()).collect();
        let mut rows_out = Vec::new();
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let mut obj = serde_json::Map::new();
            for (idx, name) in col_names.iter().enumerate() {
                let val = value_ref_to_json(row.get_ref(idx)?);
                obj.insert(name.clone(), val);
            }
            rows_out.push(obj);
        }
        return Ok(QueryResult { rows: Some(rows_out), changes: 0, wrote });
    }

    let changes = stmt.execute([])?;
    Ok(QueryResult { rows: None, changes, wrote })
}

fn enrich_schema_error(conn: &Connection, err: &rusqlite::Error) -> Error {
    let msg = err.to_string();
    if !msg.contains("no such column") && !msg.contains("no such table") {
        return Error::Sqlite(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
            Some(msg),
        ));
    }
    let mut lines = vec![msg, "Available tables and columns:".to_owned()];
    for table in CORE_TABLES {
        if let Ok(cols) = table_columns(conn, table)
            && !cols.is_empty()
        {
            lines.push(format!("  {table}({})", cols.join(", ")));
        }
    }
    lines.push("Run 'memory describe' for full DDL.".to_owned());
    Error::Validation(lines.join("\n"))
}

fn install_authorizer(conn: &mut Connection) -> Result<Arc<AtomicBool>> {
    let writes = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&writes);
    conn.authorizer(Some(move |ctx: AuthContext<'_>| authorize_action(&ctx, &flag)))?;
    Ok(writes)
}

fn authorize_action(ctx: &AuthContext<'_>, writes: &AtomicBool) -> Authorization {
    if matches!(
        ctx.action,
        AuthAction::Select | AuthAction::Read { .. } | AuthAction::Function { .. } | AuthAction::Recursive
    ) {
        return Authorization::Allow;
    }
    if let AuthAction::Pragma { pragma_name, .. } = ctx.action
        && READABLE_PRAGMAS.contains(&pragma_name)
    {
        return Authorization::Allow;
    }
    if let AuthAction::Insert { table_name } = ctx.action
        && matches!(table_name, "notes" | "note_sources")
    {
        writes.store(true, Ordering::Relaxed);
        return Authorization::Allow;
    }
    if matches!(ctx.action, AuthAction::Update { table_name: "notes", column_name: "superseded_by" }) {
        writes.store(true, Ordering::Relaxed);
        return Authorization::Allow;
    }
    if writes.load(Ordering::Relaxed)
        && let AuthAction::Insert { table_name }
        | AuthAction::Update { table_name, .. }
        | AuthAction::Delete { table_name } = ctx.action
        && (table_name.starts_with("notes_fts_") || (table_name == "notes_fts" && ctx.accessor.is_some()))
    {
        return Authorization::Allow;
    }
    Authorization::Deny
}

fn value_ref_to_json(val: ValueRef<'_>) -> serde_json::Value {
    match val {
        ValueRef::Null => serde_json::Value::Null,
        ValueRef::Integer(i) => serde_json::Value::Number(i.into()),
        ValueRef::Real(f) => serde_json::Number::from_f64(f)
            .map_or_else(|| serde_json::Value::String(f.to_string()), serde_json::Value::Number),
        ValueRef::Text(bytes) => serde_json::Value::String(String::from_utf8_lossy(bytes).into_owned()),
        ValueRef::Blob(bytes) => {
            serde_json::Value::Array(bytes.iter().map(|b| serde_json::Value::Number((*b).into())).collect())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::log::open_log;
    use crate::mask::Masker;

    use super::run_query;

    struct RedactSecretMasker;
    impl Masker for RedactSecretMasker {
        fn mask_secrets(&self, texts: &[String]) -> crate::error::Result<Vec<String>> {
            Ok(texts.iter().map(|t| t.replace("TOPSECRET", "[masked: test]")).collect())
        }
    }

    #[test]
    fn run_query_allows_reads_websearch_masked_note_inserts_and_blocks_disallowed_writes() {
        // Setup
        let mut conn = open_log(Path::new(":memory:")).expect("open");

        // Execute
        let inserted = run_query(
            &mut conn,
            "INSERT INTO notes (project, note, written_at) VALUES ('everywhere', 'token TOPSECRET here', '2026-12-19T00:00:00Z')",
            &RedactSecretMasker,
        )
        .expect("insert");
        let selected = run_query(
            &mut conn,
            "SELECT project, note, websearch('hello world') AS q, 1.5 AS r, NULL AS n, X'0102' AS b FROM notes",
            &RedactSecretMasker,
        )
        .expect("select");
        let missing_col = run_query(&mut conn, "SELECT nonexistent_col FROM notes", &RedactSecretMasker);
        let blocked_delete = run_query(&mut conn, "DELETE FROM notes", &RedactSecretMasker);

        // Assert
        assert!(inserted.wrote);
        assert_eq!(inserted.changes, 1);
        assert!(!selected.wrote);
        let rows = selected.rows.expect("rows");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get("note").and_then(serde_json::Value::as_str), Some("token [masked: test] here"));
        assert!(rows[0].get("q").and_then(serde_json::Value::as_str).is_some_and(|q| q.contains("hello")));
        assert_eq!(rows[0].get("r").and_then(serde_json::Value::as_f64), Some(1.5));
        assert_eq!(rows[0].get("n"), Some(&serde_json::Value::Null));
        assert_eq!(rows[0].get("b"), Some(&serde_json::json!([1, 2])));
        assert!(missing_col.expect_err("schema hint").to_string().contains("Available tables and columns:"));
        assert!(blocked_delete.is_err());
    }
}
