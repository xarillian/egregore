//! Authorizer-guarded ad-hoc SQL queries over `memory.db`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rusqlite::Connection;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::types::ValueRef;

use crate::error::Result;
use crate::mask::Masker;

const READABLE_PRAGMAS: [&str; 5] = ["data_version", "table_info", "table_xinfo", "foreign_key_list", "index_list"];

/// Result returned by [`run_query`].
#[derive(Debug, Clone, PartialEq)]
pub struct QueryResult {
    pub rows: Option<Vec<serde_json::Map<String, serde_json::Value>>>,
    pub changes: usize,
    pub wrote: bool,
}

/// Executes one authorizer-guarded SQL statement over `conn`.
///
/// Permits read queries, inserts into `facts`/`fact_sources`, and updates to `facts.superseded_by`
/// (plus FTS5 shadow triggers). Secrets are masked inside write SQL before execution.
///
/// # Errors
///
/// Returns [`crate::error::Error::Sqlite`] or [`crate::error::Error::Mask`] if preparation,
/// authorization, secret masking, or execution fails.
pub fn run_query(conn: &mut Connection, sql: &str, masker: &dyn Masker) -> Result<QueryResult> {
    conn.execute_batch("PRAGMA foreign_keys = ON")?;
    let res = run_guarded(conn, sql, masker);
    let clear_res = conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
    clear_res?;
    res
}

fn run_guarded(conn: &mut Connection, sql: &str, masker: &dyn Masker) -> Result<QueryResult> {
    let writes_flag = install_authorizer(conn)?;
    let mut effective_sql = sql.to_owned();
    let mut stmt = conn.prepare(&effective_sql)?;

    if writes_flag.load(Ordering::Relaxed) {
        let masked = masker.mask_secrets(&[effective_sql.clone()])?;
        if let Some(m) = masked.into_iter().next()
            && m != effective_sql
        {
            drop(stmt);
            effective_sql = m;
            writes_flag.store(false, Ordering::Relaxed);
            stmt = conn.prepare(&effective_sql)?;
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
    if let AuthAction::Insert { table_name } = ctx.action {
        if matches!(table_name, "facts" | "fact_sources") {
            writes.store(true, Ordering::Relaxed);
            return Authorization::Allow;
        }
        if table_name == "fact_changes" && ctx.accessor == Some("facts_changed") {
            writes.store(true, Ordering::Relaxed);
            return Authorization::Allow;
        }
    }
    if matches!(ctx.action, AuthAction::Update { table_name: "facts", column_name: "superseded_by" }) {
        writes.store(true, Ordering::Relaxed);
        return Authorization::Allow;
    }
    if writes.load(Ordering::Relaxed)
        && let AuthAction::Insert { table_name }
        | AuthAction::Update { table_name, .. }
        | AuthAction::Delete { table_name } = ctx.action
        && (table_name.starts_with("facts_fts_") || (table_name == "facts_fts" && ctx.accessor.is_some()))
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
