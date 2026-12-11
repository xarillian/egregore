//! The removed `[demiurge].harness` and `[demiurge.models]`, which `[[role_slots]]` entries with `role = "demiurge"`
//! replace.

use std::collections::BTreeMap;

use serde::Deserialize;
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, value};

use super::{ConfigFile, Removal, Rewrite, has_nested};
use crate::demiurge::DemiurgeModelCandidate;
use crate::error::{Error, Result};

pub(super) const HARNESS_AND_MODELS: Removal = Removal {
    file: ConfigFile::Machine,
    found: |table| has_demiurge_models(table).then(|| "[demiurge].harness and [demiurge.models]".to_owned()),
    replacement: "list the demiurge's harness and model as [[role_slots]] entries with role = \"demiurge\"",
    rewrite: Rewrite::InPlace(move_chain_to_role_slots),
};

/// The parts of the old machine config that decided the demiurge's chain.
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
        // Keep a bare [demiurge] header, since the table alone turns the demiurge on.
        table.set_implicit(false);
    }
    if old.role_slots.iter().any(|slot| slot.role == "demiurge") {
        return Ok(vec![
            "Deleted [demiurge].harness and [demiurge.models], because demiurge entries in [[role_slots]] already set \
             the chain."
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
                "Moved {} from [demiurge] to a [[role_slots]] entry with role = \"demiurge\".",
                label(&candidate)
            ));
            entries.push(role_slot(&candidate));
        } else {
            changes.push(format!(
                "Dropped {} from the demiurge chain, because no [harnesses.{}] table lists its harness.",
                label(&candidate),
                candidate.harness
            ));
        }
    }
    append_role_slots(document, entries)?;
    Ok(changes)
}

/// Resolves the chain the old keys chose: the named harness's models, or Antigravity's and then Claude's.
fn old_chain(demiurge: &OldDemiurge) -> Result<Vec<DemiurgeModelCandidate>> {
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

fn harness_chain(demiurge: &OldDemiurge, harness: &str, defaults: &[&str]) -> Vec<DemiurgeModelCandidate> {
    let candidate = |model: &str, mode: Option<&str>| DemiurgeModelCandidate {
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
/// the demiurge on the default chain.
fn no_listed_harness(chain: &[DemiurgeModelCandidate]) -> Error {
    let models: Vec<String> = chain.iter().map(label).collect();
    Error::Config(format!(
        "no model of the demiurge chain ({}) runs on a harness that a [harnesses.<name>] table lists. Add a table for \
         one of those harnesses, or give the demiurge [[role_slots]] entries with role = \"demiurge\", then run \
         `egregore config migrate` again",
        models.join(", ")
    ))
}

fn label(candidate: &DemiurgeModelCandidate) -> String {
    format!("{}/{}", candidate.harness, candidate.model)
}

fn listed_harnesses(document: &DocumentMut) -> Vec<String> {
    let Some(harnesses) = document.get("harnesses").and_then(Item::as_table_like) else {
        return Vec::new();
    };
    harnesses.iter().map(|(name, _)| name.to_owned()).collect()
}

fn role_slot(candidate: &DemiurgeModelCandidate) -> Table {
    let mut entry = Table::new();
    entry.insert("role", value("demiurge"));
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
            Error::Config("role_slots is not a list of tables, so the demiurge chain cannot join it".to_owned())
        })?;
    for entry in entries {
        slots.push(entry);
    }
    Ok(())
}
