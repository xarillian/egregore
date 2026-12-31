//! `[defaults]` of the machine config: the values a project inherits for the manifest keys it leaves out.

use std::path::Path;

use egregore_contracts::files::write_if_changed;
use serde::Deserialize;

use crate::error::{Error, Result};

use super::ProjectConfig;
use super::adversarial_review::{self, default_by};

/// Manifest tables whose values name one project's own issues and labels.
const PROJECT_TABLES: [&str; 3] = ["pickup", "tracker", "labels"];

/// Manifest keys outside every table. Each names the project's own branch, commands, or rules.
const PROJECT_KEYS: [&str; 4] = ["default_branch", "verify_cmd", "guard_cmd", "review_rules_cmd"];

/// Manifest keys, by table, that belong to one project although `[defaults]` takes the rest of the table.
pub(super) const PROJECT_TABLE_KEYS: [(&str, &str); 2] =
    [("snags", "repair_priority"), ("snags", "improvement_priority")];

/// A key that decides what the other keys of its table mean.
struct Selector {
    table: &'static str,
    key: &'static str,
    /// The value egregore gives the key when no file names it, or `None` when it then borrows another table's.
    default: Option<&'static str>,
}

const SELECTORS: [Selector; 4] = [
    Selector { table: "forge", key: "kind", default: Some("github") },
    Selector { table: "classifier", key: "backend", default: Some("jev") },
    Selector { table: "lint", key: "backend", default: None },
    Selector { table: "snags", key: "target", default: Some("tracker") },
];

/// The `[defaults.<table>]` tables of the machine config. Keeps them as written, since a project inherits only a written
/// key.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(transparent)]
pub struct ManifestDefaults(toml::Table);

impl ManifestDefaults {
    /// Writes to `path` a machine config that holds `[defaults]` and nothing else, for processes that cannot read the
    /// whole one.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when the tables do not serialize, and [`Error::Io`] when the file cannot be written.
    pub fn write(&self, path: &Path) -> Result<()> {
        let machine: toml::Table = [("defaults".to_owned(), self.0.clone().into())].into_iter().collect();
        let text =
            toml::to_string(&machine).map_err(|err| Error::Config(format!("cannot serialize [defaults]: {err}")))?;
        write_if_changed(path, &text, None)?;
        Ok(())
    }

    /// Returns whether `[defaults.<table>]` can hold `key`.
    pub(crate) fn takes(table: &str, key: &str) -> bool {
        refusal(table).is_none() && !PROJECT_TABLE_KEYS.contains(&(table, key))
    }

    /// Refuses a key that belongs to one project, and a value that the manifest would refuse.
    pub(crate) fn validate(&self) -> Result<()> {
        if let Some(refusal) = self.0.keys().find_map(|name| refusal(name)).or_else(|| self.table_key_refusal()) {
            return Err(Error::Config(refusal));
        }
        ProjectConfig::check_defaults(&self.0).map_err(|err| {
            if let Error::Config(message) = &err { Error::Config(format!("in [defaults]: {message}")) } else { err }
        })
    }

    /// Returns why the first of [`PROJECT_TABLE_KEYS`] that `[defaults]` holds cannot stand there.
    fn table_key_refusal(&self) -> Option<String> {
        PROJECT_TABLE_KEYS
            .iter()
            .find(|(table, key)| self.0.get(*table).is_some_and(|table| table.get(key).is_some()))
            .map(|(table, key)| {
                format!(
                    "[defaults.{table}] {key} is not allowed: {key} belongs to one project, so set it in that project's \
                     .agents/egregore.toml"
                )
            })
    }

    /// Returns whether `manifest` inherits the key that `path` leads to, from its table down, once it leaves that key
    /// out.
    pub(crate) fn supplies(&self, path: &[&str], manifest: &toml::Table) -> bool {
        let [table, key, below @ ..] = path else {
            return false;
        };
        let Some(defaults) = self.0.get(*table).and_then(toml::Value::as_table) else {
            return false;
        };
        let default = below.iter().try_fold(defaults.get(*key), |value, name| Some(value?.get(*name)));
        let mut own = manifest.get(*table).and_then(toml::Value::as_table).map_or_else(toml::Table::new, Clone::clone);
        own.remove(*key);
        default.flatten().is_some()
            && !selects_otherwise(table, &own, defaults)
            && (*table != adversarial_review::TABLE || inherits_of_reviewer(key, below, manifest, defaults))
    }

    /// Returns `manifest` with each key it inherits added to it, at every depth. A manifest that names another value
    /// for a table's selecting key inherits nothing of that table, since the other keys were chosen for the default's
    /// value.
    pub(super) fn under(&self, mut manifest: toml::Table) -> toml::Table {
        for (name, defaults) in &self.0 {
            let Some(defaults) = defaults.as_table().filter(|defaults| !defaults.is_empty()) else {
                continue;
            };
            let own = manifest.entry(name.clone()).or_insert_with(|| toml::Table::new().into());
            if let toml::Value::Table(own) = own
                && !selects_otherwise(name, own, defaults)
            {
                if name == adversarial_review::TABLE {
                    add_left_out(own, &without_another_reviewers_keys(own, defaults));
                } else {
                    add_left_out(own, defaults);
                }
            }
        }
        manifest
    }
}

/// Adds to `own` the keys of `defaults` that it leaves out. A table that both hold is merged key by key.
fn add_left_out(own: &mut toml::Table, defaults: &toml::Table) {
    for (key, default) in defaults {
        match (own.get_mut(key), default) {
            (None, default) => {
                own.insert(key.clone(), default.clone());
            }
            (Some(toml::Value::Table(own)), toml::Value::Table(defaults)) => add_left_out(own, defaults),
            (Some(_), _) => {}
        }
    }
}

/// Returns whether `manifest` inherits the key `below` of `[adversarial_review.<author>]` once it leaves that key out.
fn inherits_of_reviewer(author: &str, below: &[&str], manifest: &toml::Table, defaults: &toml::Table) -> bool {
    let table = |tables: &toml::Table| tables.get(author).and_then(toml::Value::as_table).cloned().unwrap_or_default();
    let [key] = below else {
        return true;
    };
    let mut own =
        manifest.get(adversarial_review::TABLE).and_then(toml::Value::as_table).map_or_else(toml::Table::new, table);
    own.remove(*key);
    is_for_the_same_reviewer(author, key, &own, &table(defaults))
}

/// Returns `defaults`, those of `[adversarial_review]`, without the keys of a reviewer that `own` replaces.
fn without_another_reviewers_keys(own: &toml::Table, defaults: &toml::Table) -> toml::Table {
    let mut inherited = defaults.clone();
    for (author, reviewer) in &mut inherited {
        if let (Some(own), Some(reviewer)) = (own.get(author).and_then(toml::Value::as_table), reviewer.as_table_mut())
        {
            let written = reviewer.clone();
            reviewer.retain(|key, _| is_for_the_same_reviewer(author, key, own, &written));
        }
    }
    inherited
}

/// Returns whether `key` of `defaults` still applies beside `own`, both tables `[adversarial_review.<author>]`. A model
/// belongs to the harness it was chosen for, and `random` takes no model.
fn is_for_the_same_reviewer(author: &str, key: &str, own: &toml::Table, defaults: &toml::Table) -> bool {
    let by = |table: &toml::Table| table.get(adversarial_review::BY).and_then(toml::Value::as_str).map(str::to_owned);
    match key {
        adversarial_review::MODEL => {
            let chosen_for = by(defaults).unwrap_or_else(|| default_by(author).to_owned());
            by(own).is_none_or(|named| named == chosen_for)
        }
        adversarial_review::BY => {
            !own.contains_key(adversarial_review::MODEL) || by(defaults).as_deref() != Some(adversarial_review::RANDOM)
        }
        _ => true,
    }
}

/// Returns why `[defaults]` cannot hold `name`, or `None` when the manifest's rules decide.
pub(super) fn refusal(name: &str) -> Option<String> {
    if name == "agents" {
        return Some(
            "[defaults.agents] is not allowed: [agents.<role>] in the machine config already adds its skills, \
             instruction files, and MCP servers to every project's"
                .to_owned(),
        );
    }
    if PROJECT_TABLES.contains(&name) {
        return Some(format!(
            "[defaults.{name}] is not allowed: [{name}] belongs to one project, so set it in that project's \
             .agents/egregore.toml"
        ));
    }
    PROJECT_KEYS.contains(&name).then(|| {
        format!(
            "defaults.{name} is not allowed: {name} belongs to one project, so set it in that project's \
             .agents/egregore.toml"
        )
    })
}

/// Returns whether `own`, the manifest's table `name`, names a selecting value other than the one `defaults` go with.
fn selects_otherwise(name: &str, own: &toml::Table, defaults: &toml::Table) -> bool {
    SELECTORS.iter().filter(|selector| selector.table == name).any(|selector| {
        let chosen_for = defaults.get(selector.key).and_then(toml::Value::as_str).or(selector.default);
        chosen_for.is_some_and(|chosen| own.get(selector.key).is_some_and(|named| named.as_str() != Some(chosen)))
    })
}

#[cfg(test)]
mod tests;
