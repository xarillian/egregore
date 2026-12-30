//! The effective value of every key in a configuration file: what the file sets, at which line, and the defaults it
//! leaves in place. `egregore config show` prints them.

use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};

use egregore_contracts::ContextLimit;
use toml_edit::{Document, Item, TableLike};

use super::{KeyDoc, NAME, keys, leaves};
use crate::archon_files::MachineText;
use crate::config::{ForgeKind, ManifestDefaults, ReviewRuns};
use crate::edit::Step;
use crate::error::{Error, Result};
use crate::machine::DaemonConfig;
use crate::migration::ConfigFile;
use crate::persistent::ArchonConfig;
use crate::roles::Role;

/// One key's effective value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
    /// The dotted key, with the names the file chose, such as `projects."acme/app".path` or `role_slots[0].harness`.
    pub key: String,
    /// The value as TOML.
    pub value: String,
    pub source: Source,
}

/// Where a setting's value comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The file sets it at this 1-based line.
    Line(usize),
    /// The manifest leaves it out, and inherits it from this 1-based line of the machine config's `[defaults]`.
    Defaults(usize),
    /// The manifest leaves it out, and the review workflow in its checkout decides it.
    ReviewWorkflow,
    /// The file leaves it out, and egregore uses its default.
    Default,
}

/// Returns every key `text` sets, and every default it leaves in place, in schema order.
///
/// A key under a table the file leaves out prints its default, except where the table's absence means something of its
/// own. In the machine config, an `Option` table such as `[aeon]` turns a feature on by being present. A manifest
/// table falls back to its defaults either way. Under a missing table, empty defaults such as `[]` are left out too.
///
/// # Errors
///
/// Returns [`Error::Config`] if `text` is not TOML.
pub fn effective(file: ConfigFile, text: &str) -> Result<Vec<Setting>> {
    Ok(fields(file, text)?.into_iter().map(|field| field.setting).collect())
}

/// A setting with what an editor needs to change it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub setting: Setting,
    /// Leads from the top of the file to the value.
    pub steps: Vec<Step>,
    pub doc: KeyDoc,
}

/// Returns the settings [`effective`] returns, each with its place in the file and its schema entry.
///
/// # Errors
///
/// Returns [`Error::Config`] if `text` is not TOML.
pub fn fields(file: ConfigFile, text: &str) -> Result<Vec<Field>> {
    walk_fields(file, text, None)
}

/// Returns the settings of the manifest `text` as it runs over the `[defaults]` of `machine`, a machine config, when
/// there is one. An inherited setting names its line in `machine`, and its steps still lead to the key in
/// the manifest.
///
/// # Errors
///
/// Returns [`Error::Config`] if `text` is not TOML or `machine` does not load as a machine config.
pub fn layered_fields(text: &str, machine: Option<MachineText<'_>>) -> Result<Vec<Field>> {
    let Some(machine) = machine else {
        return fields(ConfigFile::Manifest, text);
    };
    let inherited = Inherited {
        defaults: machine.parse()?.defaults,
        manifest: toml::from_str(text).map_err(|err| Error::Config(format!("cannot parse the file: {err}")))?,
        machine: parse_document(machine.text)?,
    };
    walk_fields(ConfigFile::Manifest, text, Some(&inherited))
}

/// Returns the [`layered_fields`] of the manifest `text` at `path`, with `review.runs` as the checkout that holds the
/// manifest decides it.
///
/// # Errors
///
/// Returns [`Error::Config`] as [`layered_fields`] does, and when the checkout's CI file cannot be read.
pub fn checkout_fields(path: &Path, text: &str, machine: Option<MachineText<'_>>) -> Result<Vec<Field>> {
    let mut fields = layered_fields(text, machine)?;
    let own = |field: &Field| matches!(field.setting.source, Source::Line(_));
    let forge = fields.iter().find(|field| field.setting.key == "forge.kind").map(Field::text);
    let forge = [ForgeKind::GitHub, ForgeKind::GitLab, ForgeKind::Forgejo]
        .into_iter()
        .find(|kind| Some(kind.as_str()) == forge.as_deref())
        .unwrap_or_default();
    let runs = fields.iter_mut().find(|field| field.setting.key == "review.runs").filter(|field| !own(field));
    if let (Some(runs), Some(checkout)) = (runs, path.parent().and_then(Path::parent))
        && forge.has_review_workflow(checkout)?
    {
        runs.setting.value = format!("{:?}", ReviewRuns::Ci.as_str());
        runs.setting.source = Source::ReviewWorkflow;
    }
    Ok(fields)
}

fn walk_fields(file: ConfigFile, text: &str, inherited: Option<&Inherited<'_>>) -> Result<Vec<Field>> {
    let document = parse_document(text)?;
    let docs = keys(file);
    let mut found = Vec::new();
    for doc in leaves(file) {
        let pattern: Vec<&str> = doc.key.split('.').collect();
        let walk = Walk { file, text, doc, docs, pattern: &pattern, inherited };
        walk.expand(Some(document.as_table()), &pattern, &[], Presence::Present, &mut found);
    }
    Ok(found)
}

/// The machine config's `[defaults]` that a manifest runs over.
struct Inherited<'a> {
    defaults: ManifestDefaults,
    manifest: toml::Table,
    machine: Document<&'a str>,
}

impl Inherited<'_> {
    /// Returns the value and source of the key that `steps` leads to in the manifest, when the manifest inherits it.
    fn setting(&self, steps: &[Step]) -> Option<(String, Source)> {
        let path = self.inherited_path(steps)?;
        let (key, parents) = path.split_last()?;
        let defaults = self.machine.get("defaults")?.as_table_like()?;
        let written = parents.iter().try_fold(defaults, |table, name| table.get(name)?.as_table_like())?;
        let (name, item) = written.get_key_value(key)?;
        let line = line_number(self.machine.raw(), name.span().or_else(|| item.span()))?;
        Some((render(item), Source::Defaults(line)))
    }

    /// Returns the keys of `steps` when the manifest inherits what they lead to once it leaves it out. A manifest
    /// inherits a list whole, so steps into one inherit nothing.
    fn inherited_path<'s>(&self, steps: &'s [Step]) -> Option<Vec<&'s str>> {
        let path: Vec<&str> = steps
            .iter()
            .map(|step| match step {
                Step::Key(name) => Some(name.as_str()),
                Step::Index(_) => None,
            })
            .collect::<Option<_>>()?;
        self.defaults.supplies(&path, &self.manifest).then_some(path)
    }
}

/// Returns each role's pool in `config`, whose machine config is `text`, after harness defaults apply. It is keyed `roles.<role>[<index>]`, with the line of the
/// `[[role_slots]]` entry or `[harnesses.<name>]` table it comes from.
///
/// # Errors
///
/// Returns [`Error::Config`] if `text` is not TOML.
pub fn pools(config: &DaemonConfig, text: &str) -> Result<Vec<Setting>> {
    let document = parse_document(text)?;
    let mut found = Vec::new();
    for role in Role::ALL {
        if role == Role::Aeon {
            found.extend(aeon_chain(config, &document));
            continue;
        }
        for (index, entry) in config.role_pool(&role).iter().enumerate() {
            let source = if entry.implicit {
                key_line(&document, &["harnesses"], &entry.harness)
            } else {
                role_slot_line(&document, &role, index)
            };
            let value = format!(
                "{}, effort {}, context_limit {}, {} day, {} night",
                entry.label(),
                or_none(&entry.effort),
                entry.context_limit.tokens(),
                entry.daytime_slots,
                entry.nighttime_slots
            );
            found.push(Setting { key: format!("roles.{role}[{index}]"), value, source });
        }
    }
    Ok(found)
}

/// Returns the settings of an archon's file, `text`, as keys of the machine config: `archons.<name>.model`. A key that the
/// file leaves out holds the default that `archon` settled on.
///
/// # Errors
///
/// Returns [`Error::Config`] if `text` is not TOML.
pub fn archon_fields(archon: &ArchonConfig, text: &str) -> Result<Vec<Field>> {
    let mut fields = fields(ConfigFile::Archon, text)?;
    for field in &mut fields {
        if field.setting.source == Source::Default
            && let Some(settled) = settled_default(archon, &field.setting.key)?
        {
            field.setting.value = settled;
        }
        field.setting.key = format!("archons.{}.{}", archon.name, field.setting.key);
        field.doc.key = format!("archons.{NAME}.{}", field.doc.key);
    }
    Ok(fields)
}

/// Returns the value of `key` when its default depends on the archon's project.
fn settled_default(archon: &ArchonConfig, key: &str) -> Result<Option<String>> {
    let settled = match key {
        "read_only_paths" => toml::Value::try_from(&archon.read_only_paths),
        "watch.factory.repos" => toml::Value::try_from(archon.watch.factory.as_ref().map(|watch| &watch.repos)),
        _ => return Ok(None),
    };
    let settled = settled.map_err(|err| Error::Config(format!("cannot print {key} as TOML: {err}")))?;
    Ok(Some(settled.to_string()))
}

/// The launch candidates of an archon, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchonPool {
    /// The archon's own file when the lines in `settings` are its lines, or `None` when they are the machine config's.
    pub file: Option<PathBuf>,
    pub settings: Vec<Setting>,
}

/// Returns the pool of `archon` in `config`, whose machine config is `text`. It is keyed `roles.<archon>[<index>]`, with
/// the line of the `[[role_slots]]` entry, the archon's `harness`, or the `[harnesses.<name>]` table it comes from.
///
/// # Errors
///
/// Returns [`Error::Config`] if `text` or the archon's own file cannot be read as TOML.
pub fn archon_pool(config: &DaemonConfig, archon: &ArchonConfig, text: &str) -> Result<ArchonPool> {
    let document = parse_document(text)?;
    let role = Role::Archon(archon.name.clone());
    let has_entries = config.role_slots.iter().any(|entry| entry.role == role);
    let file = archon.path().filter(|_| archon.harness.is_some() && !has_entries);
    let chosen = match file {
        Some(path) => key_line(&parse_document(&read(path)?)?, &[], "harness"),
        None => key_line(&document, &["archons", &archon.name], "harness"),
    };
    let source = |index: usize, harness: &str| match (has_entries, &archon.harness) {
        (true, _) => role_slot_line(&document, &role, index),
        (false, Some(_)) => chosen,
        (false, None) => key_line(&document, &["harnesses"], harness),
    };
    let candidates = config.archon_chain(&archon.name);
    let links = candidates.iter().enumerate().map(|(index, candidate)| ChainLink {
        model: format!("{}/{}", candidate.harness, candidate.model),
        effort: &candidate.effort,
        context_limit: &candidate.context_limit,
        source: source(index, &candidate.harness),
    });
    Ok(ArchonPool { file: file.map(Path::to_path_buf), settings: chain_settings(&role, links) })
}

fn read(path: &Path) -> Result<String> {
    fs::read_to_string(path).map_err(|err| Error::Config(format!("cannot read {}: {err}", path.display())))
}

fn parse_document(text: &str) -> Result<Document<&str>> {
    Document::parse(text).map_err(|err| Error::Config(format!("cannot parse the file: {err}")))
}

/// Returns the aeon's model chain, which its `[[role_slots]]` entries set or the default chain fills.
fn aeon_chain(config: &DaemonConfig, document: &Document<&str>) -> Vec<Setting> {
    let Some(aeon) = &config.aeon else {
        let value = "off, since the machine config has no [aeon] table".to_owned();
        return vec![Setting { key: "roles.aeon".to_owned(), value, source: Source::Default }];
    };
    let pool = config.role_pool(&Role::Aeon);
    if pool.is_empty() {
        let defaults = config.aeon_chain();
        let links = defaults.iter().map(|candidate| ChainLink {
            model: format!("{}/{}", candidate.harness, candidate.model),
            effort: &aeon.effort,
            context_limit: &candidate.context_limit,
            source: Source::Default,
        });
        return chain_settings(&Role::Aeon, links);
    }
    let links = pool.iter().enumerate().map(|(index, entry)| ChainLink {
        model: entry.label(),
        effort: &aeon.effort,
        context_limit: &entry.context_limit,
        source: role_slot_line(document, &Role::Aeon, index),
    });
    chain_settings(&Role::Aeon, links)
}

/// One launch candidate of the aeon or an archon.
struct ChainLink<'a> {
    model: String,
    effort: &'a str,
    context_limit: &'a ContextLimit,
    source: Source,
}

fn chain_settings<'a>(role: &Role, links: impl Iterator<Item = ChainLink<'a>>) -> Vec<Setting> {
    links
        .enumerate()
        .map(|(index, ChainLink { model, effort, context_limit, source })| Setting {
            key: format!("roles.{role}[{index}]"),
            value: format!("{model}, effort {}, context_limit {}", or_none(effort), context_limit.tokens()),
            source,
        })
        .collect()
}

fn or_none(effort: &str) -> &str {
    if effort.is_empty() { "unset" } else { effort }
}

/// Returns the line of the `index`th `role_slots` entry for `role`, or of the `role_slots` key when no entry matches.
fn role_slot_line(document: &Document<&str>, role: &Role, index: usize) -> Source {
    let entry = entries(document.get("role_slots"))
        .into_iter()
        .filter(|entry| entry.table.get("role").and_then(Item::as_str) == Some(role.as_str()))
        .nth(index)
        .and_then(|entry| entry.span);
    let list = document.as_table().key("role_slots").and_then(toml_edit::Key::span);
    line_of(document.raw(), entry.or(list))
}

/// One table of a list of tables, and where the file writes it.
struct Entry<'a> {
    table: &'a dyn TableLike,
    span: Option<Range<usize>>,
}

/// Returns the tables `item` lists, whether the file writes them as `[[name]]` sections or as an inline array of
/// inline tables.
fn entries(item: Option<&Item>) -> Vec<Entry<'_>> {
    match item {
        Some(Item::ArrayOfTables(tables)) => tables.iter().map(|table| Entry { table, span: table.span() }).collect(),
        Some(Item::Value(value)) => value
            .as_array()
            .into_iter()
            .flat_map(toml_edit::Array::iter)
            .filter_map(toml_edit::Value::as_inline_table)
            .map(|table| Entry { table, span: table.span() })
            .collect(),
        _ => Vec::new(),
    }
}

/// Returns the line of `key` in the table that `parents` lead to.
fn key_line(document: &Document<&str>, parents: &[&str], key: &str) -> Source {
    let root: &dyn TableLike = document.as_table();
    let table = parents.iter().try_fold(root, |table, name| table.get(name)?.as_table_like());
    let span = table.and_then(|table| {
        table.key(key).and_then(toml_edit::Key::span).or_else(|| table.get(key).and_then(Item::span))
    });
    line_of(document.raw(), span)
}

/// Whether a table the walk reached is in the file.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Presence {
    Present,
    Missing,
}

/// Follows one key's schema pattern, such as `harnesses.<name>.stall_minutes`, through the file.
struct Walk<'a> {
    file: ConfigFile,
    text: &'a str,
    doc: &'a KeyDoc,
    docs: &'a [KeyDoc],
    pattern: &'a [&'a str],
    inherited: Option<&'a Inherited<'a>>,
}

impl Walk<'_> {
    /// Follows `pattern` from `table`, which `path` leads to, and records each leaf it reaches.
    fn expand(
        &self,
        table: Option<&dyn TableLike>,
        pattern: &[&str],
        path: &[Step],
        presence: Presence,
        found: &mut Vec<Field>,
    ) {
        let below = |steps: &[Step]| [path, steps].concat();
        let Some((segment, rest)) = pattern.split_first() else {
            return;
        };
        if *segment == NAME {
            for (name, item) in table.into_iter().flat_map(|table| table.iter()) {
                let path = below(&[Step::Key(name.to_owned())]);
                self.expand(item.as_table_like(), rest, &path, Presence::Present, found);
            }
            return;
        }
        if let Some(list) = segment.strip_suffix("[]") {
            for (index, entry) in entries(table.and_then(|table| table.get(list))).into_iter().enumerate() {
                let path = below(&[Step::Key(list.to_owned()), Step::Index(index)]);
                self.expand(Some(entry.table), rest, &path, Presence::Present, found);
            }
            return;
        }
        let path = below(&[Step::Key((*segment).to_owned())]);
        let item = table.and_then(|table| table.get(segment));
        if rest.is_empty() {
            self.record(table, segment, item, path, presence, found);
            return;
        }
        match item.and_then(Item::as_table_like) {
            Some(child) => self.expand(Some(child), rest, &path, Presence::Present, found),
            None if self.defaults_survive_missing(rest) => self.expand(None, rest, &path, Presence::Missing, found),
            None => {}
        }
    }

    fn record(
        &self,
        table: Option<&dyn TableLike>,
        name: &str,
        item: Option<&Item>,
        steps: Vec<Step>,
        presence: Presence,
        found: &mut Vec<Field>,
    ) {
        let written = item.map(|item| {
            let span = table.and_then(|table| table.key(name)).and_then(toml_edit::Key::span).or_else(|| item.span());
            (render(item), line_of(self.text, span))
        });
        let inherited = || self.inherited.and_then(|inherited| inherited.setting(&steps));
        let Some((value, source)) = written.or_else(inherited).or_else(|| self.default(presence)) else {
            return;
        };
        let setting = Setting { key: dotted(&steps), value, source };
        found.push(Field { setting, doc: self.doc.clone(), steps });
    }

    /// Returns egregore's default for the key, unless it has none or is an empty one under a missing table.
    fn default(&self, presence: Presence) -> Option<(String, Source)> {
        let default = self.doc.default.as_ref()?;
        (presence == Presence::Present || !is_empty(default)).then(|| (default.clone(), Source::Default))
    }

    /// Returns whether the defaults still apply under a missing table, the one the pattern reaches with `rest` left.
    fn defaults_survive_missing(&self, rest: &[&str]) -> bool {
        let table = self.pattern.get(..self.pattern.len() - rest.len()).map(|segments| segments.join("."));
        match self.file {
            ConfigFile::Manifest => true,
            ConfigFile::Machine | ConfigFile::Archon => {
                !self.docs.iter().any(|doc| Some(&doc.key) == table.as_ref() && doc.nullable)
            }
        }
    }
}

/// Returns the dotted key `steps` spells, such as `role_slots[0].harness`.
fn dotted(steps: &[Step]) -> String {
    steps.iter().fold(String::new(), |key, step| match step {
        Step::Index(index) => format!("{key}[{index}]"),
        Step::Key(name) if key.is_empty() => bare_or_quoted(name),
        Step::Key(name) => format!("{key}.{}", bare_or_quoted(name)),
    })
}

fn render(item: &Item) -> String {
    match item {
        Item::Value(value) => value.clone().decorated("", "").to_string(),
        Item::Table(table) => table.clone().into_inline_table().to_string(),
        Item::ArrayOfTables(entries) => entries.clone().into_array().to_string(),
        Item::None => String::new(),
    }
}

fn is_empty(default: &str) -> bool {
    matches!(default, "[]" | "{}" | "\"\"")
}

fn line_of(text: &str, span: Option<Range<usize>>) -> Source {
    line_number(text, span).map_or(Source::Default, Source::Line)
}

/// Returns the 1-based line that `span` starts on.
fn line_number(text: &str, span: Option<Range<usize>>) -> Option<usize> {
    span.and_then(|span| text.get(..span.start)).map(|before| before.matches('\n').count() + 1)
}

fn bare_or_quoted(name: &str) -> String {
    if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        name.to_owned()
    } else {
        format!("{name:?}")
    }
}

#[cfg(test)]
mod tests;
