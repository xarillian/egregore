//! Keys removed from or reshaped in the machine config and the project manifest. Each one has the error that loading
//! reports and the rewrite that `egregore config migrate` applies, so no removal ships without its upgrade.

mod demiurge;
mod machine;
mod manifest;

#[cfg(test)]
mod tests;

use toml_edit::DocumentMut;

use crate::config::ProjectConfig;
use crate::daemon::DaemonConfig;
use crate::error::{Error, Result};

/// A configuration file that `egregore config migrate` rewrites.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigFile {
    /// The machine config, `~/.config/egregore/config.toml`.
    Machine,
    /// A repository's project manifest, `.agents/egregore.toml`.
    Manifest,
}

/// A key or shape that no longer loads, and how `egregore config migrate` rewrites it.
struct Removal {
    file: ConfigFile,
    /// Names the old key or shape in the load error.
    old: &'static str,
    /// Says what replaced the old key or shape.
    replacement: &'static str,
    /// Returns whether a parsed file still has the old key or shape.
    present: fn(&toml::Table) -> bool,
    /// Rewrites the old key or shape in place and returns one sentence per change.
    rewrite: fn(&mut DocumentMut) -> Result<Vec<String>>,
}

/// Every removal, in the order `migrate` applies them. The keyed tables come first, because the demiurge rewrite reads
/// `[harnesses.<name>]`.
const REMOVALS: [Removal; 9] = [
    machine::PROJECTS,
    machine::HARNESSES,
    machine::STRATA,
    machine::ROUTING,
    machine::DIGEST_HOUR,
    machine::WORKTREE_BASE_DIR,
    demiurge::HARNESS_AND_MODELS,
    manifest::TRACKER_PROJECT,
    manifest::TRACKER_ASSIGNEE,
];

/// The rewritten text of one file and the changes that produced it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Migration {
    /// The file's text after every rewrite. It equals the input when `changes` is empty.
    pub text: String,
    /// One sentence per change, in the order the rewrites ran.
    pub changes: Vec<String>,
}

/// Refuses a parsed `file` that still has a removed key or shape, naming its replacement and `egregore config migrate`.
///
/// # Errors
///
/// Returns [`Error::Config`] for the first removed key or shape that `table` holds.
pub(crate) fn reject_removed(file: ConfigFile, table: &toml::Table) -> Result<()> {
    match removals(file).find(|removal| (removal.present)(table)) {
        None => Ok(()),
        Some(removal) => Err(Error::Config(format!(
            "egregore no longer reads {}: {}. Run `egregore config migrate` to rewrite the file",
            removal.old, removal.replacement
        ))),
    }
}

/// Rewrites every removed key or shape in `text`, keeping the layout and the comments away from the rewritten keys,
/// then checks that the result loads.
///
/// # Errors
///
/// Returns [`Error::Config`] when `text` is not TOML, when a rewrite cannot carry a value over, or when the rewritten
/// file still fails to load.
pub fn migrate(file: ConfigFile, text: &str) -> Result<Migration> {
    let mut document: DocumentMut =
        text.parse().map_err(|err| Error::Config(format!("cannot migrate a file that is not TOML: {err}")))?;
    let mut changes = Vec::new();
    for removal in removals(file) {
        if (removal.present)(&parsed(&document)?) {
            changes.extend((removal.rewrite)(&mut document)?);
        }
    }
    let text = document.to_string();
    still_loads(file, &text)?;
    Ok(Migration { text, changes })
}

fn removals(file: ConfigFile) -> impl Iterator<Item = &'static Removal> {
    REMOVALS.iter().filter(move |removal| removal.file == file)
}

fn parsed(document: &DocumentMut) -> Result<toml::Table> {
    toml::from_str(&document.to_string()).map_err(|err| Error::Config(format!("a rewrite left invalid TOML: {err}")))
}

fn still_loads(file: ConfigFile, text: &str) -> Result<()> {
    let loaded = match file {
        ConfigFile::Machine => DaemonConfig::parse(text).map(drop),
        ConfigFile::Manifest => ProjectConfig::parse(text).map(drop),
    };
    loaded.map_err(|err| Error::Config(format!("after migrating, the file still does not load: {err}")))
}

/// Returns whether `table` holds `key` as an array, the shape `[[key]]` parses to.
fn is_array(table: &toml::Table, key: &str) -> bool {
    matches!(table.get(key), Some(toml::Value::Array(_)))
}

/// Returns whether `table` holds a table at `outer` that has `inner`.
fn has_nested(table: &toml::Table, outer: &str, inner: &str) -> bool {
    table.get(outer).and_then(toml::Value::as_table).is_some_and(|outer| outer.contains_key(inner))
}
