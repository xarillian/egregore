//! Project manifest removals: `[tracker] project` and `[tracker] assignee`, which `[pickup]` replaced.

use toml_edit::{Array, DocumentMut, Item, Table, Value};

use super::{ConfigFile, Removal, Rewrite, has_nested};
use crate::error::{Error, Result};

pub(super) const TRACKER_PROJECT: Removal = Removal {
    file: ConfigFile::Manifest,
    found: |table| has_tracker_project(table).then(|| "tracker.project".to_owned()),
    replacement: "set [pickup] project instead, or on GitLab [pickup] labels or raw",
    rewrite: Rewrite::InPlace(move_tracker_project),
};

pub(super) const TRACKER_ASSIGNEE: Removal = Removal {
    file: ConfigFile::Manifest,
    found: |table| has_tracker_assignee(table).then(|| "tracker.assignee".to_owned()),
    replacement: "set [pickup] assignee (\"@daemon\", \"@none\", or a user) instead",
    rewrite: Rewrite::InPlace(move_tracker_assignee),
};

fn has_tracker_project(table: &toml::Table) -> bool {
    has_nested(table, "tracker", "project")
}

fn has_tracker_assignee(table: &toml::Table) -> bool {
    has_nested(table, "tracker", "assignee")
}

/// Moves `[tracker] project` to `[pickup] project`. GitLab has no project filter, so its value has nowhere to go.
fn move_tracker_project(document: &mut DocumentMut) -> Result<Vec<String>> {
    let on_gitlab =
        document.get("tracker").and_then(|tracker| tracker.get("kind")).and_then(Item::as_str) == Some("gitlab");
    if on_gitlab {
        return Err(Error::Config(
            "tracker.project on GitLab has no [pickup] project to move to: set [pickup] labels or raw by hand"
                .to_owned(),
        ));
    }
    let Some(project) = take_tracker_key(document, "project") else {
        return Ok(Vec::new());
    };
    put_pickup_key(document, "project", project)
}

/// Moves `[tracker] assignee` to `[pickup] assignee`, which takes a list.
fn move_tracker_assignee(document: &mut DocumentMut) -> Result<Vec<String>> {
    let Some(assignee) = take_tracker_key(document, "assignee") else {
        return Ok(Vec::new());
    };
    let listed = match assignee.as_str().map(str::to_owned) {
        Some(name) => Item::Value(Value::Array(Array::from_iter([name]))),
        None => assignee,
    };
    put_pickup_key(document, "assignee", listed)
}

fn take_tracker_key(document: &mut DocumentMut, key: &str) -> Option<Item> {
    document.get_mut("tracker").and_then(Item::as_table_like_mut).and_then(|tracker| tracker.remove(key))
}

fn put_pickup_key(document: &mut DocumentMut, key: &str, item: Item) -> Result<Vec<String>> {
    let pickup = document
        .entry("pickup")
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_like_mut()
        .ok_or_else(|| Error::Config(format!("pickup is not a table, so tracker.{key} cannot move into it")))?;
    if pickup.contains_key(key) {
        return Ok(vec![format!("Deleted tracker.{key}, because [pickup] {key} already sets it.")]);
    }
    pickup.insert(key, item);
    Ok(vec![format!("Moved tracker.{key} to [pickup] {key}.")])
}
