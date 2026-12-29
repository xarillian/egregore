//! `[review] passes` as one list for every harness, which `[review.passes]` replaced with a list for each.

use toml_edit::{DocumentMut, Item, Table, TableLike, Value};

use super::machine::comment_lines;
use super::{ConfigFile, Removal, Rewrite};
use crate::config::{ReviewPasses, is_slash_command};
use crate::error::Result;

const PASSES: &str = "passes";
const REPLACEMENT: &str = "[review.passes] holds a list of steps for each harness, under claude, antigravity, and pi";
const MANIFEST_REVIEW: &[&str] = &["review"];
const MACHINE_REVIEW: &[&str] = &["defaults", "review"];

pub(super) const MANIFEST_LIST: Removal = Removal {
    file: ConfigFile::Manifest,
    found: |table| found_list(table, MANIFEST_REVIEW),
    replacement: REPLACEMENT,
    rewrite: Rewrite::InPlace(rewrite_manifest_list),
};

pub(super) const MACHINE_LIST: Removal = Removal {
    file: ConfigFile::Machine,
    found: |table| found_list(table, MACHINE_REVIEW),
    replacement: REPLACEMENT,
    rewrite: Rewrite::InPlace(|document| rewrite_list(document, MACHINE_REVIEW)),
};

/// Returns the dotted key of the `passes` list under `review`, the path of its table. A list of anything but strings
/// never loaded, so its error stays the one that names the type.
fn found_list(table: &toml::Table, review: &[&str]) -> Option<String> {
    let holder = review.iter().try_fold(table, |table, name| table.get(*name)?.as_table())?;
    let steps = holder.get(PASSES)?.as_array()?;
    steps.iter().all(toml::Value::is_str).then(|| format!("{} as one list", dotted(review)))
}

fn dotted(review: &[&str]) -> String {
    format!("{}.{PASSES}", review.join("."))
}

pub(super) fn rewrite_manifest_list(document: &mut DocumentMut) -> Result<Vec<String>> {
    rewrite_list(document, MANIFEST_REVIEW)
}

fn rewrite_list(document: &mut DocumentMut, review: &[&str]) -> Result<Vec<String>> {
    let root: &mut dyn TableLike = document.as_table_mut();
    let holder = review.iter().try_fold(root, |table, name| table.get_mut(name)?.as_table_like_mut());
    let Some(holder) = holder else {
        return Ok(Vec::new());
    };
    let above = comment_lines(holder.key(PASSES).and_then(|key| key.leaf_decor().prefix()));
    let Some(Ok(list)) = holder.remove(PASSES).map(Item::into_value) else {
        return Ok(Vec::new());
    };
    let (mut passes, reach) = by_harness(list);
    if !above.is_empty() {
        passes.decor_mut().set_prefix(format!("\n{above}"));
    }
    holder.insert(PASSES, Item::Table(passes));
    Ok(vec![format!("Rewrote {} as [{}]. {reach}", dotted(review), dotted(review))])
}

/// Adds `list` to `passes`, a `[review.passes]` table, under each harness that gets it and that the table leaves out.
/// Returns those harnesses.
pub(super) fn add_left_out(passes: &mut dyn TableLike, list: &Value) -> Vec<String> {
    let (moved, _) = by_harness(list.clone());
    let mut added = Vec::new();
    for (harness, steps) in moved {
        if !passes.contains_key(&harness) {
            passes.insert(&harness, steps);
            added.push(harness.to_string());
        }
    }
    added
}

/// Returns `[review.passes]` with `list` under each harness that gets it, and the sentence that names them. Every
/// harness gets it, unless a step is a slash command. The comment after the list stays with the `claude` key.
fn by_harness(list: Value) -> (Table, &'static str) {
    let has_command = list.as_array().is_some_and(|steps| steps.iter().filter_map(Value::as_str).any(is_slash_command));
    let mut passes = Table::new();
    if has_command {
        passes.insert(ReviewPasses::CLAUDE, Item::Value(list));
        let reach = "The list went to claude only, because a slash command may not exist in another harness. \
                     antigravity and pi now use their defaults.";
        return (passes, reach);
    }
    let without_comment = list.clone().decorated(" ", "");
    passes.insert(ReviewPasses::CLAUDE, Item::Value(list));
    for harness in [ReviewPasses::ANTIGRAVITY, ReviewPasses::PI] {
        passes.insert(harness, Item::Value(without_comment.clone()));
    }
    (passes, "The list went to claude, antigravity, and pi.")
}
