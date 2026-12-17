//! `exclude_mcp_servers` in `[agents.<role>]`, which an allowlist replaced: a role gets no MCP server unless its tables
//! name it.

use toml_edit::{DocumentMut, TableLike};

use super::agents::rewrite_roles;
use super::{ConfigFile, Removal, Rewrite};
use crate::error::Result;

const KEY: &str = "exclude_mcp_servers";

pub(super) const EXCLUDE_MCP_SERVERS_MACHINE: Removal = exclusion(ConfigFile::Machine);
pub(super) const EXCLUDE_MCP_SERVERS_MANIFEST: Removal = exclusion(ConfigFile::Manifest);

const fn exclusion(file: ConfigFile) -> Removal {
    Removal {
        file,
        found: first_exclusion,
        replacement: "roles get no MCP server unless [agents.<role>] user_mcp_servers or mcp_servers names it, so \
                      delete it",
        rewrite: Rewrite::InPlace(delete_exclusions),
    }
}

fn first_exclusion(table: &toml::Table) -> Option<String> {
    let roles = table.get("agents")?.as_table()?;
    roles.iter().find_map(|(role, declared)| declared.get(KEY).map(|_| format!("[agents.{role}] {KEY}")))
}

/// Deletes `exclude_mcp_servers` from every role table.
fn delete_exclusions(document: &mut DocumentMut) -> Result<Vec<String>> {
    Ok(rewrite_roles(document, delete_exclusion))
}

fn delete_exclusion(role: &str, declared: &mut dyn TableLike) -> Vec<String> {
    declared
        .remove(KEY)
        .map(|_| {
            format!("Deleted [agents.{role}] {KEY}, because a role now gets only the MCP servers its tables name.")
        })
        .into_iter()
        .collect()
}
