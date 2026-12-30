//! Changes one value in a config file and keeps the rest of the file as the operator wrote it.

use std::fs;
use std::io;
use std::path::Path;

use egregore_contracts::files::write_through_links;
use toml_edit::{DocumentMut, InlineTable, Item, Table, Value, value};

use crate::config::ProjectConfig;
use crate::error::{Error, Result};
use crate::machine::DaemonConfig;
use crate::migration::ConfigFile;

/// One step from the top of a config file toward a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// A key of a table.
    Key(String),
    /// A position in an array, such as one entry of `[[role_slots]]`.
    Index(usize),
}

/// Sets the value at `steps` in the config file at `path`, or removes it when `new` is `None`. Comments, order, and
/// every other value stay, and so does a symlink at `path`. A missing file counts as an empty one.
///
/// # Errors
///
/// Returns [`Error::Config`], and leaves the file as it was, when `steps` leads nowhere or the file would not load
/// with the change. Returns [`Error::Io`] when the file cannot be read or written.
pub fn set_value(file: ConfigFile, path: &Path, steps: &[Step], new: Option<Value>) -> Result<()> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err.into()),
    };
    write_through_links(path, &with_value(file, &text, steps, new)?)
}

/// Returns the config file `text` with the value at `steps` set to `new`, or removed when `new` is `None`.
///
/// # Errors
///
/// Returns [`Error::Config`] when `text` is not TOML, `steps` leads nowhere, or the result would not load.
pub fn with_value(file: ConfigFile, text: &str, steps: &[Step], new: Option<Value>) -> Result<String> {
    let mut document: DocumentMut =
        text.parse().map_err(|err| Error::Config(format!("the config file is not valid TOML: {err}")))?;
    let Some((Step::Key(key), parents)) = steps.split_last() else {
        return Err(Error::Config("a config value is set by its key in a table".to_owned()));
    };
    let mut table = document.as_item_mut();
    for step in parents {
        table = descend(table, step)?;
    }
    put(table, key, new)?;
    let changed = document.to_string();
    match file {
        ConfigFile::Machine => DaemonConfig::parse(&changed).map(drop)?,
        ConfigFile::Manifest => ProjectConfig::parse(&changed).map(drop)?,
    }
    Ok(changed)
}

/// Returns what `step` names in `parent`, adding a table for a key that is not there.
fn descend<'a>(parent: &'a mut Item, step: &Step) -> Result<&'a mut Item> {
    match step {
        Step::Index(index) => {
            parent.get_mut(*index).ok_or_else(|| Error::Config(format!("the config file has no entry {index} there")))
        }
        Step::Key(key) => {
            let added = if parent.is_value() { value(InlineTable::new()) } else { Item::Table(implicit_table()) };
            let table = parent.as_table_like_mut().ok_or_else(|| not_a_table(key))?;
            Ok(table.entry(key).or_insert(added))
        }
    }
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
