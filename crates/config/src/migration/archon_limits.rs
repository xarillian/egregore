//! The keys that `[archons.<name>]` no longer has: limits as systemd values, which are now shares of the machine, and how
//! long the daemon kept a resting archon's process, which now lives in a terminal that stays open.

use toml_edit::{DocumentMut, Item, TableLike};

use super::{ConfigFile, Removal, Rewrite};
use crate::error::Result;

/// Each removed key, with the key that replaced it and what that one limits.
const REMOVED: [(&str, Option<(&str, &str)>); 4] = [
    ("memory_max", Some(("memory_share", "memory"))),
    ("cpu_quota", Some(("cpu_share", "CPU"))),
    ("tasks_max", None),
    ("idle_ttl_secs", None),
];

pub(super) const ARCHON_LIMITS: Removal = Removal {
    file: ConfigFile::Machine,
    found: first_removed_limit,
    replacement: "set memory_share or cpu_share, which are parts of the whole machine. tasks_max and \
                  idle_ttl_secs have no replacement",
    rewrite: Rewrite::InPlace(delete_limits),
};

fn first_removed_limit(table: &toml::Table) -> Option<String> {
    table.get("archons")?.as_table()?.iter().find_map(|(name, archon)| {
        let (key, _) = REMOVED.iter().find(|(key, _)| archon.get(key).is_some())?;
        Some(format!("archons.{name}.{key}"))
    })
}

// A value is not converted, since `"4G"` is a share only of one machine's memory.
fn delete_limits(document: &mut DocumentMut) -> Result<Vec<String>> {
    let Some(archons) = document.get_mut("archons").and_then(Item::as_table_like_mut) else {
        return Ok(Vec::new());
    };
    let mut changes = Vec::new();
    for (name, archon) in archons.iter_mut() {
        if let Some(archon) = archon.as_table_like_mut() {
            changes.extend(delete_from(name.get(), archon, &REMOVED));
        }
    }
    Ok(changes)
}

/// Removes each key of `removed` from `[archons.<name>]`, and says which key sets the same limit, if one does.
pub(super) fn delete_from(
    name: &str,
    archon: &mut dyn TableLike,
    removed: &[(&str, Option<(&str, &str)>)],
) -> Vec<String> {
    let delete = |(key, replacement): &(&str, Option<(&str, &str)>)| {
        let old = archon.remove(key)?.into_value().ok()?.decorated("", "");
        let deleted = format!("Deleted [archons.{name}] {key} = {old}");
        Some(match replacement {
            Some((share, limited)) => format!(
                "{deleted}. Set {share} to give {name} a {limited} limit of its own, because until then only the \
                 shared limit applies to it."
            ),
            None => format!("{deleted}, which has no replacement."),
        })
    };
    removed.iter().filter_map(delete).collect()
}
