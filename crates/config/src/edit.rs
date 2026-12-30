//! Changes one value in a config file and keeps the rest of the file as the operator wrote it.

mod arrays;

use serde::Deserialize;
use toml_edit::{ArrayOfTables, DocumentMut, InlineTable, Item, Table, Value, value};

use crate::archon_files::ArchonFiles;
use crate::config::ProjectConfig;
use crate::error::{Error, Result};
use crate::machine::DaemonConfig;
use crate::migration::ConfigFile;
use crate::persistent::ArchonFields;

/// One step from the top of a config file toward a value.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum Step {
    /// A key of a table.
    Key(String),
    /// A position in an array, such as one entry of `[[role_slots]]`.
    Index(usize),
}

/// Parses `text` for editing.
pub(crate) fn parse_document(text: &str) -> Result<DocumentMut> {
    text.parse().map_err(|err| Error::Config(format!("the config file is not valid TOML: {err}")))
}

/// Checks that `text` loads as `file`, a machine config beside its `archons` and any other file on its own.
pub(crate) fn check(file: ConfigFile, text: &str, archons: &ArchonFiles) -> Result<()> {
    match file {
        ConfigFile::Machine => DaemonConfig::parse_beside(text, archons).map(drop),
        ConfigFile::Manifest => ProjectConfig::parse(text).map(drop),
        ConfigFile::Archon => ArchonFields::check(text),
    }
}

/// Sets the value at `steps` in `document` to `new`, or removes it when `new` is `None`, without a check that the
/// result loads. A table that takes an object keeps the comments of the keys that stay. The step
/// [`Step::Index`] one past the end of a list of tables adds an entry. A path that ends in a [`Step::Index`] removes that
/// entry, or sets the keys of an object in it. A removal of what is not there changes nothing.
///
/// # Errors
///
/// Returns [`Error::Config`] when `steps` leads nowhere, or TOML has no form for `new`.
pub(crate) fn apply(document: &mut DocumentMut, steps: &[Step], new: Option<&serde_json::Value>) -> Result<()> {
    let Some((last, parents)) = steps.split_last() else {
        return Err(Error::Config("a change needs the key it changes".to_owned()));
    };
    if new.is_none() && !holds(document.as_item(), parents) {
        return Ok(());
    }
    let parent = descend_all(document.as_item_mut(), parents, Some(last))?;
    match (last, new) {
        (Step::Key(key), Some(new)) => put_json(parent, key, new),
        (last, None) => {
            remove(parent, last);
            Ok(())
        }
        (Step::Index(_), Some(serde_json::Value::Object(entry))) => {
            let added = descend(parent, last, None)?;
            entry.iter().try_for_each(|(key, value)| put_json(added, key, value))
        }
        (Step::Index(_), Some(_)) => Err(Error::Config("an entry of a list is a table".to_owned())),
    }
}

/// Returns whether `item` holds something at `steps`.
fn holds(item: &Item, steps: &[Step]) -> bool {
    let found = steps.iter().try_fold(item, |at, step| match step {
        Step::Key(key) => at.get(key),
        Step::Index(index) => at.get(*index),
    });
    found.is_some_and(|item| !item.is_none())
}

/// Follows `steps` from `item`, and adds each table that is not there. `last` is the step after them.
fn descend_all<'a>(item: &'a mut Item, steps: &[Step], last: Option<&Step>) -> Result<&'a mut Item> {
    let mut at = item;
    for (index, step) in steps.iter().enumerate() {
        at = descend(at, step, steps.get(index + 1).or(last))?;
    }
    Ok(at)
}

/// Returns what `step` names in `parent`. Adds a table for a key that is not there, or a list of tables when `next` is
/// a position in it. Adds an entry for the position after the last one.
fn descend<'a>(parent: &'a mut Item, step: &Step, next: Option<&Step>) -> Result<&'a mut Item> {
    match step {
        Step::Index(index) => {
            add_entry_at(parent, *index);
            parent.get_mut(*index).ok_or_else(|| no_entry(*index))
        }
        Step::Key(key) => {
            let added = match next {
                Some(Step::Index(_)) => Item::ArrayOfTables(ArrayOfTables::new()),
                _ if parent.is_value() => value(InlineTable::new()),
                _ => Item::Table(implicit_table()),
            };
            let table = parent.as_table_like_mut().ok_or_else(|| not_a_table(key))?;
            Ok(table.entry(key).or_insert(added))
        }
    }
}

/// Adds an empty entry to `list` when `index` is the position after its last one.
fn add_entry_at(list: &mut Item, index: usize) {
    match list {
        Item::ArrayOfTables(tables) if tables.len() == index => tables.push(Table::new()),
        Item::Value(Value::Array(values)) if values.len() == index => values.push(InlineTable::new()),
        Item::None | Item::Value(_) | Item::Table(_) | Item::ArrayOfTables(_) => {}
    }
}

/// Removes what `step` names in `parent`, when it is there.
fn remove(parent: &mut Item, step: &Step) {
    match (step, parent) {
        (Step::Index(index), Item::ArrayOfTables(tables)) if *index < tables.len() => drop(tables.remove(*index)),
        (Step::Index(index), Item::Value(Value::Array(values))) if *index < values.len() => {
            drop(values.remove(*index));
        }
        (Step::Key(key), parent) => {
            if let Some(table) = parent.as_table_like_mut() {
                table.remove(key);
            }
        }
        (Step::Index(_), Item::None | Item::Value(_) | Item::Table(_) | Item::ArrayOfTables(_)) => {}
    }
}

fn no_entry(index: usize) -> Error {
    Error::Config(format!("the config file has no entry {index} there"))
}

/// Sets `key` of `table` to `new`. An object replaces a table key by key, so the comments of the keys that stay
/// survive.
fn put_json(table: &mut Item, key: &str, new: &serde_json::Value) -> Result<()> {
    let old = table.as_table_like_mut().ok_or_else(|| not_a_table(key))?.get_mut(key);
    if let (Some(old), serde_json::Value::Object(entries)) = (old, new)
        && let Some(held) =
            old.as_table_like().map(|table| table.iter().map(|(key, _)| key.to_owned()).collect::<Vec<_>>())
    {
        for gone in held.iter().filter(|key| !entries.contains_key(*key)) {
            put(old, gone, None)?;
        }
        return entries.iter().try_for_each(|(key, value)| put_json(old, key, value));
    }
    put(table, key, Some(toml_value(new)?))
}

/// Returns `value` as TOML.
fn toml_value(value: &serde_json::Value) -> Result<Value> {
    Ok(match value {
        serde_json::Value::Null => return Err(Error::Config("TOML has no empty value inside a value".to_owned())),
        serde_json::Value::Bool(flag) => (*flag).into(),
        serde_json::Value::Number(number) => toml_number(number),
        serde_json::Value::String(text) => text.as_str().into(),
        serde_json::Value::Array(items) => {
            Value::Array(items.iter().map(toml_value).collect::<Result<Vec<Value>>>()?.into_iter().collect())
        }
        serde_json::Value::Object(entries) => {
            let entries = entries.iter().map(|(key, value)| Ok((key.clone(), toml_value(value)?)));
            Value::InlineTable(entries.collect::<Result<Vec<_>>>()?.into_iter().collect())
        }
    })
}

fn toml_number(number: &serde_json::Number) -> Value {
    number.as_i64().map_or_else(|| number.as_f64().unwrap_or(f64::NAN).into(), Value::from)
}

/// Returns a table that prints no header until it holds a value of its own.
pub(crate) fn implicit_table() -> Table {
    let mut table = Table::new();
    table.set_implicit(true);
    table
}

pub(crate) fn put(table: &mut Item, key: &str, new: Option<Value>) -> Result<()> {
    let table = table.as_table_like_mut().ok_or_else(|| not_a_table(key))?;
    let Some(mut new) = new else {
        table.remove(key);
        return Ok(());
    };
    match table.get_mut(key).and_then(Item::as_value_mut) {
        Some(Value::Array(old)) if let Value::Array(new) = &new => arrays::replace_items(old, new),
        Some(old) => {
            // The decor holds the spacing and the comment after the value.
            *new.decor_mut() = old.decor().clone();
            *old = new;
        }
        None => {
            table.insert(key, Item::Value(new));
        }
    }
    Ok(())
}

fn not_a_table(key: &str) -> Error {
    Error::Config(format!("cannot set `{key}`: what holds it is not a table"))
}

#[cfg(test)]
mod tests;
