//! The `[archons.<name>.budget]` table and its four keys, replaced by `agent_wakes_per_day` in `[archons.<name>]`.

use toml_edit::{DocumentMut, Item, TableLike, Value};

use super::{ConfigFile, Removal, Rewrite};
use crate::edit::put;
use crate::error::{Error, Result};

const BUDGET: &str = "budget";
const OLD_WAKES: &str = "max_wakes_per_day";
const NEW_WAKES: &str = "agent_wakes_per_day";
const REMOVED_KEYS: [&str; 3] = ["max_writes_per_hour", "max_turn_secs", "max_budget_usd"];

pub(super) const ARCHON_WAKES: Removal = Removal {
    file: ConfigFile::Machine,
    found: first_budget_wakes,
    replacement: "Set `agent_wakes_per_day` in `[archons.<name>]`, which limits only wakes by other agents",
    rewrite: Rewrite::InPlace(move_budget_wakes),
};

pub(super) const ARCHON_BUDGET: Removal = Removal {
    file: ConfigFile::Machine,
    found: first_removed_budget,
    replacement: "It was removed and has no replacement",
    rewrite: Rewrite::InPlace(delete_removed_budget),
};

fn first_budget_wakes(table: &toml::Table) -> Option<String> {
    table.get("archons")?.as_table()?.iter().find_map(|(name, archon)| {
        let budget = archon.get(BUDGET)?.as_table()?;
        budget.contains_key(OLD_WAKES).then(|| format!("archons.{name}.{BUDGET}.{OLD_WAKES}"))
    })
}

fn first_removed_budget(table: &toml::Table) -> Option<String> {
    table.get("archons")?.as_table()?.iter().find_map(|(name, archon)| {
        let budget = archon.get(BUDGET)?.as_table()?;
        if let Some(key) = REMOVED_KEYS.into_iter().find(|key| budget.contains_key(*key)) {
            return Some(format!("archons.{name}.{BUDGET}.{key}"));
        }
        budget.is_empty().then(|| format!("archons.{name}.{BUDGET}"))
    })
}

fn move_budget_wakes(document: &mut DocumentMut) -> Result<Vec<String>> {
    let Some(archons) = document.get_mut("archons").and_then(Item::as_table_like_mut) else {
        return Ok(Vec::new());
    };
    let mut changes = Vec::new();
    for (name, archon) in archons.iter_mut() {
        let name = name.get().to_owned();
        if let Some(change) = move_one_wakes(&name, archon)? {
            changes.push(change);
        }
        drop_empty_budget(archon);
    }
    Ok(changes)
}

fn move_one_wakes(name: &str, archon: &mut Item) -> Result<Option<String>> {
    let Some(table) = archon.as_table_like_mut() else {
        return Ok(None);
    };
    let Some(raw) = table.get(BUDGET).and_then(Item::as_table_like).and_then(|budget| budget.get(OLD_WAKES)).cloned()
    else {
        return Ok(None);
    };
    let old = raw
        .as_integer()
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| Error::Config(format!("[archons.{name}.{BUDGET}] {OLD_WAKES} is not a count of wakes")))?;
    if let Some(budget) = table.get_mut(BUDGET).and_then(Item::as_table_like_mut) {
        budget.remove(OLD_WAKES);
    }
    if table.contains_key(NEW_WAKES) {
        return Ok(Some(format!(
            "Deleted [archons.{name}.{BUDGET}] {OLD_WAKES} = {old}, because {NEW_WAKES} already sets the limit."
        )));
    }
    if let Item::Table(archon_table) = archon {
        archon_table.set_implicit(false);
    }
    put(archon, NEW_WAKES, Some(Value::from(i64::from(old))))?;
    Ok(Some(format!(
        "Moved [archons.{name}.{BUDGET}] {OLD_WAKES} = {old} to [archons.{name}] {NEW_WAKES}. \
         That number now counts only wakes by other agents."
    )))
}

fn delete_removed_budget(document: &mut DocumentMut) -> Result<Vec<String>> {
    let Some(archons) = document.get_mut("archons").and_then(Item::as_table_like_mut) else {
        return Ok(Vec::new());
    };
    let mut changes = Vec::new();
    for (name, archon) in archons.iter_mut() {
        let name = name.get().to_owned();
        let Some(table) = archon.as_table_like_mut() else {
            continue;
        };
        if let Some(budget) = table.get_mut(BUDGET).and_then(Item::as_table_like_mut) {
            for key in REMOVED_KEYS {
                if let Some(old) = budget.remove(key).and_then(|item| item.into_value().ok()) {
                    let old = old.decorated("", "");
                    changes.push(format!("Deleted [archons.{name}.{BUDGET}] {key} = {old}, which has no replacement."));
                }
            }
        }
        if drop_empty_budget(archon) {
            changes.push(format!("Deleted empty [archons.{name}.{BUDGET}]."));
        }
    }
    Ok(changes)
}

/// Removes `budget` from `archon` when it holds no remaining keys, returning whether it was removed.
fn drop_empty_budget(archon: &mut Item) -> bool {
    let is_empty = archon
        .as_table_like()
        .and_then(|table| table.get(BUDGET))
        .and_then(Item::as_table_like)
        .is_some_and(TableLike::is_empty);
    if is_empty && let Some(table) = archon.as_table_like_mut() {
        table.remove(BUDGET);
        return true;
    }
    false
}
