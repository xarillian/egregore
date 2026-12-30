//! The archons of each place: the machine's tables and files, and the files of each project.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::{MachineFiles, PlacedValue, Texts, placed};
use crate::archon_checks::CheckedArchons;
use crate::archon_files::{archon_paths_with, archon_stem, archons_dir};
use crate::edit::Step;
use crate::error::{Error, Result};
use crate::migration::ConfigFile;
use crate::persistent::is_host_path;
use crate::project_archons::{PROJECT_ARCHONS_DIR, project_archon_name};
use crate::schema::{Field, fields};

/// The table of the machine config that holds archons.
const TABLE: &str = "archons";

/// An archon as its file or table defines it, before any default of its project.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlacedArchon {
    /// The name in its place: the file's stem or the table's key.
    pub name: String,
    /// The name that role slots, `[agents.<name>]`, and the swarm use.
    pub full_name: String,
    /// The file that holds its settings, which is the machine config for a table.
    pub path: PathBuf,
    /// The steps before each of its keys in `path`: empty for a file, `["archons", name]` for a table.
    pub key: Vec<String>,
    /// By dotted key, unset ones included.
    pub settings: BTreeMap<String, PlacedValue>,
    pub prompt: ArchonPrompt,
    /// Why egregore does not load its file.
    pub error: Option<String>,
}

/// The prompt file of an archon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ArchonPrompt {
    /// The file that `prompt_file` names, or where a first prompt goes.
    pub path: PathBuf,
    /// `null` when no file is there, or it is not the archon's to read.
    pub text: Option<String>,
}

/// Returns the archons of the machine config `text`, and of the files beside it.
pub(super) fn of_machine(
    machine: &MachineFiles,
    text: &str,
    texts: &Texts,
    checked: &CheckedArchons,
) -> Vec<PlacedArchon> {
    let dir = archons_dir(&machine.config);
    let place = Folder { dir: &dir, home: Some(&machine.home), texts, checked };
    let mut found = place.files(|stem| Ok(stem.to_owned()));
    found.extend(tables(text).into_iter().map(|(name, fields)| {
        let settings = placed(&fields, ConfigFile::Archon);
        PlacedArchon {
            prompt: place.prompt(&name, &settings, &machine.config),
            full_name: name.clone(),
            path: machine.config.clone(),
            key: vec![TABLE.to_owned(), name.clone()],
            settings,
            error: None,
            name,
        }
    }));
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

/// Returns the archons of the project `repo`, whose checkout is at `root`.
pub(super) fn of_project(repo: &str, root: &Path, texts: &Texts, checked: &CheckedArchons) -> Vec<PlacedArchon> {
    let dir = root.join(PROJECT_ARCHONS_DIR);
    Folder { dir: &dir, home: None, texts, checked }.files(|stem| project_archon_name(repo, stem))
}

/// Returns why the archon files of the folder at `dir` cannot be listed.
pub(super) fn folder_error(dir: &Path, checked: &CheckedArchons) -> Option<String> {
    let file = checked.files.iter().find(|file| file.path == dir)?;
    file.archon.as_ref().err().map(reason)
}

/// Returns the prompt files that the archons of the machine config `text` name on disk, with each path absolute.
pub(crate) fn machine_prompts(machine: &MachineFiles, text: &str) -> Vec<PathBuf> {
    let on_disk = Texts::default();
    let checked = CheckedArchons::read_with(&machine.config, text, &on_disk);
    let archons = of_machine(machine, text, &on_disk, &checked);
    archons.into_iter().map(|archon| archon.prompt.path).filter(|path| path.is_absolute()).collect()
}

/// A folder of archon files.
struct Folder<'a> {
    dir: &'a Path,
    /// The operator's home, or `None` for a project, whose archons read no prompt outside `dir`.
    home: Option<&'a Path>,
    texts: &'a Texts,
    checked: &'a CheckedArchons,
}

impl Folder<'_> {
    /// Returns the archon of each file. `full_name` gives the name of an archon from the file's stem.
    fn files(&self, full_name: impl Fn(&str) -> Result<String>) -> Vec<PlacedArchon> {
        // The place says why a folder cannot be read.
        let paths = archon_paths_with(self.dir, self.texts).unwrap_or_else(|_| Vec::new());
        paths.into_iter().filter_map(|path| Some(self.file(archon_stem(&path).ok()?, path, &full_name))).collect()
    }

    fn file(&self, name: String, path: PathBuf, full_name: impl Fn(&str) -> Result<String>) -> PlacedArchon {
        let read = self.texts.read(&path).and_then(|text| fields(ConfigFile::Archon, &text.unwrap_or_default()));
        let settings = placed(read.as_deref().unwrap_or(&[]), ConfigFile::Archon);
        let refused = self.checked.files.iter().find(|file| file.path == path);
        let refused = refused.and_then(|file| file.archon.as_ref().err()).map(reason);
        PlacedArchon {
            full_name: full_name(&name).unwrap_or_else(|_| name.clone()),
            prompt: self.prompt(&name, &settings, &path),
            key: Vec::new(),
            error: refused.or_else(|| read.as_ref().err().map(reason)),
            settings,
            name,
            path,
        }
    }

    /// Returns the prompt of the archon `name`, whose `settings` are in the file at `defined_in`.
    fn prompt(&self, name: &str, settings: &BTreeMap<String, PlacedValue>, defined_in: &Path) -> ArchonPrompt {
        let named = settings.get("prompt_file").and_then(|prompt| prompt.value.as_str()).map(Path::new);
        let Some(named) = named else {
            let path = self.dir.join(name).with_extension("md");
            return ArchonPrompt { text: self.readable(&path), path };
        };
        let path = match (named.strip_prefix("~"), self.home) {
            (Ok(below), Some(home)) => home.join(below),
            // A relative path of a table starts at the folder that the daemon runs in, which only the daemon knows.
            _ if !is_host_path(named) && defined_in.parent() != Some(self.dir) => named.to_path_buf(),
            _ => self.dir.join(named),
        };
        ArchonPrompt { text: self.readable(&path), path }
    }

    fn readable(&self, path: &Path) -> Option<String> {
        let is_own = |target: PathBuf| self.texts.canonicalize(self.dir).is_ok_and(|dir| target.starts_with(dir));
        let may_read = path.is_absolute() && (self.home.is_some() || self.texts.canonicalize(path).is_ok_and(is_own));
        // The daemon says why it cannot read a prompt, when the archon starts.
        may_read.then(|| self.texts.read(path).ok().flatten()).flatten()
    }
}

/// Returns what went wrong, without the kind of error in front of it.
fn reason(err: &Error) -> String {
    if let Error::Config(reason) = err { reason.clone() } else { err.to_string() }
}

/// Returns the settings of each `[archons.<name>]` table of the machine config `text`, without that part of their keys.
/// A config that is not TOML has none.
fn tables(text: &str) -> BTreeMap<String, Vec<Field>> {
    let mut tables: BTreeMap<String, Vec<Field>> = BTreeMap::new();
    for mut field in fields(ConfigFile::Machine, text).unwrap_or_else(|_| Vec::new()) {
        let [Step::Key(table), Step::Key(name), ..] = field.steps.as_slice() else { continue };
        if table != TABLE {
            continue;
        }
        let name = name.clone();
        let prefix = format!("{TABLE}.{name}.");
        // A name that needs quotes is none that egregore loads.
        let Some(key) = field.setting.key.strip_prefix(&prefix).map(str::to_owned) else { continue };
        field.setting.key = key;
        tables.entry(name).or_default().push(field);
    }
    tables
}
