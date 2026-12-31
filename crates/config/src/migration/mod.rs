//! Keys removed from or reshaped in the machine config and the project manifest. Each one has the error that loading
//! reports, and says whether `egregore config migrate` rewrites it or the maintainer does.

mod aeon;
mod agents;
mod archon_budget;
mod archon_limits;
mod handoff_tokens;
mod machine;
mod manifest;
mod mcp;
mod priorities;
mod review_passes;
mod settings;
mod spec_review;

#[cfg(test)]
mod tests;

use std::path::PathBuf;

use toml_edit::{DocumentMut, InlineTable, Item, Key, Table, Value};

use crate::archon_files::ArchonFiles;
use crate::edit;
use crate::error::{Error, Result};

/// A kind of configuration file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigFile {
    /// The machine config, `~/.config/egregore/config.toml`.
    Machine,
    /// A repository's project manifest, `.agents/egregore.toml`.
    Manifest,
    /// An archon's own file, `<name>.toml`, on the machine or in a repository. `egregore config migrate` does not rewrite
    /// one, so a removed key there fails to load as an unknown field.
    Archon,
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
    /// Rewrites the machine config in place, after it loads the file together with the machine's archon files.
    BesideArchons(fn(&mut DocumentMut, &ArchonFiles) -> Result<Vec<String>>),
    /// Takes entries out of a manifest for the machine config to receive.
    ToMachine(fn(&mut DocumentMut, &mut Vec<agents::MovedPath>) -> Result<Vec<String>>),
    /// Takes keys out of the machine config for every manifest to receive.
    ToManifests(fn(&mut DocumentMut, &mut Vec<settings::MovedSetting>) -> Result<Vec<String>>),
    /// Leaves the file to the maintainer, whom the load error tells what to write.
    ByHand,
}

/// What rewrites took out of one file for the others to receive.
#[derive(Default)]
struct Carried {
    paths: Vec<agents::MovedPath>,
    settings: Vec<settings::MovedSetting>,
}

/// Every removal, in the order `migrate` applies them. The keyed tables come first, because the aeon rewrite reads
/// `[harnesses.<name>]`, and the handoff keys come last, because their rewrite loads the whole file. Legacy
/// `[demiurge]` sub-migrations run before renaming `[demiurge]` to `[aeon]`, and `[agents.demiurge]` renames before
/// machine-path extraction so moved paths carry role `aeon`. `[pickup]` becomes `[queue]` before keys move into it.
const REMOVALS: [Removal; 33] = [
    machine::PROJECTS,
    machine::HARNESSES,
    machine::STRATA,
    machine::ROUTING,
    machine::WORKTREE_BASE_DIR,
    machine::NOTIFY_DISCORD,
    aeon::HARNESS_AND_MODELS,
    settings::PROJECT_SETTINGS,
    spec_review::MACHINE_MINUTES,
    aeon::TABLE,
    aeon::SHOW,
    aeon::INTERFACE_SETTINGS,
    aeon::ROLE_SLOTS,
    aeon::AGENTS_MACHINE,
    manifest::PICKUP,
    manifest::TRACKER_PROJECT,
    manifest::TRACKER_ASSIGNEE,
    priorities::PRIORITY_KEYS,
    manifest::SPEC_DESTINATION,
    spec_review::MANIFEST_MINUTES,
    aeon::AGENTS_MANIFEST,
    agents::MACHINE_PATHS,
    mcp::EXCLUDE_MCP_SERVERS_MACHINE,
    mcp::EXCLUDE_MCP_SERVERS_MANIFEST,
    archon_limits::ARCHON_LIMITS,
    archon_budget::ARCHON_WAKES,
    archon_budget::ARCHON_BUDGET,
    manifest::LINT_MIN_PROBABILITY,
    manifest::REVIEW_MIN_PROBABILITY,
    manifest::DEFAULT_REVIEW_MIN_PROBABILITY,
    review_passes::MANIFEST_LIST,
    review_passes::MACHINE_LIST,
    handoff_tokens::HANDOFF_TOKENS,
];

/// Starts the first line that Taplo and Tombi read the file's schema URL from.
const SCHEMA_LINE_PREFIX: &str = "#:schema";

/// One file for `egregore config migrate` to rewrite.
#[derive(Debug, Clone, Copy)]
pub struct ConfigText<'a> {
    pub file: ConfigFile,
    /// Names the file in errors and in the sentences of other files that receive its entries.
    pub name: &'a str,
    pub text: &'a str,
}

/// A project the machine config lists whose manifest is not on disk.
#[derive(Debug, Clone)]
pub struct MissingManifest {
    /// The project's checkout path, as the machine config lists it.
    pub project: PathBuf,
    /// The manifest path that was looked for.
    pub manifest: PathBuf,
}

/// The rewritten text of one file and the changes that produced it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Migration {
    /// The file's text after every rewrite. It equals the input when `changes` is empty.
    pub text: String,
    /// One sentence per change, in the order the rewrites ran.
    pub changes: Vec<String>,
}

/// Returns the checkout path of each project a machine config lists, whether it keys `[projects]` by repository or
/// still lists `[[projects]]`, so `egregore config migrate` finds their manifests before it migrates the file.
#[must_use]
pub fn listed_project_paths(machine_text: &str) -> Vec<PathBuf> {
    let Ok(table) = toml::from_str::<toml::Table>(machine_text) else {
        return Vec::new();
    };
    let entries: Vec<&toml::Value> = match table.get("projects") {
        Some(toml::Value::Array(entries)) => entries.iter().collect(),
        Some(toml::Value::Table(entries)) => entries.values().collect(),
        _ => Vec::new(),
    };
    entries.into_iter().filter_map(|entry| entry.get("path")?.as_str()).map(PathBuf::from).collect()
}

/// Refuses a parsed `file` that still has a removed key or shape, naming its replacement, and `egregore config migrate`
/// where that rewrites it.
///
/// # Errors
///
/// Returns [`Error::Config`] for the first removed key or shape that `table` holds.
pub(crate) fn reject_removed(file: ConfigFile, table: &toml::Table) -> Result<()> {
    match removals(file).find_map(|removal| Some(((removal.found)(table)?, removal))) {
        None => Ok(()),
        Some((old, Removal { replacement, rewrite, .. })) => {
            let upgrade = match rewrite {
                Rewrite::InPlace(_) | Rewrite::BesideArchons(_) | Rewrite::ToMachine(_) | Rewrite::ToManifests(_) => {
                    ". Run `egregore config migrate` to rewrite the file"
                }
                Rewrite::ByHand => "",
            };
            Err(Error::Config(format!("egregore no longer reads {old}: {replacement}{upgrade}")))
        }
    }
}

/// Rewrites every removed key or shape in `files`, keeping the layout and the comments away from the rewritten keys,
/// then checks that each result loads. Returns one migration per file, in order. Manifest paths on the machine move
/// into the machine config, so it must be among `files` when a manifest names one. Review and CI repair settings move
/// from the machine config into every manifest among `files`, so at least one must be there, and `missing` must be
/// empty, when the machine config sets one to other than its default. The machine config loads together with `archons`.
///
/// # Errors
///
/// Returns [`Error::Config`], naming the file, when a file is not TOML, when a rewrite cannot carry a value over, or
/// when a rewritten file still fails to load. Returns it too when a setting moves and a listed project in `missing`
/// has no manifest to receive it. A failure in one file migrates none, since values may move between them.
pub fn migrate(files: &[ConfigText<'_>], missing: &[MissingManifest], archons: &ArchonFiles) -> Result<Vec<Migration>> {
    let mut carried = Carried::default();
    let mut migrations = files
        .iter()
        .map(|config| {
            let mut here = Carried::default();
            let migration = rewrite_one(config, archons, &mut here).map_err(|err| named(config, err))?;
            carried.paths.extend(here.paths.into_iter().map(|path| path.from(config.name)));
            carried.settings.extend(here.settings.into_iter().map(|setting| setting.from(config.name)));
            Ok(migration)
        })
        .collect::<Result<Vec<(DocumentMut, Vec<String>)>>>()?;
    let receivers = |file: ConfigFile| files.iter().enumerate().filter(move |(_, config)| config.file == file);
    if !carried.paths.is_empty() {
        let (machine, config) =
            receivers(ConfigFile::Machine).next().ok_or_else(|| Error::Config(agents::NO_MACHINE_CONFIG.to_owned()))?;
        let (document, changes) = &mut migrations[machine];
        changes.extend(agents::receive(document, &carried.paths).map_err(|err| named(config, err))?);
    }
    if !carried.settings.is_empty() {
        if !missing.is_empty() {
            return Err(Error::Config(settings::missing_manifests(&carried.settings, missing)));
        }
        let manifests: Vec<_> = receivers(ConfigFile::Manifest).collect();
        if manifests.is_empty() {
            return Err(Error::Config(settings::no_manifest(&carried.settings)));
        }
        for (manifest, config) in manifests {
            let (document, changes) = &mut migrations[manifest];
            changes.extend(settings::receive(document, &carried.settings).map_err(|err| named(config, err))?);
        }
    }
    files
        .iter()
        .zip(migrations)
        .map(|(config, (document, mut changes))| {
            let text = with_schema_line(config, document.to_string(), &mut changes);
            still_loads(config.file, &text, archons).map_err(|err| named(config, err))?;
            Ok(Migration { text, changes })
        })
        .collect()
}

/// Returns `migrated` with the input's `#:schema` first line, or with one pointing at the schema on `main` when the
/// input had none. A first-line comment belongs to the first key's decor, so a rewrite that removes that key takes the
/// user's line with it.
fn with_schema_line(config: &ConfigText<'_>, migrated: String, changes: &mut Vec<String>) -> String {
    let original = config.text.lines().next().filter(|line| line.starts_with(SCHEMA_LINE_PREFIX));
    match original {
        Some(line) if migrated.starts_with(line) => migrated,
        Some(line) => format!("{line}\n{migrated}"),
        None => {
            changes.push("Added a #:schema line that points editors at the file's schema.".to_owned());
            format!("{SCHEMA_LINE_PREFIX} {}\n{migrated}", crate::schema::url(config.file))
        }
    }
}

fn rewrite_one(
    config: &ConfigText<'_>,
    archons: &ArchonFiles,
    carried: &mut Carried,
) -> Result<(DocumentMut, Vec<String>)> {
    let mut document: DocumentMut =
        config.text.parse().map_err(|err| Error::Config(format!("cannot migrate a file that is not TOML: {err}")))?;
    let mut changes = Vec::new();
    for removal in removals(config.file) {
        if (removal.found)(&parsed(&document)?).is_some() {
            changes.extend(match removal.rewrite {
                Rewrite::InPlace(rewrite) => rewrite(&mut document)?,
                Rewrite::BesideArchons(rewrite) => rewrite(&mut document, archons)?,
                Rewrite::ToMachine(rewrite) => rewrite(&mut document, &mut carried.paths)?,
                Rewrite::ToManifests(rewrite) => rewrite(&mut document, &mut carried.settings)?,
                Rewrite::ByHand => Vec::new(),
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

pub(super) fn parsed(document: &DocumentMut) -> Result<toml::Table> {
    toml::from_str(&document.to_string()).map_err(|err| Error::Config(format!("a rewrite left invalid TOML: {err}")))
}

fn still_loads(file: ConfigFile, text: &str, archons: &ArchonFiles) -> Result<()> {
    edit::check(file, text, archons)
        .map_err(|err| Error::Config(format!("after migrating, the file still does not load: {err}")))
}

/// Renames `old_key` to `new_key` in `table` while keeping the entry's position and comments intact.
fn rename_key_in_place(table: &mut Table, old_key: &str, new_key: &str) {
    let entries: Vec<(String, toml_edit::Key, Item)> = table
        .iter()
        .map(|(k, v)| {
            let key = table.key(k).cloned().unwrap_or_else(|| toml_edit::Key::new(k));
            (k.to_owned(), key, v.clone())
        })
        .collect();
    let mut rebuilt = Table::new();
    rebuilt.set_implicit(table.is_implicit());
    rebuilt.set_dotted(table.is_dotted());
    rebuilt.set_position(table.position());
    *rebuilt.decor_mut() = table.decor().clone();
    for (name, old_k, item) in entries {
        if name == old_key {
            let mut renamed = toml_edit::Key::new(new_key);
            *renamed.leaf_decor_mut() = old_k.leaf_decor().clone();
            rebuilt.insert_formatted(&renamed, item);
        } else {
            rebuilt.insert_formatted(&old_k, item);
        }
    }
    *table = rebuilt;
}

/// Renames `old_key` to `new_key` in `item`, a table of either form, while keeping the entry's position.
fn rename_in_place(item: &mut Item, old_key: &str, new_key: &str) {
    match item {
        Item::Table(table) => rename_key_in_place(table, old_key, new_key),
        Item::Value(Value::InlineTable(table)) => rename_inline_key_in_place(table, old_key, new_key),
        Item::None | Item::Value(_) | Item::ArrayOfTables(_) => {}
    }
}

/// Renames `old_key` to `new_key` in an inline table while keeping the entry's position.
fn rename_inline_key_in_place(table: &mut InlineTable, old_key: &str, new_key: &str) {
    let names: Vec<String> = table.iter().map(|(name, _)| name.to_owned()).collect();
    // Take out and put back every entry in order, so the renamed one keeps its place.
    for name in names {
        let Some((key, value)) = table.remove_entry(&name) else {
            continue;
        };
        if name == old_key {
            let mut renamed = Key::new(new_key);
            *renamed.leaf_decor_mut() = key.leaf_decor().clone();
            table.insert_formatted(&renamed, value);
        } else {
            table.insert_formatted(&key, value);
        }
    }
}

/// Returns whether `table` holds `key` as an array, the shape `[[key]]` parses to.
fn is_array(table: &toml::Table, key: &str) -> bool {
    matches!(table.get(key), Some(toml::Value::Array(_)))
}

/// Returns whether `table` holds a table at `outer` that has `inner`.
fn has_nested(table: &toml::Table, outer: &str, inner: &str) -> bool {
    table.get(outer).and_then(toml::Value::as_table).is_some_and(|outer| outer.contains_key(inner))
}
