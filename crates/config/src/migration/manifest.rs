//! Project manifest removals: `[pickup]`, `[tracker] project`, `[tracker] assignee`, `[spec] destination`,
//! `[lint] min_probability`, and `[review] min_probability` with its machine default.

use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, Value};

use super::{ConfigFile, Removal, Rewrite, has_nested, rename_key_in_place};
use crate::error::{Error, Result};

pub(super) const PICKUP: Removal = Removal {
    file: ConfigFile::Manifest,
    found: |table| table.contains_key("pickup").then(|| "[pickup]".to_owned()),
    replacement: "name the table [queue] instead",
    rewrite: Rewrite::InPlace(rename_pickup),
};

pub(super) const TRACKER_PROJECT: Removal = Removal {
    file: ConfigFile::Manifest,
    found: |table| has_nested(table, "tracker", "project").then(|| "tracker.project".to_owned()),
    replacement: "set [queue] project instead, or on GitLab [queue] labels or raw",
    rewrite: Rewrite::InPlace(move_tracker_project),
};

pub(super) const TRACKER_ASSIGNEE: Removal = Removal {
    file: ConfigFile::Manifest,
    found: |table| has_nested(table, "tracker", "assignee").then(|| "tracker.assignee".to_owned()),
    replacement: "set [queue] assignee (\"@daemon\", \"@none\", or a user) instead",
    rewrite: Rewrite::InPlace(move_tracker_assignee),
};

pub(super) const SPEC_DESTINATION: Removal = Removal {
    file: ConfigFile::Manifest,
    found: found_spec_destination,
    replacement: "specs live only in a gitignored file in the issue's worktree. Delete [spec] destination, and set \
                  [spec] dir to override .agents/specs",
    rewrite: Rewrite::InPlace(delete_spec_destination),
};

const TRIAGE_THRESHOLDS: &str = "set [review] thresholds, such as [{ at_least = 0.8, result = \"pass\" }, \
                                 { at_least = 0, result = \"hold\" }], and [triage] thresholds, such as \
                                 [{ at_least = 0.8, result = \"pass\" }, { at_least = 0, result = \"fail\" }]";

pub(super) const REVIEW_MIN_PROBABILITY: Removal = Removal {
    file: ConfigFile::Manifest,
    found: |table| has_nested(table, "review", "min_probability").then(|| "review.min_probability".to_owned()),
    replacement: TRIAGE_THRESHOLDS,
    rewrite: Rewrite::ByHand,
};

pub(super) const DEFAULT_REVIEW_MIN_PROBABILITY: Removal = Removal {
    file: ConfigFile::Machine,
    found: |table| {
        let defaults = table.get("defaults")?.as_table()?;
        has_nested(defaults, "review", "min_probability").then(|| "defaults.review.min_probability".to_owned())
    },
    replacement: TRIAGE_THRESHOLDS,
    rewrite: Rewrite::ByHand,
};

pub(super) const LINT_MIN_PROBABILITY: Removal = Removal {
    file: ConfigFile::Manifest,
    found: |table| has_nested(table, "lint", "min_probability").then(|| "lint.min_probability".to_owned()),
    replacement: "set [lint] thresholds instead",
    rewrite: Rewrite::InPlace(write_lint_thresholds),
};

/// Rewrites `[lint] min_probability` as thresholds that pass a lint at that floor and fail it below, keeping the
/// comments on the old key.
fn write_lint_thresholds(document: &mut DocumentMut) -> Result<Vec<String>> {
    let Some(lint) = document.get_mut("lint").and_then(Item::as_table_like_mut) else {
        return Ok(Vec::new());
    };
    let comments = lint.key("min_probability").map(|key| key.leaf_decor().clone());
    let Some(Ok(floor)) = lint.remove("min_probability").map(Item::into_value) else {
        return Ok(Vec::new());
    };
    if lint.contains_key("thresholds") {
        return Ok(vec!["Deleted lint.min_probability, because [lint] thresholds already sets it.".to_owned()]);
    }
    let trailing = floor.decor().clone();
    let floor = floor.decorated("", "");
    let mut thresholds = Array::from_iter([threshold(floor, "pass"), threshold(0.into(), "fail")]);
    *thresholds.decor_mut() = trailing;
    lint.insert("thresholds", Item::Value(Value::Array(thresholds)));
    if let (Some(comments), Some(mut key)) = (comments, lint.key_mut("thresholds")) {
        *key.leaf_decor_mut() = comments;
    }
    Ok(vec!["Rewrote lint.min_probability as [lint] thresholds that fail a lint below it.".to_owned()])
}

fn threshold(at_least: Value, result: &str) -> Value {
    Value::InlineTable(InlineTable::from_iter([("at_least", at_least), ("result", Value::from(result))]))
}

fn found_spec_destination(table: &toml::Table) -> Option<String> {
    let value = table.get("spec")?.as_table()?.get("destination")?;
    Some(match value.as_str() {
        Some(dest) => format!("spec.destination = \"{dest}\""),
        None => "spec.destination".to_owned(),
    })
}

fn delete_spec_destination(document: &mut DocumentMut) -> Result<Vec<String>> {
    let Some(removed) =
        document.get_mut("spec").and_then(Item::as_table_like_mut).and_then(|spec| spec.remove("destination"))
    else {
        return Ok(Vec::new());
    };
    let sentence = match removed.as_str() {
        Some(dest) => {
            format!("Deleted [spec] destination = \"{dest}\" because specs now live in the issue's worktree.")
        }
        None => "Deleted [spec] destination because specs now live in the issue's worktree.".to_owned(),
    };
    Ok(vec![sentence])
}

/// Renames `[pickup]` to `[queue]`, keeping its keys and comments.
fn rename_pickup(document: &mut DocumentMut) -> Result<Vec<String>> {
    if document.contains_key("queue") {
        return Err(Error::Config(
            "the manifest has both [pickup] and [queue]: keep the conditions you want in [queue] by hand".to_owned(),
        ));
    }
    rename_key_in_place(document.as_table_mut(), "pickup", "queue");
    Ok(vec!["Renamed [pickup] to [queue].".to_owned()])
}

/// Moves `[tracker] project` to `[queue] project`. GitLab has no project filter, so its value has nowhere to go.
fn move_tracker_project(document: &mut DocumentMut) -> Result<Vec<String>> {
    let on_gitlab =
        document.get("tracker").and_then(|tracker| tracker.get("kind")).and_then(Item::as_str) == Some("gitlab");
    if on_gitlab {
        return Err(Error::Config(
            "tracker.project on GitLab has no [queue] project to move to: set [queue] labels or raw by hand".to_owned(),
        ));
    }
    let Some(project) = take_tracker_key(document, "project") else {
        return Ok(Vec::new());
    };
    put_queue_key(document, "project", project)
}

/// Moves `[tracker] assignee` to `[queue] assignee`, which takes a list.
fn move_tracker_assignee(document: &mut DocumentMut) -> Result<Vec<String>> {
    let Some(assignee) = take_tracker_key(document, "assignee") else {
        return Ok(Vec::new());
    };
    let listed = match assignee.as_str().map(str::to_owned) {
        Some(name) => Item::Value(Value::Array(Array::from_iter([name]))),
        None => assignee,
    };
    put_queue_key(document, "assignee", listed)
}

fn take_tracker_key(document: &mut DocumentMut, key: &str) -> Option<Item> {
    document.get_mut("tracker").and_then(Item::as_table_like_mut).and_then(|tracker| tracker.remove(key))
}

fn put_queue_key(document: &mut DocumentMut, key: &str, item: Item) -> Result<Vec<String>> {
    let queue = document
        .entry("queue")
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_like_mut()
        .ok_or_else(|| Error::Config(format!("queue is not a table, so tracker.{key} cannot move into it")))?;
    if queue.contains_key(key) {
        return Ok(vec![format!("Deleted tracker.{key}, because [queue] {key} already sets it.")]);
    }
    queue.insert(key, item);
    Ok(vec![format!("Moved tracker.{key} to [queue] {key}.")])
}
