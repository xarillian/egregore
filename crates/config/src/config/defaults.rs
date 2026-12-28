//! `[defaults]` of the machine config: the values a project inherits for the manifest keys it leaves out.

use std::fs;
use std::io;
use std::path::Path;

use egregore_contracts::files::write_if_changed;
use serde::Deserialize;

use crate::error::{Error, Result};

use super::ProjectConfig;

/// Manifest tables whose values name one project's own issues and labels.
const PROJECT_TABLES: [&str; 3] = ["pickup", "tracker", "labels"];

/// Manifest keys outside every table. Each names the project's own branch, commands, or rules.
const PROJECT_KEYS: [&str; 4] = ["default_branch", "verify_cmd", "guard_cmd", "review_rules_cmd"];

/// A key that decides what the other keys of its table mean.
struct Selector {
    table: &'static str,
    key: &'static str,
    /// The value egregore gives the key when no file names it.
    default: &'static str,
}

const SELECTORS: [Selector; 3] = [
    Selector { table: "forge", key: "kind", default: "github" },
    Selector { table: "classifier", key: "backend", default: "jev" },
    Selector { table: "snags", key: "target", default: "tracker" },
];

/// The `[defaults.<table>]` tables of the machine config. Keeps them as written, since a project inherits only a written
/// key.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(transparent)]
pub struct ManifestDefaults(toml::Table);

impl ManifestDefaults {
    /// Returns whether no project inherits anything.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Reads the file that [`Self::write`] wrote at `path`. A missing file holds no defaults.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when the file cannot be read or holds a value a manifest would refuse.
    pub fn load_if_present(path: &Path) -> Result<Self> {
        let unreadable = |err: String| Error::Config(format!("failed to read {}: {err}", path.display()));
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(unreadable(err.to_string())),
        };
        let defaults = Self(toml::from_str(&text).map_err(|err| unreadable(err.to_string()))?);
        defaults.validate()?;
        Ok(defaults)
    }

    /// Writes the tables, and nothing else of the machine config, to `path`, for processes that cannot read that config.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when the tables do not serialize, and [`Error::Io`] when the file cannot be written.
    pub fn write(&self, path: &Path) -> Result<()> {
        let text =
            toml::to_string(&self.0).map_err(|err| Error::Config(format!("cannot serialize [defaults]: {err}")))?;
        write_if_changed(path, &text, None)?;
        Ok(())
    }

    /// Refuses a key that belongs to one project, and a value that the manifest would refuse.
    pub(crate) fn validate(&self) -> Result<()> {
        if let Some(refusal) = self.0.keys().find_map(|name| refusal(name)) {
            return Err(Error::Config(refusal));
        }
        ProjectConfig::check_defaults(&self.0).map_err(|err| {
            if let Error::Config(message) = &err { Error::Config(format!("in [defaults]: {message}")) } else { err }
        })
    }

    /// Returns the keys that `manifest` inherits, by table. A manifest that names another value for a table's selecting
    /// key inherits nothing of that table, since the other keys were chosen for the default's value.
    pub(crate) fn inherited_by(&self, manifest: &toml::Table) -> toml::Table {
        self.0
            .iter()
            .filter_map(|(name, defaults)| {
                let defaults = defaults.as_table()?;
                let own = manifest.get(name).and_then(toml::Value::as_table);
                if own.is_some_and(|own| selects_otherwise(name, own, defaults)) {
                    return None;
                }
                let inherited: toml::Table = defaults
                    .iter()
                    .filter(|(key, _)| own.is_none_or(|own| !own.contains_key(key.as_str())))
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect();
                (!inherited.is_empty()).then(|| (name.clone(), inherited.into()))
            })
            .collect()
    }

    /// Returns whether `manifest` inherits `key` of `table` once it leaves that key out.
    pub(crate) fn supplies(&self, table: &str, key: &str, manifest: &toml::Table) -> bool {
        let Some(defaults) = self.0.get(table).and_then(toml::Value::as_table) else {
            return false;
        };
        let mut own = manifest.get(table).and_then(toml::Value::as_table).map_or_else(toml::Table::new, Clone::clone);
        own.remove(key);
        defaults.contains_key(key) && !selects_otherwise(table, &own, defaults)
    }

    /// Returns `manifest` with each inherited key added to it.
    pub(super) fn under(&self, mut manifest: toml::Table) -> toml::Table {
        for (name, inherited) in self.inherited_by(&manifest) {
            let own = manifest.entry(name).or_insert_with(|| toml::Table::new().into());
            if let (toml::Value::Table(own), toml::Value::Table(inherited)) = (own, inherited) {
                own.extend(inherited);
            }
        }
        manifest
    }
}

/// Returns why `[defaults]` cannot hold `name`, or `None` when the manifest's rules decide.
fn refusal(name: &str) -> Option<String> {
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
        let chosen_for = defaults.get(selector.key).and_then(toml::Value::as_str).unwrap_or(selector.default);
        own.get(selector.key).is_some_and(|named| named.as_str() != Some(chosen_for))
    })
}

#[cfg(test)]
mod tests;
