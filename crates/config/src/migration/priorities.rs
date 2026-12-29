//! `[labels] priority_0` to `priority_3`, which the list `[labels] priority` replaced, and the names `p0` to `p3` in a
//! manifest on Linear, whose projects use Linear's own priorities.

use toml_edit::{Array, DocumentMut, Item, TableLike, Value};

use super::machine::comment_lines;
use super::{ConfigFile, Removal, Rewrite, has_nested, rename_in_place};
use crate::error::{Error, Result};
use crate::labels::LINEAR_PRIORITIES;

const LABELS: &str = "labels";
const PRIORITY: &str = "priority";
const OLD_KEYS: [&str; 4] = ["priority_0", "priority_1", "priority_2", "priority_3"];

/// The names of the four priorities before a project could rename them.
const CANONICAL: [&str; 4] = ["p0", "p1", "p2", "p3"];

/// `[pickup] priority`, which always held the project's own names.
const PICKUP: (&str, &str) = ("pickup", "priority");

/// `[review] thorough_priorities`, which matched [`CANONICAL`] in any case, whatever the project's own names were.
const THOROUGH: (&str, &str) = ("review", "thorough_priorities");

pub(super) const PRIORITY_KEYS: Removal = Removal {
    file: ConfigFile::Manifest,
    found: first_old_name,
    replacement: "set [labels] priority to a list of names, highest first. A project on Linear sets no list and uses \
                  Linear's own Urgent, High, Medium, and Low",
    rewrite: Rewrite::InPlace(rewrite_priorities),
};

fn first_old_name(table: &toml::Table) -> Option<String> {
    if let Some(key) = OLD_KEYS.into_iter().find(|key| has_nested(table, LABELS, key)) {
        return Some(format!("{LABELS}.{key}"));
    }
    if table.get("tracker")?.get("kind")?.as_str() != Some("linear") {
        return None;
    }
    [PICKUP, THOROUGH].into_iter().find_map(|(holder, key)| {
        let entries = table.get(holder)?.get(key)?.as_array()?;
        let old = entries.iter().filter_map(toml::Value::as_str).find(|entry| canonical_position(entry).is_some())?;
        Some(format!("\"{old}\" in {holder}.{key} on Linear"))
    })
}

fn canonical_position(entry: &str) -> Option<usize> {
    CANONICAL.iter().position(|name| name.eq_ignore_ascii_case(entry.trim()))
}

fn rewrite_priorities(document: &mut DocumentMut) -> Result<Vec<String>> {
    let labels = document.get(LABELS).and_then(Item::as_table_like);
    let set: Vec<&str> =
        OLD_KEYS.into_iter().filter(|key| labels.is_some_and(|labels| labels.contains_key(key))).collect();
    if on_linear(document) {
        let old = labels.map_or_else(|| Ok(CANONICAL.map(str::to_owned)), old_names)?;
        return Ok(use_linear_priorities(document, &set, &old));
    }
    let Some(labels) = labels else {
        return Ok(Vec::new());
    };
    if labels.contains_key(PRIORITY) {
        delete_old_keys(document);
        return Ok(vec![format!("Deleted {}, because [labels] priority already sets the list.", dotted(&set))]);
    }
    let names = old_names(labels)?;
    let list = write_list(document, &names);
    let mut changes = vec![format!("Replaced {} with [labels] priority = {list}.", dotted(&set))];
    changes.extend(rename_entries(document, THOROUGH, |entry| names.get(canonical_position(entry)?).cloned()));
    Ok(changes)
}

/// Renames the `p0` to `p3` that `[review] thorough_priorities` received from a machine config, which knew no other
/// names, to the project's own priorities at those positions.
pub(super) fn rename_received(document: &mut DocumentMut) -> Option<String> {
    let names: Vec<String> = if on_linear(document) {
        LINEAR_PRIORITIES.map(str::to_owned).to_vec()
    } else {
        let list = document.get(LABELS)?.get(PRIORITY)?.as_array()?;
        list.iter().filter_map(Value::as_str).map(|name| name.trim().to_owned()).collect()
    };
    rename_entries(document, THOROUGH, |entry| names.get(canonical_position(entry)?).cloned())
}

fn on_linear(document: &DocumentMut) -> bool {
    document.get("tracker").and_then(|tracker| tracker.get("kind")).and_then(Item::as_str) == Some("linear")
}

/// Returns the name that `labels` gives each of the four priorities.
fn old_names(labels: &dyn TableLike) -> Result<[String; 4]> {
    let mut names = CANONICAL.map(str::to_owned);
    for (name, key) in names.iter_mut().zip(OLD_KEYS) {
        if let Some(item) = labels.get(key) {
            let set = item.as_str().ok_or_else(|| Error::Config(format!("{LABELS}.{key} is not a string")))?;
            set.trim().clone_into(name);
        }
    }
    Ok(names)
}

/// Deletes the keys in `set` and gives each entry that names one of the `old` priorities Linear's name for it.
fn use_linear_priorities(document: &mut DocumentMut, set: &[&str], old: &[String; 4]) -> Vec<String> {
    let mut changes = Vec::new();
    if !set.is_empty() {
        delete_old_keys(document);
        if document.get(LABELS).and_then(Item::as_table_like).is_some_and(TableLike::is_empty) {
            document.remove(LABELS);
        }
        changes.push(format!("Deleted {}, because a project on Linear uses Linear's own priorities.", dotted(set)));
    }
    let linear = |position: usize| LINEAR_PRIORITIES.get(position).map(|name| (*name).to_owned());
    changes.extend(rename_entries(document, PICKUP, |entry| linear(old.iter().position(|name| name == entry.trim())?)));
    changes.extend(rename_entries(document, THOROUGH, |entry| linear(canonical_position(entry)?)));
    changes
}

fn delete_old_keys(document: &mut DocumentMut) {
    if let Some(labels) = document.get_mut(LABELS).and_then(Item::as_table_like_mut) {
        for key in OLD_KEYS {
            labels.remove(key);
        }
    }
}

/// Puts `labels.priority` in the place of the first old key and deletes the others, keeping the comments of all four
/// above it. Returns the list as written.
fn write_list(document: &mut DocumentMut, names: &[String; 4]) -> String {
    let list = Array::from_iter(names);
    let written = list.to_string();
    let Some(labels) = document.get_mut(LABELS) else {
        return written;
    };
    let old: Vec<String> = labels
        .as_table_like()
        .into_iter()
        .flat_map(TableLike::iter)
        .map(|(key, _)| key.to_owned())
        .filter(|key| OLD_KEYS.contains(&key.as_str()))
        .collect();
    let Some((first, others)) = old.split_first() else {
        return written;
    };
    let comments: String = labels.as_table_like().map_or_else(String::new, |labels| {
        let above = |key: &String| comment_lines(labels.key(key).and_then(|key| key.leaf_decor().prefix()));
        // Leave out the comments above the first key, which stay in its decor.
        let of_others = others.iter().map(|key| above(key) + &comment_after(labels, key));
        std::iter::once(comment_after(labels, first)).chain(of_others).collect()
    });
    rename_in_place(labels, first, PRIORITY);
    let Some(labels) = labels.as_table_like_mut() else {
        return written;
    };
    for key in others {
        labels.remove(key);
    }
    if let Some(mut key) = labels.key_mut(PRIORITY) {
        let prefix = key.leaf_decor().prefix().and_then(|prefix| prefix.as_str()).unwrap_or("").to_owned();
        key.leaf_decor_mut().set_prefix(prefix + &comments);
    }
    if let Some(value) = labels.get_mut(PRIORITY) {
        *value = Item::Value(Value::Array(list));
    }
    written
}

/// Returns the comment after the value of `key` as a line of its own that names the value.
fn comment_after(labels: &dyn TableLike, key: &str) -> String {
    let value = labels.get(key).and_then(Item::as_value);
    let comment = value.and_then(|value| value.decor().suffix()?.as_str()?.trim().strip_prefix('#'));
    match (value.and_then(Value::as_str), comment) {
        (Some(name), Some(comment)) => format!("# {}: {}\n", name.trim(), comment.trim()),
        _ => String::new(),
    }
}

/// Replaces each entry of the list at `path` for which `renamed` gives another name. Returns the sentence that lists
/// the replacements, or `None` when there are none.
fn rename_entries(
    document: &mut DocumentMut,
    path: (&str, &str),
    renamed: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let (table, key) = path;
    let entries = document.get_mut(table)?.as_table_like_mut()?.get_mut(key)?.as_array_mut()?;
    let mut replaced = Vec::new();
    for entry in entries.iter_mut() {
        let Some((old, new)) = entry.as_str().and_then(|old| Some((old.to_owned(), renamed(old)?))) else {
            continue;
        };
        if old == new {
            continue;
        }
        let decor = entry.decor().clone();
        replaced.push(format!("{old} with {new}"));
        *entry = Value::from(new);
        *entry.decor_mut() = decor;
    }
    (!replaced.is_empty()).then(|| format!("Replaced {} in [{table}] {key}.", replaced.join(", ")))
}

fn dotted(keys: &[&str]) -> String {
    keys.iter().map(|key| format!("{LABELS}.{key}")).collect::<Vec<_>>().join(", ")
}
