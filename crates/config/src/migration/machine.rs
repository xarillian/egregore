//! Machine config removals: list tables that became keyed tables, `[[routing]]`, and keys that had a second source
//! or no reader.

use toml_edit::{DocumentMut, Item, Key, RawString, Table, Value};

use super::{ConfigFile, Removal, Rewrite, SCHEMA_LINE_PREFIX, is_array};
use crate::error::{Error, Result};

pub(super) const PROJECTS: Removal = Removal {
    file: ConfigFile::Machine,
    found: |table| is_array(table, "projects").then(|| "[[projects]]".to_owned()),
    replacement: "each project is a [projects.\"<owner>/<repo>\"] table",
    rewrite: Rewrite::InPlace(|document| key_tables(document, "projects", "repo")),
};

pub(super) const HARNESSES: Removal = Removal {
    file: ConfigFile::Machine,
    found: |table| is_array(table, "harnesses").then(|| "[[harnesses]]".to_owned()),
    replacement: "each harness is a [harnesses.<name>] table",
    rewrite: Rewrite::InPlace(|document| key_tables(document, "harnesses", "name")),
};

pub(super) const STRATA: Removal = Removal {
    file: ConfigFile::Machine,
    found: |table| is_array(table, "strata").then(|| "[[strata]]".to_owned()),
    replacement: "each Strata model is a [strata.\"<model>\"] table",
    rewrite: Rewrite::InPlace(|document| key_tables(document, "strata", "model")),
};

pub(super) const ROUTING: Removal = Removal {
    file: ConfigFile::Machine,
    found: |table| table.contains_key("routing").then(|| "[[routing]]".to_owned()),
    replacement: "give each role a slot pool with [[role_slots]] (role, harness, model, effort, daytime_slots, \
                  nighttime_slots)",
    rewrite: Rewrite::InPlace(comment_out_routing),
};

pub(super) const DIGEST_HOUR: Removal = Removal {
    file: ConfigFile::Machine,
    found: |table| table.contains_key("digest_hour").then(|| "digest_hour".to_owned()),
    replacement: "set [digest].hour",
    rewrite: Rewrite::InPlace(move_digest_hour),
};

pub(super) const WORKTREE_BASE_DIR: Removal = Removal {
    file: ConfigFile::Machine,
    found: |table| table.contains_key("worktree_base_dir").then(|| "worktree_base_dir".to_owned()),
    replacement: "nothing read it, so delete it",
    rewrite: Rewrite::InPlace(delete_worktree_base_dir),
};

pub(super) const NOTIFY_DISCORD: Removal = Removal {
    file: ConfigFile::Machine,
    found: |table| table.get("notify")?.get("discord").map(|_| "[notify.discord]".to_owned()),
    replacement: "egregore no longer sends board threads to Discord, so delete it",
    rewrite: Rewrite::InPlace(delete_notify_discord),
};

/// Turns each entry of `list`, written as `[[list]]` tables or as an inline array of inline tables, into a
/// `[list.<key>]` table named by its `key_field`, keeping the entry's comments. A `[[list]]` entry keeps its place in
/// the file. Inline entries go to the end of the file, since tables cannot sit among the top-level keys.
fn key_tables(document: &mut DocumentMut, list: &str, key_field: &str) -> Result<Vec<String>> {
    let Some(entries) = document.get(list).map(|item| list_entries(item, list)).transpose()?.flatten() else {
        return Ok(Vec::new());
    };
    document.remove(list);
    let mut keyed = Table::new();
    keyed.set_implicit(true);
    let mut changes = Vec::new();
    for mut entry in entries {
        let key = take_key(&mut entry, list, key_field)?;
        if keyed.contains_key(&key) {
            return Err(Error::Config(format!("{list} lists {key_field} = \"{key}\" twice")));
        }
        changes.push(format!(
            "Moved the [[{list}]] entry for {key} to [{list}.{}].",
            Key::new(key.as_str()).display_repr()
        ));
        keyed.insert(&key, Item::Table(entry));
    }
    document.insert(list, Item::Table(keyed));
    Ok(changes)
}

/// Returns the entries of `item` as tables, or `None` when `item` is not a list.
fn list_entries(item: &Item, list: &str) -> Result<Option<Vec<Table>>> {
    match item {
        Item::ArrayOfTables(entries) => Ok(Some(entries.iter().cloned().collect())),
        Item::Value(Value::Array(entries)) => {
            entries.iter().map(|entry| inline_entry(entry, list)).collect::<Result<Vec<_>>>().map(Some)
        }
        Item::None | Item::Value(_) | Item::Table(_) => Ok(None),
    }
}

fn inline_entry(entry: &Value, list: &str) -> Result<Table> {
    entry.as_inline_table().map(|table| table.clone().into_table()).ok_or_else(|| {
        Error::Config(format!("{list} holds an element that is not an inline table, so it cannot become a keyed table"))
    })
}

/// Removes `key_field` from `entry` and returns its string. The comments above the key line move above the table
/// header, and the comment after the value moves to the end of the header line.
fn take_key(entry: &mut Table, list: &str, key_field: &str) -> Result<String> {
    let missing =
        || Error::Config(format!("a {list} entry has no {key_field} string, so it cannot become a keyed table"));
    let (key, item) = entry.remove_entry(key_field).ok_or_else(missing)?;
    let name = item.as_str().map(str::to_owned).ok_or_else(missing)?;
    let above = comment_lines(key.leaf_decor().prefix());
    let after = item.as_value().and_then(|value| raw(value.decor().suffix())).filter(|suffix| suffix.contains('#'));
    let header = entry.decor_mut();
    if !above.is_empty() {
        header.set_prefix(format!("{}{above}", raw(header.prefix()).unwrap_or("")));
    }
    if let Some(after) = after {
        header.set_suffix(format!("{}{after}", raw(header.suffix()).unwrap_or("")));
    }
    Ok(name)
}

/// Returns the comment lines of a key's prefix, each without its indent and ending in a newline. Leaves out the
/// `#:schema` line, which stays the first line of the file.
pub(super) fn comment_lines(prefix: Option<&RawString>) -> String {
    raw(prefix)
        .into_iter()
        .flat_map(str::lines)
        .map(str::trim_start)
        .filter(|line| line.starts_with('#') && !line.starts_with(SCHEMA_LINE_PREFIX))
        .map(|line| format!("{line}\n"))
        .collect()
}

fn raw(decor: Option<&RawString>) -> Option<&str> {
    decor.and_then(RawString::as_str)
}

/// Comments out `[[routing]]` at the end of the file. Routing matched issue type, label, and repository, and role
/// pools have no matchers, so no entry translates on its own.
fn comment_out_routing(document: &mut DocumentMut) -> Result<Vec<String>> {
    let Some(routing) = document.remove("routing") else {
        return Ok(Vec::new());
    };
    let count = routing.as_array_of_tables().map_or(1, toml_edit::ArrayOfTables::len);
    let mut removed = DocumentMut::new();
    removed.insert("routing", routing);
    let commented: Vec<String> =
        removed.to_string().trim().lines().map(|line| format!("# {line}").trim_end().to_owned()).collect();
    let trailing = document
        .trailing()
        .as_str()
        .ok_or_else(|| Error::Config("the end of the file is not readable text".to_owned()))?
        .trim_end()
        .to_owned();
    let note = "# [[routing]] was removed. Give each role a slot pool with [[role_slots]] instead.";
    let gap = if trailing.is_empty() { "\n".to_owned() } else { format!("{trailing}\n\n") };
    document.set_trailing(format!("{gap}{note}\n{}\n", commented.join("\n")));
    let entries = if count == 1 { "entry" } else { "entries" };
    Ok(vec![format!(
        "Commented out {count} [[routing]] {entries} at the end of the file. Rewrite them as [[role_slots]] pools by hand."
    )])
}

fn move_digest_hour(document: &mut DocumentMut) -> Result<Vec<String>> {
    let Some(hour) = document.remove("digest_hour") else {
        return Ok(Vec::new());
    };
    let digest = document
        .entry("digest")
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_like_mut()
        .ok_or_else(|| Error::Config("digest is not a table, so digest_hour cannot move into it".to_owned()))?;
    if digest.contains_key("hour") {
        return Ok(vec!["Deleted digest_hour, because [digest].hour already sets the hour.".to_owned()]);
    }
    digest.insert("hour", hour);
    Ok(vec!["Moved digest_hour to [digest].hour.".to_owned()])
}

/// Deletes `[notify.discord]`, and `[notify]` with it when nothing else is left in it.
fn delete_notify_discord(document: &mut DocumentMut) -> Result<Vec<String>> {
    let Some(notify) = document.get_mut("notify").and_then(Item::as_table_like_mut) else {
        return Ok(Vec::new());
    };
    if notify.remove("discord").is_none() {
        return Ok(Vec::new());
    }
    if notify.is_empty() {
        document.remove("notify");
    }
    Ok(vec!["Deleted [notify.discord], because egregore no longer sends board threads to Discord.".to_owned()])
}

fn delete_worktree_base_dir(document: &mut DocumentMut) -> Result<Vec<String>> {
    Ok(document
        .remove("worktree_base_dir")
        .map_or_else(Vec::new, |_| vec!["Deleted worktree_base_dir, which no code read.".to_owned()]))
}
