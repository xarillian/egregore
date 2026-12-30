//! Machine config keys that say how a repository's work is reviewed or repaired. Each project's manifest holds them
//! now, so projects on one machine can differ.

use toml_edit::{DocumentMut, Item, TableLike, Value};

use super::{ConfigFile, MissingManifest, Removal, Rewrite, parsed, priorities, review_passes};
use crate::config::{DEFAULT_CI_REPAIR_DELAY_MINUTES, DEFAULT_MAX_CI_REPAIR_ATTEMPTS, ReviewConfig};
use crate::edit::implicit_table;
use crate::error::{Error, Result};

pub(super) const PROJECT_SETTINGS: Removal = Removal {
    file: ConfigFile::Machine,
    found: first_project_setting,
    replacement: "each project's .agents/egregore.toml sets it, as [review.passes], [review] thorough_priorities, \
                                    [ci] repair_delay_minutes, or [ci] max_repair_attempts",
    rewrite: Rewrite::ToManifests(take_project_settings),
};

/// A machine config key and the manifest key that replaced it.
struct Move {
    /// The machine config table that held the key, or `None` for the top level.
    table: Option<&'static str>,
    old: &'static str,
    new_table: &'static str,
    new_key: &'static str,
    /// Returns the value the key defaulted to, which needs no manifest entry.
    default: fn() -> Option<toml::Value>,
}

impl Move {
    fn qualified_old(&self) -> String {
        self.table.map_or_else(|| self.old.to_owned(), |table| format!("{table}.{}", self.old))
    }
}

const THOROUGH_PRIORITIES: &str = "thorough_priorities";

const MOVES: [Move; 4] = [
    Move {
        table: Some("demiurge"),
        old: "review_passes",
        new_table: "review",
        new_key: "passes",
        default: || toml::Value::try_from(ReviewConfig::default().passes.claude).ok(),
    },
    Move {
        table: Some("demiurge"),
        old: "thorough_priorities",
        new_table: "review",
        new_key: THOROUGH_PRIORITIES,
        default: || toml::Value::try_from(ReviewConfig::default().thorough_priorities).ok(),
    },
    Move {
        table: None,
        old: "ci_repair_delay_minutes",
        new_table: "ci",
        new_key: "repair_delay_minutes",
        default: || toml::Value::try_from(DEFAULT_CI_REPAIR_DELAY_MINUTES).ok(),
    },
    Move {
        table: None,
        old: "max_ci_repair_attempts",
        new_table: "ci",
        new_key: "max_repair_attempts",
        default: || toml::Value::try_from(DEFAULT_MAX_CI_REPAIR_ATTEMPTS).ok(),
    },
];

/// A machine config value on its way to every manifest.
#[derive(Debug, Clone)]
pub(super) struct MovedSetting {
    old: String,
    new_table: &'static str,
    new_key: &'static str,
    value: Value,
    /// Names the machine config the value came from.
    source: String,
}

impl MovedSetting {
    /// Returns the setting as taken out of the machine config named `source`.
    pub(super) fn from(self, source: &str) -> Self {
        Self { source: source.to_owned(), ..self }
    }

    /// Returns the value without the comment it carries.
    fn shown(&self) -> String {
        self.value.clone().decorated("", "").to_string()
    }
}

/// Returns the error for settings that have no manifest to move to.
pub(super) fn no_manifest(settings: &[MovedSetting]) -> String {
    format!(
        "the machine config sets {}, which each project's manifest holds now, and there is no manifest to move it to: \
         run from a project checkout or pass --manifest",
        named(settings)
    )
}

/// Returns the error for settings that some listed projects have no manifest to receive.
pub(super) fn missing_manifests(settings: &[MovedSetting], missing: &[MissingManifest]) -> String {
    let projects: Vec<String> = missing
        .iter()
        .map(|project| format!("{} (looked for {})", project.project.display(), project.manifest.display()))
        .collect();
    format!(
        "the machine config sets {}, which each project's manifest holds now, and these projects it lists have no \
         manifest to move it to: {}. Create each manifest, or correct or remove the project in the machine config",
        named(settings),
        projects.join(", ")
    )
}

fn named(settings: &[MovedSetting]) -> String {
    let named: Vec<String> = settings.iter().map(|setting| format!("{} = {}", setting.old, setting.shown())).collect();
    named.join(", ")
}

fn old_value<'a>(table: &'a toml::Table, setting: &Move) -> Option<&'a toml::Value> {
    match setting.table {
        None => table.get(setting.old),
        Some(outer) => table.get(outer)?.as_table()?.get(setting.old),
    }
}

fn first_project_setting(table: &toml::Table) -> Option<String> {
    MOVES.iter().find(|setting| old_value(table, setting).is_some()).map(Move::qualified_old)
}

/// Takes each moved key out of the machine config. A key that set its default is only deleted, since every manifest
/// already gets the default.
fn take_project_settings(document: &mut DocumentMut, moved: &mut Vec<MovedSetting>) -> Result<Vec<String>> {
    let table = parsed(document)?;
    let mut changes = Vec::new();
    for setting in &MOVES {
        let Some(old) = old_value(&table, setting) else {
            continue;
        };
        let holder: Option<&mut dyn TableLike> = match setting.table {
            None => Some(document.as_table_mut()),
            Some(outer) => document.get_mut(outer).and_then(Item::as_table_like_mut),
        };
        let Some(Item::Value(mut value)) = holder.and_then(|holder| holder.remove(setting.old)) else {
            continue;
        };
        // Keep the trailing comment, so a reason given for the value moves with it.
        value.decor_mut().set_prefix(" ");
        if Some(old) == (setting.default)().as_ref() {
            changes.push(format!("Deleted {}, which set its default.", setting.qualified_old()));
            continue;
        }
        let setting = MovedSetting {
            old: setting.qualified_old(),
            new_table: setting.new_table,
            new_key: setting.new_key,
            value,
            source: String::new(),
        };
        changes.push(format!(
            "Moved {} = {} to [{}] {} in each project's manifest.",
            setting.old,
            setting.shown(),
            setting.new_table,
            setting.new_key
        ));
        moved.push(setting);
    }
    Ok(changes)
}

/// Adds each moved setting to the manifest, unless the manifest already sets it. Rewrites a moved `passes` list as
/// `[review.passes]` and gives moved priorities the project's names, since the manifest's own rewrites ran before they
/// arrived.
pub(super) fn receive(document: &mut DocumentMut, settings: &[MovedSetting]) -> Result<Vec<String>> {
    let mut changes = Vec::new();
    for setting in settings {
        let holder = document
            .entry(setting.new_table)
            .or_insert_with(|| Item::Table(implicit_table()))
            .as_table_like_mut()
            .ok_or_else(|| Error::Config(format!("{} is not a table", setting.new_table)))?;
        if let Some(held) = holder.get_mut(setting.new_key) {
            // Only `[review.passes]` is a table, and each harness it leaves out still needs the moved list.
            let added = held.as_table_like_mut().map(|passes| review_passes::add_left_out(passes, &setting.value));
            if let Some(harnesses) = added.filter(|harnesses| !harnesses.is_empty()) {
                changes.push(format!(
                    "Added {} to [review.passes] for {}, from {} in {}.",
                    setting.shown(),
                    harnesses.join(", "),
                    setting.old,
                    setting.source
                ));
                continue;
            }
            changes.push(format!(
                "Kept [{}] {}, which already overrides {} from {}.",
                setting.new_table, setting.new_key, setting.old, setting.source
            ));
            continue;
        }
        holder.insert(setting.new_key, Item::Value(setting.value.clone()));
        changes.push(format!(
            "Added [{}] {} = {}, from {} in {}.",
            setting.new_table,
            setting.new_key,
            setting.shown(),
            setting.old,
            setting.source
        ));
        if setting.new_key == THOROUGH_PRIORITIES {
            changes.extend(priorities::rename_thorough_priorities(document));
        }
    }
    if (review_passes::MANIFEST_LIST.found)(&parsed(document)?).is_some() {
        changes.extend(review_passes::rewrite_manifest_list(document)?);
    }
    Ok(changes)
}
