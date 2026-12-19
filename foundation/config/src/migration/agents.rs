//! Paths on the machine in a manifest's `[agents.<role>]` tables, which move to `[agents.<role>]` in the machine
//! config. The manifest is checked into the repository, so a `~/` or `/` path in it names a file that only one
//! machine has.

use toml_edit::{Array, DocumentMut, Item, Table, TableLike, Value, value};

use super::{ConfigFile, Removal, Rewrite};
use crate::environment::is_machine_path;
use crate::error::{Error, Result};

pub(super) const MACHINE_PATHS: Removal = Removal {
    file: ConfigFile::Manifest,
    found: first_machine_path,
    replacement: "the manifest names paths in the repository, so list paths on the machine under [agents.<role>] in \
                  the machine config",
    rewrite: Rewrite::ToMachine(take_machine_paths),
};

pub(super) const NO_MACHINE_CONFIG: &str =
    "a manifest names paths on the machine under [agents.<role>], and there is no machine config to move them to";

/// Each key of a role table that lists paths, with the harness table that holds it, if any.
const PATH_KEYS: [(Option<&str>, &str); 6] = [
    (None, "skills"),
    (None, "exclude_skills"),
    (None, "commands"),
    (None, "context_files"),
    (Some("antigravity"), "hooks"),
    (Some("pi"), "extensions"),
];

/// A path on the machine taken out of a manifest's role table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MovedPath {
    role: String,
    harness: Option<&'static str>,
    key: &'static str,
    raw: String,
    /// Names the manifest the path came from.
    source: String,
}

impl MovedPath {
    /// Returns the path as taken out of the manifest named `source`.
    pub(super) fn from(self, source: &str) -> Self {
        Self { source: source.to_owned(), ..self }
    }

    fn qualified_key(&self) -> String {
        qualified(self.harness, self.key)
    }
}

fn qualified(harness: Option<&str>, key: &str) -> String {
    harness.map_or_else(|| key.to_owned(), |harness| format!("{harness}.{key}"))
}

fn first_machine_path(table: &toml::Table) -> Option<String> {
    let roles = table.get("agents")?.as_table()?;
    roles.iter().find_map(|(role, declared)| {
        PATH_KEYS.iter().find_map(|&(harness, key)| {
            let holder = match harness {
                None => declared.as_table(),
                Some(harness) => declared.get(harness)?.as_table(),
            }?;
            let listed = holder.get(key)?;
            let raws: Vec<&str> = match listed.as_str() {
                Some(raw) => vec![raw],
                None => listed.as_array().into_iter().flatten().filter_map(toml::Value::as_str).collect(),
            };
            let raw = raws.into_iter().find(|raw| is_machine_path(raw))?;
            Some(format!("{raw} in [agents.{role}] {}", qualified(harness, key)))
        })
    })
}

/// Takes every path on the machine out of the manifest's role tables, then drops the tables that taking emptied.
fn take_machine_paths(document: &mut DocumentMut, moved: &mut Vec<MovedPath>) -> Result<Vec<String>> {
    Ok(rewrite_roles(document, |role, declared| take_from_role(role, declared, moved)))
}

/// Applies `rewrite` to every role table, which returns one sentence per change, then drops the tables that a change
/// emptied. A table that was already empty, such as a bare `[agents.spec]`, is configuration and stays.
pub(super) fn rewrite_roles(
    document: &mut DocumentMut,
    mut rewrite: impl FnMut(&str, &mut dyn TableLike) -> Vec<String>,
) -> Vec<String> {
    let Some(roles) = document.get_mut("agents").and_then(Item::as_table_like_mut) else {
        return Vec::new();
    };
    let mut changes = Vec::new();
    let mut emptied = Vec::new();
    for (role, declared) in roles.iter_mut() {
        let Some(declared) = declared.as_table_like_mut() else {
            continue;
        };
        let changed = rewrite(role.get(), declared);
        if !changed.is_empty() && declared.is_empty() {
            emptied.push(role.get().to_owned());
        }
        changes.extend(changed);
    }
    for role in emptied {
        roles.remove(&role);
    }
    changes
}

/// Takes the paths on the machine out of one role table and returns one sentence per path.
fn take_from_role(role: &str, declared: &mut dyn TableLike, moved: &mut Vec<MovedPath>) -> Vec<String> {
    let mut changes = Vec::new();
    for (harness, key) in PATH_KEYS {
        let taken = match harness {
            None => take_from(declared, key),
            Some(harness) => take_from_harness(declared, harness, key),
        };
        for raw in taken {
            let path = MovedPath { role: role.to_owned(), harness, key, raw, source: String::new() };
            changes.push(format!(
                "Moved {} from [agents.{}] {} to the machine config, where it applies to every project.",
                path.raw,
                path.role,
                path.qualified_key()
            ));
            moved.push(path);
        }
    }
    changes
}

/// Takes the paths on the machine out of `declared[harness][key]`, removing the harness table once that empties it.
fn take_from_harness(declared: &mut dyn TableLike, harness: &str, key: &str) -> Vec<String> {
    let Some(holder) = declared.get_mut(harness).and_then(Item::as_table_like_mut) else {
        return Vec::new();
    };
    let taken = take_from(holder, key);
    if !taken.is_empty() && holder.is_empty() {
        declared.remove(harness);
    }
    taken
}

/// Takes the paths on the machine out of `holder[key]`, removing the key once nothing is left in it.
fn take_from(holder: &mut dyn TableLike, key: &str) -> Vec<String> {
    let Some(item) = holder.get_mut(key) else {
        return Vec::new();
    };
    if let Some(raw) = item.as_str().filter(|raw| is_machine_path(raw)).map(str::to_owned) {
        holder.remove(key);
        return vec![raw];
    }
    let Some(raws) = item.as_array_mut() else {
        return Vec::new();
    };
    let taken: Vec<String> =
        raws.iter().filter_map(Value::as_str).filter(|raw| is_machine_path(raw)).map(str::to_owned).collect();
    raws.retain(|raw| !raw.as_str().is_some_and(is_machine_path));
    if raws.is_empty() {
        holder.remove(key);
    }
    taken
}

/// Adds each moved path to the machine config's role table, once.
pub(super) fn receive(document: &mut DocumentMut, moved: &[MovedPath]) -> Result<Vec<String>> {
    let mut changes = Vec::new();
    for path in moved {
        let holder = role_table(document, path)?;
        changes.extend(put(holder, path)?);
    }
    Ok(changes)
}

fn role_table<'a>(document: &'a mut DocumentMut, path: &MovedPath) -> Result<&'a mut dyn TableLike> {
    let not_a_table = |name: String| Error::Config(format!("{name} in the machine config is not a table"));
    let mut implicit = Table::new();
    implicit.set_implicit(true);
    let roles = document
        .entry("agents")
        .or_insert(Item::Table(implicit))
        .as_table_like_mut()
        .ok_or_else(|| not_a_table("agents".to_owned()))?;
    let declared = roles
        .entry(&path.role)
        .or_insert(Item::Table(Table::new()))
        .as_table_like_mut()
        .ok_or_else(|| not_a_table(format!("agents.{}", path.role)))?;
    match path.harness {
        None => Ok(declared),
        Some(harness) => declared
            .entry(harness)
            .or_insert(Item::Table(Table::new()))
            .as_table_like_mut()
            .ok_or_else(|| not_a_table(format!("agents.{}.{harness}", path.role))),
    }
}

/// Puts `path` into `holder`: a single value for `antigravity.hooks`, and a list entry for every other key.
fn put(holder: &mut dyn TableLike, path: &MovedPath) -> Result<Option<String>> {
    let added =
        Some(format!("Added {} to [agents.{}] {}, from {}.", path.raw, path.role, path.qualified_key(), path.source));
    if path.harness == Some("antigravity") {
        return match holder.get(path.key).and_then(Item::as_str) {
            None => {
                holder.insert(path.key, value(path.raw.as_str()));
                Ok(added)
            }
            Some(existing) if existing == path.raw => Ok(None),
            Some(existing) => Err(Error::Config(format!(
                "[agents.{}] {} in the machine config is {existing}, so {} from {} has nowhere to go",
                path.role,
                path.qualified_key(),
                path.raw,
                path.source
            ))),
        };
    }
    let raws =
        holder.entry(path.key).or_insert(Item::Value(Value::Array(Array::new()))).as_array_mut().ok_or_else(|| {
            Error::Config(format!(
                "[agents.{}] {} in the machine config is not a list",
                path.role,
                path.qualified_key()
            ))
        })?;
    if raws.iter().any(|raw| raw.as_str() == Some(path.raw.as_str())) {
        return Ok(None);
    }
    raws.push(path.raw.as_str());
    Ok(added)
}
