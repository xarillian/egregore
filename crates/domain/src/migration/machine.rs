//! Machine config removals: list tables that became keyed tables, `[[routing]]`, and keys that had a second source
//! or no reader.

use toml_edit::{DocumentMut, Item, Key, Table};

use super::{ConfigFile, Removal, Rewrite, is_array};
use crate::error::{Error, Result};

pub(super) const PROJECTS: Removal = Removal {
    file: ConfigFile::Machine,
    found: |table| has_projects_list(table).then(|| "[[projects]]".to_owned()),
    replacement: "each project is a [projects.\"<owner>/<repo>\"] table",
    rewrite: Rewrite::InPlace(key_projects),
};

pub(super) const HARNESSES: Removal = Removal {
    file: ConfigFile::Machine,
    found: |table| has_harnesses_list(table).then(|| "[[harnesses]]".to_owned()),
    replacement: "each harness is a [harnesses.<name>] table",
    rewrite: Rewrite::InPlace(key_harnesses),
};

pub(super) const STRATA: Removal = Removal {
    file: ConfigFile::Machine,
    found: |table| has_strata_list(table).then(|| "[[strata]]".to_owned()),
    replacement: "each Strata model is a [strata.\"<model>\"] table",
    rewrite: Rewrite::InPlace(key_strata),
};

pub(super) const ROUTING: Removal = Removal {
    file: ConfigFile::Machine,
    found: |table| has_routing(table).then(|| "[[routing]]".to_owned()),
    replacement: "give each role a slot pool with [[role_slots]] (role, harness, model, effort, daytime_slots, \
                  nighttime_slots)",
    rewrite: Rewrite::InPlace(comment_out_routing),
};

pub(super) const DIGEST_HOUR: Removal = Removal {
    file: ConfigFile::Machine,
    found: |table| has_digest_hour(table).then(|| "digest_hour".to_owned()),
    replacement: "set [digest].hour",
    rewrite: Rewrite::InPlace(move_digest_hour),
};

pub(super) const WORKTREE_BASE_DIR: Removal = Removal {
    file: ConfigFile::Machine,
    found: |table| has_worktree_base_dir(table).then(|| "worktree_base_dir".to_owned()),
    replacement: "nothing read it, so delete it",
    rewrite: Rewrite::InPlace(delete_worktree_base_dir),
};

fn has_projects_list(table: &toml::Table) -> bool {
    is_array(table, "projects")
}

fn has_harnesses_list(table: &toml::Table) -> bool {
    is_array(table, "harnesses")
}

fn has_strata_list(table: &toml::Table) -> bool {
    is_array(table, "strata")
}

fn has_routing(table: &toml::Table) -> bool {
    table.contains_key("routing")
}

fn has_digest_hour(table: &toml::Table) -> bool {
    table.contains_key("digest_hour")
}

fn has_worktree_base_dir(table: &toml::Table) -> bool {
    table.contains_key("worktree_base_dir")
}

fn key_projects(document: &mut DocumentMut) -> Result<Vec<String>> {
    key_tables(document, "projects", "repo")
}

fn key_harnesses(document: &mut DocumentMut) -> Result<Vec<String>> {
    key_tables(document, "harnesses", "name")
}

fn key_strata(document: &mut DocumentMut) -> Result<Vec<String>> {
    key_tables(document, "strata", "model")
}

/// Turns each `[[list]]` entry into a `[list.<key>]` table named by its `key_field`, keeping the entry's place in the
/// file and the comments above it.
fn key_tables(document: &mut DocumentMut, list: &str, key_field: &str) -> Result<Vec<String>> {
    let Some(Item::ArrayOfTables(entries)) = document.remove(list) else {
        return Ok(Vec::new());
    };
    let mut keyed = Table::new();
    keyed.set_implicit(true);
    let mut changes = Vec::new();
    for mut entry in entries {
        let key = entry.remove(key_field).as_ref().and_then(Item::as_str).map(str::to_owned).ok_or_else(|| {
            Error::Config(format!("a [[{list}]] entry has no {key_field} string, so it cannot become a keyed table"))
        })?;
        if keyed.contains_key(&key) {
            return Err(Error::Config(format!("[[{list}]] lists {key_field} = \"{key}\" twice")));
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

fn delete_worktree_base_dir(document: &mut DocumentMut) -> Result<Vec<String>> {
    Ok(document
        .remove("worktree_base_dir")
        .map_or_else(Vec::new, |_| vec!["Deleted worktree_base_dir, which no code read.".to_owned()]))
}
