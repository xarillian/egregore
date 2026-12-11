//! Keys removed from or reshaped in the machine config and the project manifest. Each one has the error that loading
//! reports and the rewrite that `egregore config migrate` applies, so no removal ships without its upgrade.

mod agents;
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
    /// Returns the old key or shape a parsed file still has, as the load error names it.
    found: fn(&toml::Table) -> Option<String>,
    /// Says what replaced the old key or shape.
    replacement: &'static str,
    rewrite: Rewrite,
}

/// How `egregore config migrate` rewrites a removal. Each rewrite returns one sentence per change.
enum Rewrite {
    /// Rewrites the file in place.
    InPlace(fn(&mut DocumentMut) -> Result<Vec<String>>),
    /// Takes entries out of a manifest for the machine config to receive.
    ToMachine(fn(&mut DocumentMut, &mut Vec<agents::MovedPath>) -> Result<Vec<String>>),
}

/// Every removal, in the order `migrate` applies them. The keyed tables come first, because the demiurge rewrite reads
/// `[harnesses.<name>]`.
const REMOVALS: [Removal; 10] = [
    machine::PROJECTS,
    machine::HARNESSES,
    machine::STRATA,
    machine::ROUTING,
    machine::DIGEST_HOUR,
    machine::WORKTREE_BASE_DIR,
    demiurge::HARNESS_AND_MODELS,
    manifest::TRACKER_PROJECT,
    manifest::TRACKER_ASSIGNEE,
    agents::MACHINE_PATHS,
];

/// One file for `egregore config migrate` to rewrite.
#[derive(Debug, Clone, Copy)]
pub struct ConfigText<'a> {
    pub file: ConfigFile,
    /// Names the file in errors and in the sentences of other files that receive its entries.
    pub name: &'a str,
    pub text: &'a str,
}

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
    match removals(file).find_map(|removal| Some(((removal.found)(table)?, removal.replacement))) {
        None => Ok(()),
        Some((old, replacement)) => Err(Error::Config(format!(
            "egregore no longer reads {old}: {replacement}. Run `egregore config migrate` to rewrite the file"
        ))),
    }
}

/// Rewrites every removed key or shape in `files`, keeping the layout and the comments away from the rewritten keys,
/// then checks that each result loads. Returns one migration per file, in order. Manifest paths on the machine move
/// into the machine config, so it must be among `files` when a manifest names one.
///
/// # Errors
///
/// Returns [`Error::Config`], naming the file, when a file is not TOML, when a rewrite cannot carry a value over, or
/// when a rewritten file still fails to load. A failure in one file migrates none, since values may move between them.
pub fn migrate(files: &[ConfigText<'_>]) -> Result<Vec<Migration>> {
    let mut moved = Vec::new();
    let mut migrations = files
        .iter()
        .map(|config| {
            let mut moved_here = Vec::new();
            let migration = rewrite_one(config.file, config.text, &mut moved_here).map_err(|err| named(config, err))?;
            moved.extend(moved_here.into_iter().map(|path| path.from(config.name)));
            Ok(migration)
        })
        .collect::<Result<Vec<(DocumentMut, Vec<String>)>>>()?;
    if !moved.is_empty() {
        let machine = files
            .iter()
            .position(|config| config.file == ConfigFile::Machine)
            .ok_or_else(|| Error::Config(agents::NO_MACHINE_CONFIG.to_owned()))?;
        let (document, changes) = &mut migrations[machine];
        changes.extend(agents::receive(document, &moved).map_err(|err| named(&files[machine], err))?);
    }
    files
        .iter()
        .zip(migrations)
        .map(|(config, (document, changes))| {
            let text = document.to_string();
            still_loads(config.file, &text).map_err(|err| named(config, err))?;
            Ok(Migration { text, changes })
        })
        .collect()
}

fn rewrite_one(file: ConfigFile, text: &str, moved: &mut Vec<agents::MovedPath>) -> Result<(DocumentMut, Vec<String>)> {
    let mut document: DocumentMut =
        text.parse().map_err(|err| Error::Config(format!("cannot migrate a file that is not TOML: {err}")))?;
    let mut changes = Vec::new();
    for removal in removals(file) {
        if (removal.found)(&parsed(&document)?).is_some() {
            changes.extend(match removal.rewrite {
                Rewrite::InPlace(rewrite) => rewrite(&mut document)?,
                Rewrite::ToMachine(rewrite) => rewrite(&mut document, moved)?,
            });
        }
    }
    Ok((document, changes))
}

fn named(config: &ConfigText<'_>, err: Error) -> Error {
    let message = if let Error::Config(message) = err { message } else { err.to_string() };
    Error::Config(format!("{}: {message}", config.name))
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
