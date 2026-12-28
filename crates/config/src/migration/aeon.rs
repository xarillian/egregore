//! Migration rewrites from `demiurge` to `aeon` in the machine config and project manifest.
//!
//! Also migrates the previously removed `[demiurge].harness` and `[demiurge.models]` keys into
//! `[[role_slots]]` entries with `role = "aeon"`.

use std::collections::BTreeMap;

use serde::Deserialize;
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, Value, value};

use super::{ConfigFile, Removal, Rewrite, has_nested};
use crate::aeon::AeonModelCandidate;
use crate::error::{Error, Result};

pub(super) const HARNESS_AND_MODELS: Removal = Removal {
    file: ConfigFile::Machine,
    found: |table| has_demiurge_models(table).then(|| "[demiurge].harness and [demiurge.models]".to_owned()),
    replacement: "list the aeon's harness and model as [[role_slots]] entries with role = \"aeon\"",
    rewrite: Rewrite::InPlace(move_chain_to_role_slots),
};

pub(super) const TABLE: Removal = Removal {
    file: ConfigFile::Machine,
    found: |table| table.contains_key("demiurge").then(|| "[demiurge]".to_owned()),
    replacement: "the table is now [aeon]",
    rewrite: Rewrite::InPlace(rename_table),
};

pub(super) const SHOW: Removal = Removal {
    file: ConfigFile::Machine,
    found: find_legacy_show,
    replacement: "set show = \"aeon\"",
    rewrite: Rewrite::InPlace(rename_show),
};

pub(super) const INTERFACE_SETTINGS: Removal = Removal {
    file: ConfigFile::Machine,
    found: find_aeon_interface_settings,
    replacement: "move `show` and `interface_mode` to `[interface]`",
    rewrite: Rewrite::InPlace(move_interface_settings),
};

pub(super) const ROLE_SLOTS: Removal = Removal {
    file: ConfigFile::Machine,
    found: |table| has_legacy_role_slot(table).then(|| "[[role_slots]] with role = \"demiurge\"".to_owned()),
    replacement: "set role = \"aeon\"",
    rewrite: Rewrite::InPlace(rename_role_slots),
};

pub(super) const AGENTS_MACHINE: Removal = agents_removal(ConfigFile::Machine);
pub(super) const AGENTS_MANIFEST: Removal = agents_removal(ConfigFile::Manifest);

const fn agents_removal(file: ConfigFile) -> Removal {
    Removal {
        file,
        found: |table| has_nested(table, "agents", "demiurge").then(|| "[agents.demiurge]".to_owned()),
        replacement: "the role table is now [agents.aeon]",
        rewrite: Rewrite::InPlace(rename_agents_demiurge),
    }
}

/// The parts of the old machine config that decided the aeon's chain.
#[derive(Debug, Deserialize)]
struct OldMachine {
    demiurge: Option<OldDemiurge>,
    #[serde(default)]
    role_slots: Vec<OldRoleSlot>,
}

#[derive(Debug, Deserialize)]
struct OldDemiurge {
    harness: Option<String>,
    #[serde(default)]
    models: BTreeMap<String, Vec<OldModel>>,
}

#[derive(Debug, Deserialize)]
struct OldRoleSlot {
    role: String,
}

/// A `[demiurge.models]` entry: a model name, or `{ model, mode }`.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum OldModel {
    Name(String),
    Detailed {
        model: String,
        #[serde(default)]
        mode: Option<String>,
    },
}

fn has_demiurge_models(table: &toml::Table) -> bool {
    has_nested(table, "demiurge", "harness") || has_nested(table, "demiurge", "models")
}

fn find_legacy_show(table: &toml::Table) -> Option<String> {
    for section in ["aeon", "demiurge"] {
        if table.get(section).and_then(toml::Value::as_table).and_then(|t| t.get("show")).and_then(toml::Value::as_str)
            == Some("demiurge")
        {
            return Some(format!("[{section}] show = \"demiurge\""));
        }
    }
    None
}

fn find_aeon_interface_settings(table: &toml::Table) -> Option<String> {
    let aeon = table.get("aeon").and_then(toml::Value::as_table)?;
    for key in ["show", "interface_mode"] {
        if aeon.contains_key(key) {
            return Some(format!("[aeon].{key}"));
        }
    }
    None
}

/// Moves `show` and `interface_mode` from `[aeon]` into `[interface]`, keeping `[aeon]` even if bare.
fn move_interface_settings(document: &mut DocumentMut) -> Result<Vec<String>> {
    let mut moved: Vec<(&str, Item)> = Vec::new();
    if let Some(aeon) = document.get_mut("aeon").and_then(Item::as_table_mut) {
        for key in ["show", "interface_mode"] {
            if let Some(item) = aeon.remove(key) {
                moved.push((key, item));
            }
        }
        // Keep a bare [aeon] header, since the table alone turns the aeon on.
        aeon.set_implicit(false);
    }
    if moved.is_empty() {
        return Ok(Vec::new());
    }
    let interface =
        document.entry("interface").or_insert_with(|| Item::Table(Table::new())).as_table_mut().ok_or_else(|| {
            Error::Config("[interface] is not a table, so [aeon] settings cannot move into it".to_owned())
        })?;
    interface.set_implicit(false);
    let mut changes = Vec::new();
    for (key, item) in moved {
        if interface.contains_key(key) {
            return Err(Error::Config(format!(
                "both [aeon].{key} and [interface].{key} exist in the machine config. Remove [aeon].{key} by hand"
            )));
        }
        interface.insert(key, item);
        changes.push(format!("Moved [aeon].{key} to [interface].{key}."));
    }
    Ok(changes)
}

fn has_legacy_role_slot(table: &toml::Table) -> bool {
    table.get("role_slots").and_then(toml::Value::as_array).is_some_and(|slots| {
        slots.iter().any(|slot| slot.get("role").and_then(toml::Value::as_str) == Some("demiurge"))
    })
}

/// Renames top-level `[demiurge]` to `[aeon]` in place, preserving comments and position.
fn rename_table(document: &mut DocumentMut) -> Result<Vec<String>> {
    if document.contains_key("aeon") {
        return Err(Error::Config(
            "both [demiurge] and [aeon] exist in the machine config. Remove [demiurge] by hand".to_owned(),
        ));
    }
    let Some(table) = document.as_table_mut().get_mut("demiurge") else {
        return Ok(Vec::new());
    };
    if let Some(t) = table.as_table_mut() {
        // Keep a bare [aeon] header, since the table alone turns the aeon on.
        t.set_implicit(false);
    }
    rename_key_in_place(document.as_table_mut(), "demiurge", "aeon");
    Ok(vec!["Renamed [demiurge] to [aeon].".to_owned()])
}

/// Replaces `show = "demiurge"` with `show = "aeon"` under `[aeon]` (or `[demiurge]` if still present).
fn rename_show(document: &mut DocumentMut) -> Result<Vec<String>> {
    let mut changes = Vec::new();
    for section in ["aeon", "demiurge"] {
        if let Some(table) = document.get_mut(section).and_then(Item::as_table_like_mut)
            && let Some(show) = table.get_mut("show").and_then(Item::as_value_mut)
            && show.as_str() == Some("demiurge")
        {
            set_preserving_decor(show, "aeon");
            changes.push(format!("Changed [{section}] show from \"demiurge\" to \"aeon\"."));
        }
    }
    Ok(changes)
}

/// Updates every `role_slots` entry with `role = "demiurge"` to `role = "aeon"`.
fn rename_role_slots(document: &mut DocumentMut) -> Result<Vec<String>> {
    let mut changes = Vec::new();
    let Some(item) = document.get_mut("role_slots") else {
        return Ok(changes);
    };
    match item {
        Item::ArrayOfTables(tables) => {
            for table in tables.iter_mut() {
                if let Some(role) = table.get_mut("role").and_then(Item::as_value_mut)
                    && role.as_str() == Some("demiurge")
                {
                    set_preserving_decor(role, "aeon");
                    changes.push("Changed [[role_slots]] role from \"demiurge\" to \"aeon\".".to_owned());
                }
            }
        }
        Item::Value(Value::Array(array)) => {
            for entry in array.iter_mut() {
                if let Some(table) = entry.as_inline_table_mut()
                    && let Some(role) = table.get_mut("role")
                    && role.as_str() == Some("demiurge")
                {
                    set_preserving_decor(role, "aeon");
                    changes.push("Changed [[role_slots]] role from \"demiurge\" to \"aeon\".".to_owned());
                }
            }
        }
        Item::None | Item::Value(_) | Item::Table(_) => {}
    }
    Ok(changes)
}

/// Renames `[agents.demiurge]` to `[agents.aeon]` in place, preserving nested tables and comments.
fn rename_agents_demiurge(document: &mut DocumentMut) -> Result<Vec<String>> {
    let Some(agents) = document.get_mut("agents").and_then(Item::as_table_mut) else {
        return Ok(Vec::new());
    };
    if agents.contains_key("aeon") {
        return Err(Error::Config(
            "both [agents.demiurge] and [agents.aeon] exist. Remove [agents.demiurge] by hand".to_owned(),
        ));
    }
    if !agents.contains_key("demiurge") {
        return Ok(Vec::new());
    }
    rename_key_in_place(agents, "demiurge", "aeon");
    Ok(vec!["Renamed [agents.demiurge] to [agents.aeon].".to_owned()])
}

/// Renames `old_key` to `new_key` in `table` while keeping the entry's position and comments intact.
fn rename_key_in_place(table: &mut Table, old_key: &str, new_key: &str) {
    let entries: Vec<(String, toml_edit::Key, Item)> = table
        .iter()
        .map(|(k, v)| {
            let key = table.key(k).cloned().unwrap_or_else(|| toml_edit::Key::new(k));
            (k.to_owned(), key, v.clone())
        })
        .collect();
    let mut rebuilt = Table::new();
    rebuilt.set_implicit(table.is_implicit());
    rebuilt.set_dotted(table.is_dotted());
    *rebuilt.decor_mut() = table.decor().clone();
    for (name, old_k, item) in entries {
        if name == old_key {
            let mut renamed = toml_edit::Key::new(new_key);
            *renamed.leaf_decor_mut() = old_k.leaf_decor().clone();
            rebuilt.insert_formatted(&renamed, item);
        } else {
            rebuilt.insert_formatted(&old_k, item);
        }
    }
    *table = rebuilt;
}

/// Replaces `value` with the string `new_value`, keeping the comments and spacing around it.
fn set_preserving_decor(value: &mut Value, new_value: &str) {
    let decor = value.decor().clone();
    *value = Value::from(new_value);
    *value.decor_mut() = decor;
}

/// Replaces `[demiurge].harness` and `[demiurge.models]` with one `[[role_slots]]` entry per model of the chain they
/// chose, in order, each open in both windows. Entries already present win.
fn move_chain_to_role_slots(document: &mut DocumentMut) -> Result<Vec<String>> {
    let old: OldMachine = toml::from_str(&document.to_string())
        .map_err(|err| Error::Config(format!("cannot read [demiurge] to migrate it: {err}")))?;
    let Some(demiurge) = old.demiurge else {
        return Ok(Vec::new());
    };
    if let Some(table) = document.get_mut("demiurge").and_then(Item::as_table_mut) {
        table.remove("harness");
        table.remove("models");
        // Keep a bare [demiurge] header, since the table alone turns the aeon on.
        table.set_implicit(false);
    }
    if old.role_slots.iter().any(|slot| slot.role == "aeon" || slot.role == "demiurge") {
        return Ok(vec![
            "Deleted [demiurge].harness and [demiurge.models], because aeon entries in [[role_slots]] already set the \
             chain."
                .to_owned(),
        ]);
    }
    let chain = old_chain(&demiurge)?;
    let listed = listed_harnesses(document);
    if !chain.iter().any(|candidate| listed.contains(&candidate.harness)) {
        return Err(no_listed_harness(&chain));
    }
    let mut changes = Vec::new();
    let mut entries = Vec::new();
    for candidate in chain {
        if listed.contains(&candidate.harness) {
            changes.push(format!(
                "Moved {} from [demiurge] to a [[role_slots]] entry with role = \"aeon\".",
                label(&candidate)
            ));
            entries.push(role_slot(&candidate));
        } else {
            changes.push(format!(
                "Dropped {} from the aeon chain, because no [harnesses.{}] table lists its harness.",
                label(&candidate),
                candidate.harness
            ));
        }
    }
    append_role_slots(document, entries)?;
    Ok(changes)
}

/// Resolves the chain the old keys chose: the named harness's models, or Antigravity's and then Claude's.
fn old_chain(demiurge: &OldDemiurge) -> Result<Vec<AeonModelCandidate>> {
    let Some(raw) = demiurge.harness.as_deref() else {
        let mut chain = harness_chain(demiurge, "antigravity", &["gemini-pro-orchestrator-neon"]);
        chain.extend(harness_chain(demiurge, "claude", &["fable", "opus"]));
        return Ok(chain);
    };
    let harness = raw.trim();
    let defaults: &[&str] = match harness {
        "claude" => &["fable", "opus"],
        "antigravity" => &["gemini-pro-orchestrator-neon"],
        _ => &[],
    };
    let chain = harness_chain(demiurge, harness, defaults);
    if chain.is_empty() {
        return Err(Error::Config(format!(
            "[demiurge] selects harness `{harness}` without models, so there is no chain to migrate"
        )));
    }
    Ok(chain)
}

fn harness_chain(demiurge: &OldDemiurge, harness: &str, defaults: &[&str]) -> Vec<AeonModelCandidate> {
    let candidate = |model: &str, mode: Option<&str>| AeonModelCandidate {
        harness: harness.to_owned(),
        model: model.trim().to_owned(),
        mode: mode.map(str::trim).filter(|mode| !mode.is_empty()).map(str::to_owned),
    };
    match demiurge.models.get(harness) {
        Some(models) => models
            .iter()
            .map(|entry| match entry {
                OldModel::Name(model) => candidate(model, None),
                OldModel::Detailed { model, mode } => candidate(model, mode.as_deref()),
            })
            .collect(),
        None => defaults.iter().map(|model| candidate(model, None)).collect(),
    }
}

/// Refuses a chain whose every model runs on a harness the file does not list, since dropping them all would leave
/// the aeon on the default chain.
fn no_listed_harness(chain: &[AeonModelCandidate]) -> Error {
    let models: Vec<String> = chain.iter().map(label).collect();
    Error::Config(format!(
        "no model of the aeon chain ({}) runs on a harness that a [harnesses.<name>] table lists. Add a table for one \
         of those harnesses, or give the aeon [[role_slots]] entries with role = \"aeon\", then run `egregore config \
         migrate` again",
        models.join(", ")
    ))
}

fn label(candidate: &AeonModelCandidate) -> String {
    format!("{}/{}", candidate.harness, candidate.model)
}

fn listed_harnesses(document: &DocumentMut) -> Vec<String> {
    let Some(harnesses) = document.get("harnesses").and_then(Item::as_table_like) else {
        return Vec::new();
    };
    harnesses.iter().map(|(name, _)| name.to_owned()).collect()
}

fn role_slot(candidate: &AeonModelCandidate) -> Table {
    let mut entry = Table::new();
    entry.insert("role", value("aeon"));
    entry.insert("harness", value(candidate.harness.as_str()));
    entry.insert("model", value(candidate.model.as_str()));
    if let Some(mode) = &candidate.mode {
        entry.insert("mode", value(mode.as_str()));
    }
    entry.insert("daytime_slots", value(1));
    entry.insert("nighttime_slots", value(1));
    entry
}

fn append_role_slots(document: &mut DocumentMut, entries: Vec<Table>) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    let slots = document
        .entry("role_slots")
        .or_insert_with(|| Item::ArrayOfTables(ArrayOfTables::new()))
        .as_array_of_tables_mut()
        .ok_or_else(|| {
            Error::Config("role_slots is not a list of tables, so the aeon chain cannot join it".to_owned())
        })?;
    for entry in entries {
        slots.push(entry);
    }
    Ok(())
}
