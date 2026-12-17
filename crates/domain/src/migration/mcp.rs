//! `exclude_mcp_servers` in `[agents.<role>]`, which an allowlist replaced: a role gets no MCP server unless its tables
//! name it.

use toml_edit::{DocumentMut, Item};

use super::{ConfigFile, Removal, Rewrite};
use crate::error::Result;

const KEY: &str = "exclude_mcp_servers";

const REPLACEMENT: &str =
    "roles get no MCP server unless [agents.<role>] user_mcp_servers or mcp_servers names it, so delete it";

pub(super) const EXCLUDE_MCP_SERVERS_MACHINE: Removal = Removal {
    file: ConfigFile::Machine,
    found: first_exclusion,
    replacement: REPLACEMENT,
    rewrite: Rewrite::InPlace(delete_exclusions),
};

pub(super) const EXCLUDE_MCP_SERVERS_MANIFEST: Removal = Removal {
    file: ConfigFile::Manifest,
    found: first_exclusion,
    replacement: REPLACEMENT,
    rewrite: Rewrite::InPlace(delete_exclusions),
};

fn first_exclusion(table: &toml::Table) -> Option<String> {
    let roles = table.get("agents")?.as_table()?;
    roles.iter().find_map(|(role, declared)| declared.get(KEY).map(|_| format!("[agents.{role}] {KEY}")))
}

/// Deletes `exclude_mcp_servers` from every role table, then drops the tables that deleting emptied.
fn delete_exclusions(document: &mut DocumentMut) -> Result<Vec<String>> {
    let Some(roles) = document.get_mut("agents").and_then(Item::as_table_like_mut) else {
        return Ok(Vec::new());
    };
    let mut changes = Vec::new();
    let mut emptied = Vec::new();
    for (role, declared) in roles.iter_mut() {
        let Some(declared) = declared.as_table_like_mut() else {
            continue;
        };
        if declared.remove(KEY).is_none() {
            continue;
        }
        changes.push(format!(
            "Deleted [agents.{}] {KEY}, because a role now gets only the MCP servers its tables name.",
            role.get()
        ));
        if declared.is_empty() {
            emptied.push(role.get().to_owned());
        }
    }
    for role in emptied {
        roles.remove(&role);
    }
    Ok(changes)
}
