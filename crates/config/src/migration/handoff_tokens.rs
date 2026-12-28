//! The `handoff_max_tokens` and `handoff_warn_tokens` keys of `[archons.<name>]`, which `context_limit` replaced.

use std::iter;
use std::ops::RangeInclusive;

use egregore_contracts::ContextLimit;
use toml_edit::{DocumentMut, InlineTable, Item, Key, Value};

use super::{ConfigFile, Removal, Rewrite, rename_key_in_place};
use crate::context_limit::accepted_limits;
use crate::error::{Error, Result};
use crate::machine::DaemonConfig;

const MAX: &str = "handoff_max_tokens";
const WARN: &str = "handoff_warn_tokens";
const LIMIT: &str = "context_limit";

pub(super) const HANDOFF_TOKENS: Removal = Removal {
    file: ConfigFile::Machine,
    found: first_handoff_key,
    replacement: "set context_limit, the context tokens at which the archon hands off to a new session. \
                  handoff_warn_tokens has no replacement",
    rewrite: Rewrite::InPlace(replace_handoff_keys),
};

fn first_handoff_key(table: &toml::Table) -> Option<String> {
    table.get("archons")?.as_table()?.iter().find_map(|(name, archon)| {
        let key = [MAX, WARN].into_iter().find(|key| archon.get(key).is_some())?;
        Some(format!("archons.{name}.{key}"))
    })
}

fn replace_handoff_keys(document: &mut DocumentMut) -> Result<Vec<String>> {
    let config = loaded_without_handoff_keys(document)?;
    let mut changes = Vec::new();
    let Some(archons) = document.get_mut("archons").and_then(Item::as_table_like_mut) else {
        return Ok(changes);
    };
    for (name, archon) in archons.iter_mut() {
        let name = name.get().to_owned();
        changes.extend(replace_max(&config, &name, archon)?);
        changes.extend(delete_warn(&name, archon));
    }
    Ok(changes)
}

/// Returns the config as it loads once the old keys are gone, which tells the launches each new limit reaches.
fn loaded_without_handoff_keys(document: &DocumentMut) -> Result<DaemonConfig> {
    let mut without = document.clone();
    if let Some(archons) = without.get_mut("archons").and_then(Item::as_table_like_mut) {
        for (_, archon) in archons.iter_mut() {
            if let Some(archon) = archon.as_table_like_mut() {
                archon.remove(MAX);
                archon.remove(WARN);
            }
        }
    }
    DaemonConfig::parse(&without.to_string())
}

/// Turns `handoff_max_tokens` into `context_limit` in the same place, or deletes it when the archon sets one already.
fn replace_max(config: &DaemonConfig, name: &str, archon: &mut Item) -> Result<Option<String>> {
    let Some(table) = archon.as_table_like_mut() else {
        return Ok(None);
    };
    let Some(old) = table.get(MAX).map(|item| token_count(item, name)).transpose()? else {
        return Ok(None);
    };
    if table.contains_key(LIMIT) {
        table.remove(MAX);
        return Ok(Some(format!("Deleted [archons.{name}] {MAX} = {old}, because {LIMIT} already sets the limit.")));
    }
    rename_to_limit(archon);
    let Some((fitted, launch, accepted)) = fit(config, name, old) else {
        return Ok(Some(format!("Renamed [archons.{name}] {MAX} = {old} to {LIMIT}.")));
    };
    set_tokens(archon, fitted)?;
    Ok(Some(format!(
        "Replaced [archons.{name}] {MAX} = {old} with {LIMIT} = {fitted}, because {launch} accepts {} to {} context \
         tokens.",
        accepted.start(),
        accepted.end()
    )))
}

fn token_count(item: &Item, name: &str) -> Result<u64> {
    item.as_integer()
        .and_then(|tokens| u64::try_from(tokens).ok())
        .ok_or_else(|| Error::Config(format!("[archons.{name}] {MAX} is not a count of tokens")))
}

fn rename_to_limit(archon: &mut Item) {
    match archon {
        Item::Table(table) => rename_key_in_place(table, MAX, LIMIT),
        Item::Value(Value::InlineTable(table)) => rename_inline_key_in_place(table, MAX, LIMIT),
        Item::None | Item::Value(_) | Item::ArrayOfTables(_) => {}
    }
}

/// Renames `old_key` to `new_key` in an inline table while keeping the entry's position.
fn rename_inline_key_in_place(table: &mut InlineTable, old_key: &str, new_key: &str) {
    let names: Vec<String> = table.iter().map(|(name, _)| name.to_owned()).collect();
    // Take out and put back every entry in order, so the renamed one keeps its place.
    for name in names {
        let Some((key, value)) = table.remove_entry(&name) else {
            continue;
        };
        if name == old_key {
            let mut renamed = Key::new(new_key);
            *renamed.leaf_decor_mut() = key.leaf_decor().clone();
            table.insert_formatted(&renamed, value);
        } else {
            table.insert_formatted(&key, value);
        }
    }
}

/// Returns the accepted value nearest to `old`, with the launch whose range moved it, or `None` when every launch that
/// the archon's limit reaches accepts `old`.
///
/// pi's context windows are unknown here, so a pi model can still refuse the value when the archon wakes.
fn fit(config: &DaemonConfig, name: &str, old: u64) -> Option<(u64, String, RangeInclusive<u64>)> {
    let mut config = config.clone();
    config.archons.iter_mut().filter(|archon| archon.name == name).for_each(|archon| archon.context_limit = Some(old));
    let written = ContextLimit::Set { tokens: old, key: format!("archons.{name}.{LIMIT}") };
    let reached =
        config.archon_chain(name).into_iter().filter(|candidate| candidate.context_limit == written).map(|candidate| {
            let launch = format!("{} on {}", candidate.model, candidate.harness);
            (launch, accepted_limits(&candidate.harness, &candidate.model))
        });
    let any_harness = ("every harness".to_owned(), accepted_limits("", ""));
    let mut moved = None;
    let mut fitted = old;
    for (launch, accepted) in iter::once(any_harness).chain(reached) {
        let nearest = fitted.clamp(*accepted.start(), *accepted.end());
        if nearest != fitted {
            fitted = nearest;
            moved = Some((fitted, launch, accepted));
        }
    }
    moved
}

fn set_tokens(archon: &mut Item, tokens: u64) -> Result<()> {
    let tokens = i64::try_from(tokens).map_err(|err| Error::Config(format!("{LIMIT} {tokens}: {err}")))?;
    if let Some(value) = archon.as_table_like_mut().and_then(|table| table.get_mut(LIMIT)?.as_value_mut()) {
        let decor = value.decor().clone();
        *value = Value::from(tokens);
        *value.decor_mut() = decor;
    }
    Ok(())
}

fn delete_warn(name: &str, archon: &mut Item) -> Option<String> {
    let old = archon.as_table_like_mut()?.remove(WARN)?.into_value().ok()?.decorated("", "");
    Some(format!("Deleted [archons.{name}] {WARN} = {old}, which has no replacement."))
}
