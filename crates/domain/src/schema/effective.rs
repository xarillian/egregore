//! The effective value of every key in a configuration file: what the file sets, at which line, and the defaults it
//! leaves in place. `egregore config show` prints them.

use std::ops::Range;

use toml_edit::{Document, Item, TableLike};

use super::{KeyDoc, NAME, keys};
use crate::daemon::DaemonConfig;
use crate::daemon::roles::Role;
use crate::demiurge::DemiurgeConfig;
use crate::error::{Error, Result};
use crate::migration::ConfigFile;

/// One key's effective value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
    /// The dotted key, with the names the file chose, such as `projects."acme/app".path` or `role_slots[0].harness`.
    pub key: String,
    /// The value as TOML.
    pub value: String,
    pub source: Source,
}

/// Where a setting's value comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The file sets it at this 1-based line.
    Line(usize),
    /// The file leaves it out, and egregore uses its default.
    Default,
}

/// Returns every key `text` sets, and every default it leaves in place, in schema order.
///
/// A key under a table the file leaves out prints its default, except where the table's absence means something of its
/// own. In the machine config, an `Option` table such as `[demiurge]` turns a feature on by being present. A manifest
/// table falls back to its defaults either way. Under a missing table, empty defaults such as `[]` are left out too.
///
/// # Errors
///
/// Returns [`Error::Config`] if `text` is not TOML.
pub fn effective(file: ConfigFile, text: &str) -> Result<Vec<Setting>> {
    let document = Document::parse(text).map_err(|err| Error::Config(format!("cannot parse the file: {err}")))?;
    let docs = keys(file);
    let mut found = Vec::new();
    for doc in docs.iter().filter(|doc| is_leaf(doc, &docs)) {
        let pattern: Vec<&str> = doc.key.split('.').collect();
        let walk = Walk { file, text, doc, docs: &docs, pattern: &pattern };
        walk.expand(Some(document.as_table()), &pattern, "", Presence::Present, &mut found);
    }
    Ok(found)
}

/// Returns each role's pool after harness defaults apply, keyed `roles.<role>[<index>]`, with the line of the
/// `[[role_slots]]` entry or `[harnesses.<name>]` table it comes from.
///
/// # Errors
///
/// Returns [`Error::Config`] if `text` does not load as a machine config.
pub fn pools(text: &str) -> Result<Vec<Setting>> {
    let config = DaemonConfig::parse(text)?;
    let document = Document::parse(text).map_err(|err| Error::Config(format!("cannot parse the file: {err}")))?;
    let mut found = Vec::new();
    for role in Role::ALL {
        if role == Role::Demiurge {
            found.extend(demiurge_chain(&config, &document));
            continue;
        }
        for (index, entry) in config.role_pool(role).iter().enumerate() {
            let source = if entry.implicit {
                harness_line(&document, &entry.harness)
            } else {
                role_slot_line(&document, role, index)
            };
            let value = format!(
                "{}, effort {}, {} day, {} night",
                entry.label(),
                or_none(&entry.effort),
                entry.daytime_slots,
                entry.nighttime_slots
            );
            found.push(Setting { key: format!("roles.{role}[{index}]"), value, source });
        }
    }
    Ok(found)
}

/// Returns the demiurge's model chain, which its `[[role_slots]]` entries set or the default chain fills.
fn demiurge_chain(config: &DaemonConfig, document: &Document<&str>) -> Vec<Setting> {
    let Some(demiurge) = &config.demiurge else {
        let value = "off, since the machine config has no [demiurge] table".to_owned();
        return vec![Setting { key: "roles.demiurge".to_owned(), value, source: Source::Default }];
    };
    let effort = or_none(&demiurge.effort);
    let pool = config.role_pool(Role::Demiurge);
    if pool.is_empty() {
        let defaults = DemiurgeConfig::default_chain();
        let models =
            defaults.iter().map(|candidate| (format!("{}/{}", candidate.harness, candidate.model), Source::Default));
        return chain_settings(models, effort);
    }
    let models =
        pool.iter().enumerate().map(|(index, entry)| (entry.label(), role_slot_line(document, Role::Demiurge, index)));
    chain_settings(models, effort)
}

fn chain_settings(models: impl Iterator<Item = (String, Source)>, effort: &str) -> Vec<Setting> {
    models
        .enumerate()
        .map(|(index, (model, source))| Setting {
            key: format!("roles.demiurge[{index}]"),
            value: format!("{model}, effort {effort}"),
            source,
        })
        .collect()
}

fn or_none(effort: &str) -> &str {
    if effort.is_empty() { "unset" } else { effort }
}

/// Returns the line of the `index`th `role_slots` entry for `role`, or of the `role_slots` key when no entry matches.
fn role_slot_line(document: &Document<&str>, role: Role, index: usize) -> Source {
    let entry = entries(document.get("role_slots"))
        .into_iter()
        .filter(|entry| entry.table.get("role").and_then(Item::as_str) == Some(role.as_str()))
        .nth(index)
        .and_then(|entry| entry.span);
    let list = document.as_table().key("role_slots").and_then(toml_edit::Key::span);
    line_of(document.raw(), entry.or(list))
}

/// One table of a list of tables, and where the file writes it.
struct Entry<'a> {
    table: &'a dyn TableLike,
    span: Option<Range<usize>>,
}

/// Returns the tables `item` lists, whether the file writes them as `[[name]]` sections or as an inline array of
/// inline tables.
fn entries(item: Option<&Item>) -> Vec<Entry<'_>> {
    match item {
        Some(Item::ArrayOfTables(tables)) => tables.iter().map(|table| Entry { table, span: table.span() }).collect(),
        Some(Item::Value(value)) => value
            .as_array()
            .into_iter()
            .flat_map(toml_edit::Array::iter)
            .filter_map(toml_edit::Value::as_inline_table)
            .map(|table| Entry { table, span: table.span() })
            .collect(),
        _ => Vec::new(),
    }
}

fn harness_line(document: &Document<&str>, name: &str) -> Source {
    let span = document.get("harnesses").and_then(Item::as_table_like).and_then(|harnesses| {
        harnesses.key(name).and_then(toml_edit::Key::span).or_else(|| harnesses.get(name).and_then(Item::span))
    });
    line_of(document.raw(), span)
}

/// Whether a table the walk reached is in the file.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Presence {
    Present,
    Missing,
}

/// Follows one key's schema pattern, such as `harnesses.<name>.stall_minutes`, through the file.
struct Walk<'a> {
    file: ConfigFile,
    text: &'a str,
    doc: &'a KeyDoc,
    docs: &'a [KeyDoc],
    pattern: &'a [&'a str],
}

impl Walk<'_> {
    /// Follows `pattern` from `table`, which holds the keys under `path`, and records each leaf it reaches.
    fn expand(
        &self,
        table: Option<&dyn TableLike>,
        pattern: &[&str],
        path: &str,
        presence: Presence,
        found: &mut Vec<Setting>,
    ) {
        let Some((segment, rest)) = pattern.split_first() else {
            return;
        };
        if *segment == NAME {
            for (name, item) in table.into_iter().flat_map(|table| table.iter()) {
                self.expand(item.as_table_like(), rest, &join(path, &bare_or_quoted(name)), Presence::Present, found);
            }
            return;
        }
        if let Some(list) = segment.strip_suffix("[]") {
            for (index, entry) in entries(table.and_then(|table| table.get(list))).into_iter().enumerate() {
                let path = join(path, &format!("{list}[{index}]"));
                self.expand(Some(entry.table), rest, &path, Presence::Present, found);
            }
            return;
        }
        let key = join(path, segment);
        let item = table.and_then(|table| table.get(segment));
        if rest.is_empty() {
            self.record(table, segment, item, key, presence, found);
            return;
        }
        match item.and_then(Item::as_table_like) {
            Some(child) => self.expand(Some(child), rest, &key, Presence::Present, found),
            None if self.defaults_survive_missing(rest) => self.expand(None, rest, &key, Presence::Missing, found),
            None => {}
        }
    }

    fn record(
        &self,
        table: Option<&dyn TableLike>,
        name: &str,
        item: Option<&Item>,
        key: String,
        presence: Presence,
        found: &mut Vec<Setting>,
    ) {
        if let Some(item) = item {
            let span = table.and_then(|table| table.key(name)).and_then(toml_edit::Key::span).or_else(|| item.span());
            found.push(Setting { key, value: render(item), source: line_of(self.text, span) });
            return;
        }
        let Some(default) = &self.doc.default else {
            return;
        };
        if presence == Presence::Missing && is_empty(default) {
            return;
        }
        found.push(Setting { key, value: default.clone(), source: Source::Default });
    }

    /// Returns whether the defaults still apply under a missing table, the one the pattern reaches with `rest` left.
    fn defaults_survive_missing(&self, rest: &[&str]) -> bool {
        let table = self.pattern.get(..self.pattern.len() - rest.len()).map(|segments| segments.join("."));
        match self.file {
            ConfigFile::Manifest => true,
            ConfigFile::Machine => !self.docs.iter().any(|doc| Some(&doc.key) == table.as_ref() && doc.nullable),
        }
    }
}

/// Returns whether no other key sits under `doc`, so the file gives it a value rather than a table of keys.
fn is_leaf(doc: &KeyDoc, docs: &[KeyDoc]) -> bool {
    let table = format!("{}.", doc.key);
    let list = format!("{}[].", doc.key);
    !docs.iter().any(|other| other.key.starts_with(&table) || other.key.starts_with(&list))
}

fn render(item: &Item) -> String {
    match item {
        Item::Value(value) => value.clone().decorated("", "").to_string(),
        Item::Table(table) => table.clone().into_inline_table().to_string(),
        Item::ArrayOfTables(entries) => entries.clone().into_array().to_string(),
        Item::None => String::new(),
    }
}

fn is_empty(default: &str) -> bool {
    matches!(default, "[]" | "{}" | "\"\"")
}

fn line_of(text: &str, span: Option<Range<usize>>) -> Source {
    match span.and_then(|span| text.get(..span.start)) {
        Some(before) => Source::Line(before.matches('\n').count() + 1),
        None => Source::Default,
    }
}

fn join(path: &str, segment: &str) -> String {
    if path.is_empty() { segment.to_owned() } else { format!("{path}.{segment}") }
}

fn bare_or_quoted(name: &str) -> String {
    if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        name.to_owned()
    } else {
        format!("{name:?}")
    }
}

#[cfg(test)]
mod tests;
