//! Every place that holds settings: the machine config, and the files of each project that it lists.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use egregore_contracts::git::git_in;
use serde::Serialize;
use serde_json::{Value, json};
use toml_edit::{DocumentMut, Item};

use crate::archon_checks::CheckedArchons;
use crate::archon_files::{ArchonFiles, MachineText};
use crate::config::{
    ForgeKind, IssueThresholds, LintThresholds, MISSING_MAINTAINER, ManifestDefaults, ProjectConfig, ReviewThresholds,
    ThresholdResult, Thresholds,
};
use crate::edit::Step;
use crate::error::{Error, Result};
use crate::issue_templates::{IssueTemplates, issue_template_paths};
use crate::library::{LibraryEntry, Shelf, user_servers};
use crate::migration::ConfigFile;
use crate::placeholders::{OwnPlaceholders, PROJECT_FILE, machine_file};
use crate::project_archons::PROJECT_ARCHONS_DIR;
use crate::queue::MISSING_QUEUE;
use crate::roles::Role;
use crate::rules::{RULE_EXTENSION, RuleKind, RuleText};
use crate::schema::{Field, Source, checkout_fields, fields, layered_fields, leaves};
use crate::templates::{
    FoundTemplate, TEMPLATES, Template, TemplateScope, TemplateSource, project_placeholders, read_placeholders,
};

mod archons;

pub(crate) use archons::machine_prompts;
pub use archons::{ArchonPrompt, PlacedArchon};

/// The files that hold instructions for agents, in any folder of a repository.
pub(crate) const DOCUMENTS: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];

/// The lists of paths that agents may not change, and that a person reviews, from the repository root.
pub(crate) const LISTS: [&str; 2] = [".agents/guardrails", ".agents/protected"];

/// Where the settings of this machine are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineFiles {
    pub config: PathBuf,
    pub home: PathBuf,
}

impl MachineFiles {
    /// Returns the folder of the machine's templates, which is next to the config.
    pub(crate) fn templates_dir(&self) -> PathBuf {
        self.config.with_file_name("templates")
    }
}

/// The text of files as they are on disk, with drafted texts in place of some.
#[derive(Debug, Clone, Default)]
pub struct Texts {
    drafted: BTreeMap<PathBuf, Option<String>>,
}

impl Texts {
    /// Puts `text` in place of the file at `path`. `None` stands for a file that is gone.
    pub(crate) fn draft(&mut self, path: PathBuf, text: Option<String>) {
        self.drafted.insert(path, text);
    }

    /// Returns the text of the file at `path`, or `None` when there is no file.
    pub(crate) fn read(&self, path: &Path) -> Result<Option<String>> {
        if let Some(text) = self.drafted.get(path) {
            return Ok(text.clone());
        }
        match fs::read_to_string(path) {
            Ok(text) => Ok(Some(text)),
            Err(err) if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => Ok(None),
            Err(err) => Err(Error::Config(format!("cannot read {}: {err}", path.display()))),
        }
    }

    /// Returns the drafted text for the file at `path`: `Some(None)` for a file that is to go, and `None` for one that
    /// has no draft.
    pub(crate) fn drafted(&self, path: &Path) -> Option<Option<&str>> {
        self.drafted.get(path).map(Option::as_deref)
    }

    /// Returns where `path` leads, as [`fs::canonicalize`] does. A file that is only drafted, or a folder that only drafts
    /// need, leads to its place in the nearest folder that is there.
    pub(crate) fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        if self.drafted(path) == Some(None) {
            return Err(io::ErrorKind::NotFound.into());
        }
        let missing = match fs::canonicalize(path) {
            Err(err) if err.kind() == io::ErrorKind::NotFound && self.will_hold(path) => err,
            on_disk => return on_disk,
        };
        // A link that leads nowhere is there, although nothing can be read through it.
        if path.is_symlink() {
            return Err(missing);
        }
        match (path.parent(), path.file_name()) {
            (Some(folder), Some(name)) => Ok(self.canonicalize(folder)?.join(name)),
            _ => Err(missing),
        }
    }

    /// Returns whether a drafted file is at `path` or below it.
    fn will_hold(&self, path: &Path) -> bool {
        self.drafted.iter().any(|(drafted, text)| text.is_some() && drafted.starts_with(path))
    }

    pub(crate) fn drafted_paths(&self) -> impl Iterator<Item = &Path> {
        self.drafted.keys().map(PathBuf::as_path)
    }

    /// Adds the drafted files right in `dir` to `files`, and takes out the ones that are to go.
    pub(crate) fn apply_drafts(&self, dir: &Path, files: &mut Vec<PathBuf>) {
        files.retain(|path| !self.drafted.contains_key(path));
        let written = self.drafted.iter().filter(|(path, text)| text.is_some() && path.parent() == Some(dir));
        files.extend(written.map(|(path, _)| path.clone()));
    }

    /// Returns the files right in `dir`, sorted.
    pub(crate) fn files_in(&self, dir: &Path) -> Vec<PathBuf> {
        let on_disk = fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path());
        let mut files: Vec<PathBuf> = on_disk.filter(|path| path.is_file()).collect();
        self.apply_drafts(dir, &mut files);
        files.sort();
        files
    }
}

/// Where to get what takes long to find: the instruction files of each repository, and the library.
#[derive(Debug, Clone, Copy)]
pub enum Listing<'a> {
    /// Ask git and read the library folders.
    Fresh,
    /// Take them from places read before.
    Known(&'a [Place]),
}

/// A setting's value and where it comes from.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlacedValue {
    /// `null` for a setting that no file sets and that has no default.
    pub value: Value,
    pub source: ValueSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ValueSource {
    /// The place's own file.
    File,
    /// The `[defaults]` of the machine config.
    Defaults,
    Egregore,
}

impl From<Source> for ValueSource {
    fn from(source: Source) -> Self {
        match source {
            Source::Line(_) => Self::File,
            Source::Defaults(_) => Self::Defaults,
            // The review workflow is in the checkout, and no config file sets it.
            Source::ReviewWorkflow | Source::Default => Self::Egregore,
        }
    }
}

/// A rule file of a project.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RuleFile {
    pub path: PathBuf,
    pub kind: RuleKind,
    pub name: String,
    /// Why egregore refuses the file.
    pub error: Option<String>,
    pub rule: Option<RuleText>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TextFile {
    pub path: PathBuf,
    pub text: String,
}

/// A template that a person can edit, as a place has it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlacedTemplate {
    pub name: &'static str,
    /// The place's own file, or where a new one goes.
    pub path: PathBuf,
    /// The text in force.
    pub text: String,
    pub source: ValueSource,
    /// The text in force when the place has no file of its own.
    pub inherited: String,
    /// The placeholders in `text` that nothing fills in.
    pub unfilled: Vec<String>,
    /// Why egregore cannot use the file at `path`.
    pub error: Option<String>,
}

/// The placeholders that a person added in a place.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PlacedPlaceholders {
    /// The place's own file, or where a new one goes.
    pub path: PathBuf,
    /// The text of each, by name.
    pub texts: BTreeMap<String, String>,
    /// Why egregore cannot use the file at `path`.
    pub error: Option<String>,
}

impl PlacedPlaceholders {
    fn new(path: PathBuf, read: Result<OwnPlaceholders>) -> (Self, OwnPlaceholders) {
        let (own, error) = match read {
            Ok(own) => (own, None),
            Err(err) => (OwnPlaceholders::default(), Some(err.into_reason())),
        };
        let texts = own.iter().map(|(name, text)| (name.to_owned(), text.to_owned())).collect();
        (Self { path, texts, error }, own)
    }

    fn of_machine(templates_dir: &Path, texts: &Texts) -> (Self, OwnPlaceholders) {
        let path = machine_file(templates_dir);
        let read = read_placeholders(&path, texts);
        Self::new(path, read)
    }

    fn of_project(root: &Path, texts: &Texts) -> (Self, OwnPlaceholders) {
        Self::new(root.join(PROJECT_FILE), project_placeholders(root, texts))
    }
}

/// The machine config, or a project with everything of it that the operator can set.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Place {
    /// `owner/repo`, or `None` for the machine config.
    pub project: Option<String>,
    pub root: Option<PathBuf>,
    /// The machine config or the manifest.
    pub path: PathBuf,
    /// Why egregore refuses the file at `path`, or cannot read one of the others.
    pub error: Option<String>,
    /// Why the daemon does not run the project.
    pub warning: Option<String>,
    /// By dotted key.
    pub settings: BTreeMap<String, PlacedValue>,
    /// The project's settings as CI reads them, without the machine config, when review triage runs there.
    pub ci: Option<BTreeMap<String, Value>>,
    pub rules: Vec<RuleFile>,
    pub documents: Vec<TextFile>,
    pub lists: Vec<TextFile>,
    pub templates: Vec<PlacedTemplate>,
    /// `None` for the machine, which has no issue templates.
    pub issue_templates: Option<IssueTemplates>,
    pub placeholders: PlacedPlaceholders,
    pub skills: Vec<LibraryEntry>,
    pub commands: Vec<LibraryEntry>,
    /// Names of the MCP servers in the operator's own Claude Code setup.
    pub servers: Vec<String>,
    /// The archons that the place defines, by name.
    pub archons: Vec<PlacedArchon>,
}

/// Returns the machine config, then each project that it lists, in the order of the file.
///
/// A file that does not load or cannot be read stays in the list with the reason, so the operator can repair it and
/// still edit everything else.
///
/// # Errors
///
/// Returns [`Error::Config`] when the machine config is there and cannot be read.
pub fn places(machine: &MachineFiles, texts: &Texts, listing: Listing<'_>) -> Result<Vec<Place>> {
    let text = texts.read(&machine.config)?.unwrap_or_default();
    let checked = CheckedArchons::read_with(&machine.config, &text, texts);
    let of_machine = archons::of_machine(machine, &text, texts, &checked);
    let mut found = vec![Place { archons: of_machine, ..machine_place(machine, &text, texts, listing) }];
    for (repo, root) in listed_projects(&text) {
        let archons = archons::of_project(&repo, &root, texts, &checked);
        let unlisted = archons::folder_error(&root.join(PROJECT_ARCHONS_DIR), &checked);
        let path = ProjectConfig::manifest_path(&root);
        let unread = Place { project: Some(repo.clone()), root: Some(root.clone()), path, ..Place::default() };
        let place = project_place(machine, &text, repo, root, texts, listing);
        let place = place.unwrap_or_else(|err| Place { error: Some(err.into_reason()), ..unread });
        found.push(Place { archons, error: place.error.clone().or(unlisted), ..place });
    }
    leave_documents_to_the_nearest_project(&mut found);
    Ok(found)
}

/// Takes the instruction files of a project out of every project whose checkout is further up.
fn leave_documents_to_the_nearest_project(places: &mut [Place]) {
    let roots: Vec<PathBuf> = places.iter().filter_map(|place| place.root.clone()).collect();
    for place in places {
        let root = place.root.as_ref();
        place.documents.retain(|document| {
            let holders = roots.iter().filter(|root| document.path.starts_with(root));
            holders.max_by_key(|root| root.components().count()) == root
        });
    }
}

/// Returns the repository and the checkout of each project in the machine config `text`. A config that does not load
/// still lists its projects, as long as it is TOML.
pub(crate) fn listed_projects(text: &str) -> Vec<(String, PathBuf)> {
    let Ok(document) = text.parse::<DocumentMut>() else {
        return Vec::new();
    };
    let projects = document.get("projects").and_then(Item::as_table_like);
    projects
        .into_iter()
        .flat_map(|projects| projects.iter())
        .filter_map(|(repo, entry)| Some((repo.to_owned(), entry.as_table_like()?.get("path")?.as_str()?.into())))
        .map(|(repo, path): (String, PathBuf)| (repo, fs::canonicalize(&path).unwrap_or(path)))
        .collect()
}

fn machine_place(machine: &MachineFiles, text: &str, texts: &Texts, listing: Listing<'_>) -> Place {
    let written = fields(ConfigFile::Machine, text).unwrap_or_else(|_| Vec::new());
    let loaded = ArchonFiles::beside_with(&machine.config, texts).and_then(|archons| {
        let beside = MachineText { text, archons: &archons };
        beside.parse()?;
        layered_fields("", Some(beside))
    });
    let (inherited, error) = match loaded {
        Ok(inherited) => (inherited, None),
        Err(err) => (Vec::new(), Some(err.into_reason())),
    };
    let mut settings = placed(&written, ConfigFile::Machine);
    let defaults = inherited.iter().filter(|field| ManifestDefaults::accepts(&field.steps)).map(|field| {
        let source = match field.setting.source {
            Source::Line(_) | Source::Defaults(_) => ValueSource::File,
            Source::ReviewWorkflow | Source::Default => ValueSource::Egregore,
        };
        (format!("defaults.{}", field.setting.key), PlacedValue { source, ..placed_value(field) })
    });
    settings.extend(defaults);
    hide_server_definitions(&mut settings);
    join_thresholds(&mut settings, "defaults.");
    let shelf = Shelf::Home(&machine.home);
    let (placeholders, own) = PlacedPlaceholders::of_machine(&machine.templates_dir(), texts);
    let mut place = Place {
        path: machine.config.clone(),
        error,
        templates: machine_templates(&machine.templates_dir(), &own, texts),
        placeholders,
        ..Place::default()
    };
    place.fill_library(shelf, &settings, listing);
    if matches!(listing, Listing::Fresh) {
        place.servers = user_servers(&machine.home);
    }
    place.settings = settings;
    place
}

fn project_place(
    machine: &MachineFiles,
    machine_text: &str,
    repo: String,
    root: PathBuf,
    texts: &Texts,
    listing: Listing<'_>,
) -> Result<Place> {
    let listing = match listing {
        // A project that a change adds has no place yet.
        Listing::Known(known) if !known.iter().any(|place| place.project.as_ref() == Some(&repo)) => Listing::Fresh,
        listing @ (Listing::Fresh | Listing::Known(_)) => listing,
    };
    let path = ProjectConfig::manifest_path(&root);
    let text = texts.read(&path)?.unwrap_or_default();
    // A machine config that does not load has no defaults to give. Its own place says why.
    let archons = ArchonFiles::beside_with(&machine.config, texts).ok();
    let beside = archons.as_ref().map(|archons| MachineText { text: machine_text, archons });
    let config = beside.and_then(|beside| beside.parse().ok());
    let layer = beside.filter(|_| config.is_some());
    let defaults = config.map(|config| config.defaults).unwrap_or_default();
    let loaded = ProjectConfig::layered(&text, &defaults);
    let warning = loaded.as_ref().ok().and_then(project_warning);
    let settings = manifest_settings(&checkout_fields(&path, &text, layer).unwrap_or_else(|_| Vec::new()));
    let runs_in_ci = settings.get("review.runs").is_some_and(|runs| runs.value == "ci");
    let ci = runs_in_ci.then(|| checkout_fields(&path, &text, None)).transpose().unwrap_or(None);
    let ci = ci.map(|fields| manifest_settings(&fields).into_iter().map(|(key, placed)| (key, placed.value)).collect());
    // A manifest that does not load names no forge, so its templates are looked for as on GitHub.
    let forge = loaded.as_ref().map_or(ForgeKind::GitHub, |config| config.forge.kind);
    let scope = TemplateScope {
        checkout: root.clone(),
        main_checkout: root.clone(),
        forge,
        machine_dir: Some(machine.templates_dir()),
    };
    let (_, of_machine) = PlacedPlaceholders::of_machine(&machine.templates_dir(), texts);
    let (placeholders, of_project) = PlacedPlaceholders::of_project(&root, texts);
    let mut unreadable = Vec::new();
    let documents = text_files(documents(&repo, &root, texts, listing), texts, &mut unreadable);
    let lists = text_files(LISTS.iter().map(|list| root.join(list)), texts, &mut unreadable);
    let issue_templates = text_files(issue_template_paths(&root, forge, texts), texts, &mut unreadable);
    let mut place = Place {
        error: loaded.err().map(Error::into_reason).or_else(|| unreadable.into_iter().next()),
        warning,
        ci,
        rules: rule_files(&root, texts),
        documents,
        lists,
        templates: project_templates(&scope, &of_machine.under(of_project), texts)?,
        issue_templates: Some(IssueTemplates::new(&root, forge, issue_templates)),
        placeholders,
        path,
        project: Some(repo),
        ..Place::default()
    };
    place.fill_library(Shelf::Project { root: &root, home: &machine.home }, &settings, listing);
    place.settings = settings;
    place.root = Some(root);
    Ok(place)
}

/// Explains why the daemon does not run a project whose manifest loaded.
fn project_warning(config: &ProjectConfig) -> Option<String> {
    let mut warnings = Vec::new();
    if config.queue.is_none() {
        warnings.push(MISSING_QUEUE);
    }
    if config.tracker.is_missing_maintainer() {
        warnings.push(MISSING_MAINTAINER);
    }
    (!warnings.is_empty()).then(|| warnings.join("\n"))
}

fn machine_templates(dir: &Path, own: &OwnPlaceholders, texts: &Texts) -> Vec<PlacedTemplate> {
    let placed = |template: Template| {
        let found = template.find_on_machine(Some(dir), texts);
        placed_template(template, template.machine_path(dir), found, template.shipped().to_owned(), own)
    };
    TEMPLATES.into_iter().map(placed).collect()
}

fn project_templates(scope: &TemplateScope, own: &OwnPlaceholders, texts: &Texts) -> Result<Vec<PlacedTemplate>> {
    let placed = |template: Template| {
        let path = template.project_path_or_first(scope, texts)?;
        // The machine's own place says why its file cannot be read.
        let inherited = template
            .find_on_machine(scope.machine_dir.as_deref(), texts)
            .map_or_else(|_| template.shipped().to_owned(), |found| found.text().to_owned());
        Ok(placed_template(template, path, template.find_written(scope, texts), inherited, own))
    };
    TEMPLATES.into_iter().map(placed).collect()
}

fn placed_template(
    template: Template,
    path: PathBuf,
    found: Result<FoundTemplate>,
    inherited: String,
    own: &OwnPlaceholders,
) -> PlacedTemplate {
    let name = template.name();
    match found {
        Ok(found) => PlacedTemplate {
            name,
            source: match found.source() {
                TemplateSource::Project(own) | TemplateSource::Machine(own) if *own == path => ValueSource::File,
                TemplateSource::Project(_) | TemplateSource::Machine(_) => ValueSource::Defaults,
                TemplateSource::Shipped => ValueSource::Egregore,
            },
            text: found.text().to_owned(),
            unfilled: found.with(own).unfilled_placeholders().into_iter().map(str::to_owned).collect(),
            path,
            inherited,
            error: None,
        },
        Err(err) => PlacedTemplate {
            name,
            path,
            text: String::new(),
            source: ValueSource::File,
            inherited,
            unfilled: Vec::new(),
            error: Some(err.into_reason()),
        },
    }
}

impl Place {
    fn fill_library(&mut self, shelf: Shelf<'_>, settings: &BTreeMap<String, PlacedValue>, listing: Listing<'_>) {
        match listing {
            Listing::Fresh => {
                self.skills = shelf.skills(&declared(settings, "skills"));
                self.commands = shelf.commands(&declared(settings, "commands"));
            }
            Listing::Known(known) => {
                if let Some(known) = known.iter().find(|place| place.project == self.project) {
                    self.skills.clone_from(&known.skills);
                    self.commands.clone_from(&known.commands);
                    self.servers.clone_from(&known.servers);
                }
            }
        }
    }
}

fn manifest_settings(fields: &[Field]) -> BTreeMap<String, PlacedValue> {
    let mut settings = placed(fields, ConfigFile::Manifest);
    hide_server_definitions(&mut settings);
    join_thresholds(&mut settings, "");
    settings
}

/// Returns the paths that every role's `list` names.
fn declared(settings: &BTreeMap<String, PlacedValue>, list: &str) -> Vec<String> {
    Role::ALL
        .iter()
        .filter_map(|role| settings.get(&format!("agents.{role}.{list}"))?.value.as_array())
        .flatten()
        .filter_map(|path| path.as_str().map(str::to_owned))
        .collect()
}

/// Returns `fields` by key, with every setting that a file could set and does not.
fn placed(fields: &[Field], file: ConfigFile) -> BTreeMap<String, PlacedValue> {
    let unset = leaves(file)
        .iter()
        .filter(|doc| !doc.key.contains(['<', '[']))
        .map(|doc| (doc.key.clone(), PlacedValue { value: Value::Null, source: ValueSource::Egregore }));
    unset.chain(fields.iter().map(|field| (field.setting.key.clone(), placed_value(field)))).collect()
}

fn placed_value(field: &Field) -> PlacedValue {
    PlacedValue { value: field.json(), source: field.setting.source.into() }
}

/// Puts the names of a role's MCP servers in place of their definitions, whose `env`, `headers`, `command`, and `url`
/// can hold secrets.
fn hide_server_definitions(settings: &mut BTreeMap<String, PlacedValue>) {
    const TABLE: &str = ".mcp_servers.";
    let mut names: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    settings.retain(|key, _| {
        let Some((role, definition)) = key.split_once(TABLE) else { return true };
        let name = server_name(definition);
        let of_role = names.entry(format!("{role}.mcp_servers")).or_default();
        if !of_role.contains(&name) {
            of_role.push(name);
        }
        false
    });
    settings.extend(
        names
            .into_iter()
            .map(|(key, names)| (key, PlacedValue { value: Value::Array(names), source: ValueSource::File })),
    );
}

/// Puts the thresholds of both triages and of the lints, whose keys start with `prefix`, in place of their entries as one
/// list each.
fn join_thresholds(settings: &mut BTreeMap<String, PlacedValue>, prefix: &str) {
    join_list(settings, &format!("{prefix}triage.thresholds"), &IssueThresholds::default());
    join_list(settings, &format!("{prefix}review.thresholds"), &ReviewThresholds::default());
    join_list(settings, &format!("{prefix}lint.thresholds"), &LintThresholds::default());
}

/// Puts the thresholds at `key` in place of their entries as one list, or `defaults` when no file sets one.
fn join_list<R: ThresholdResult + Serialize>(
    settings: &mut BTreeMap<String, PlacedValue>,
    key: &str,
    defaults: &Thresholds<R>,
) {
    let mut source = ValueSource::Egregore;
    let mut thresholds: Vec<Value> = Vec::new();
    for index in 0.. {
        let field = |name: &str| format!("{key}[{index}].{name}");
        let (at_least, result) = (settings.remove(&field("at_least")), settings.remove(&field("result")));
        let (Some(at_least), Some(result)) = (at_least, result) else { break };
        source = at_least.source;
        thresholds.push(json!({ "at_least": at_least.value, "result": result.value }));
    }
    let value = if thresholds.is_empty() { json!(defaults) } else { Value::Array(thresholds) };
    settings.insert(key.to_owned(), PlacedValue { value, source });
}

/// Returns the name at the start of `definition`, a dotted key below `mcp_servers`.
fn server_name(definition: &str) -> Value {
    let key: Option<toml_edit::Key> = toml_edit::Key::parse(definition).ok().and_then(|keys| keys.into_iter().next());
    key.map_or_else(|| definition.into(), |key| key.get().into())
}

fn rule_files(root: &Path, texts: &Texts) -> Vec<RuleFile> {
    let mut found = Vec::new();
    for kind in RuleKind::ALL {
        for path in rule_paths(root, kind, texts) {
            let name = path.file_stem().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            let parsed = match texts.read(&path) {
                Ok(Some(text)) => RuleText::parse(kind, &name, &text),
                Ok(None) => continue,
                Err(err) => Err(Error::Classifier(err.into_reason())),
            };
            let (rule, error) = match parsed {
                Ok(rule) => (Some(rule), None),
                Err(Error::Classifier(reason)) => (None, Some(reason)),
                Err(err) => (None, Some(err.to_string())),
            };
            found.push(RuleFile { path, kind, name, error, rule });
        }
    }
    found
}

/// Returns the rule files of `kind` in the checkout at `root`.
pub(crate) fn rule_paths(root: &Path, kind: RuleKind, texts: &Texts) -> Vec<PathBuf> {
    let mut paths = texts.files_in(&root.join(kind.dir()));
    paths.retain(|path| path.extension().is_some_and(|extension| extension == RULE_EXTENSION));
    paths
}

/// Returns the paths of the instruction files of the project `repo`, with the drafted ones.
fn documents(repo: &str, root: &Path, texts: &Texts, listing: Listing<'_>) -> Vec<PathBuf> {
    let listed = match listing {
        Listing::Fresh => listed_documents(root),
        Listing::Known(known) => known
            .iter()
            .find(|place| place.project.as_deref() == Some(repo))
            .map(|place| place.documents.iter().map(|document| document.path.clone()).collect())
            .unwrap_or_default(),
    };
    let is_new = |path: &&PathBuf| {
        path.starts_with(root)
            && path.file_name().is_some_and(|name| DOCUMENTS.iter().any(|document| name == *document))
    };
    let mut paths: Vec<PathBuf> = listed.into_iter().chain(texts.drafted.keys().filter(is_new).cloned()).collect();
    paths.sort_by_key(|path| (path.components().count(), path.clone()));
    paths.dedup();
    paths
}

/// Returns the instruction files right in the checkout at `root`, and the ones that git tracks or would track in it,
/// without links to another one of them. Agents read a file at the root even when git ignores it.
fn listed_documents(root: &Path) -> Vec<PathBuf> {
    let patterns = DOCUMENTS.map(|name| format!(":(glob)**/{name}"));
    let listed = git_in(root)
        .args(["ls-files", "-z", "--cached", "--others", "--exclude-standard", "--"])
        .args(patterns)
        .output();
    let listed =
        listed.map(|listed| String::from_utf8_lossy(&listed.stdout).into_owned()).unwrap_or_else(|_| String::new());
    let at_root = DOCUMENTS.iter().map(|name| root.join(name)).filter(|path| path.is_file());
    let below = listed.split('\0').filter(|path| !path.is_empty()).map(|path| root.join(path));
    let paths: Vec<PathBuf> = at_root.chain(below).collect();
    let is_link_to_another = |path: &PathBuf| {
        path.is_symlink() && fs::canonicalize(path).is_ok_and(|target| target != *path && paths.contains(&target))
    };
    paths.iter().filter(|path| !is_link_to_another(path)).cloned().collect()
}

/// Returns the files that are there, and adds the reason for each one that cannot be read to `unreadable`.
fn text_files(paths: impl IntoIterator<Item = PathBuf>, texts: &Texts, unreadable: &mut Vec<String>) -> Vec<TextFile> {
    let read = |path: PathBuf| match texts.read(&path) {
        Ok(text) => text.map(|text| TextFile { path, text }),
        Err(err) => {
            unreadable.push(err.into_reason());
            None
        }
    };
    paths.into_iter().filter_map(read).collect()
}

impl ManifestDefaults {
    /// Returns whether `[defaults]` takes the manifest key that `steps` leads to.
    fn accepts(steps: &[Step]) -> bool {
        match steps {
            [Step::Key(table), Step::Key(key), ..] => Self::takes(table, key),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests;
