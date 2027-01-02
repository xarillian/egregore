//! Several changes to the machine config, manifests, rules, and instruction files, checked and written together.

mod archons;
mod scope;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use egregore_contracts::files::{StagedFile, stage_through_links, write_through_links};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::archon_files::ArchonFiles;
use crate::changed_lines::{ChangedLine, Tables, changed_lines};
use crate::config::{ManifestDefaults, ProjectConfig};
use crate::edit::{self, Step};
use crate::error::{Error, Result};
use crate::machine::DaemonConfig;
use crate::placeholders::with_placeholder;
use crate::places::{Listing, MachineFiles, Place, Texts, places, rule_paths};
use crate::rules::{RuleKind, no_rules_in, with_rule_value};

use scope::{Scope, Target};

/// One change to a file. The value of a change can be a secret, so [`fmt::Debug`] leaves it out.
#[derive(Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum Change {
    /// Sets a table from the TOML text of its keys.
    Table { path: PathBuf, key: Vec<Step>, toml: String },
    /// Sets the value at `key`, or removes it without a `value`. A `key` that ends in a position adds an entry to a
    /// list of tables or removes one.
    Value { path: PathBuf, key: Vec<Step>, value: Option<Value> },
    /// Replaces the file with `text`, or deletes it without one.
    Text { path: PathBuf, text: Option<String> },
}

impl Change {
    #[must_use]
    pub fn path(&self) -> &Path {
        match self {
            Self::Table { path, .. } | Self::Value { path, .. } | Self::Text { path, .. } => path,
        }
    }

    /// Returns the position of the list entry that the change removes.
    fn removed_index(&self) -> Option<usize> {
        match self {
            Self::Value { key, value: None, .. } => match key.last() {
                Some(Step::Index(index)) => Some(*index),
                Some(Step::Key(_)) | None => None,
            },
            Self::Table { .. } | Self::Value { .. } | Self::Text { .. } => None,
        }
    }
}

impl fmt::Debug for Change {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut shown = f.debug_struct("Change");
        shown.field("path", &self.path());
        if let Self::Table { key, .. } | Self::Value { key, .. } = self {
            shown.field("key", key);
        }
        shown.finish_non_exhaustive()
    }
}

/// What a plan does to one file. `None` stands for no file.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct FileChange {
    pub path: PathBuf,
    pub before: Option<String>,
    pub after: Option<String>,
    pub lines: Vec<ChangedLine>,
}

impl fmt::Debug for FileChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileChange").field("path", &self.path).finish_non_exhaustive()
    }
}

/// Why egregore would refuse a file as the changes leave it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Refusal {
    /// The position of the change that causes it, or `None` when no single change does.
    pub change: Option<usize>,
    pub path: PathBuf,
    pub reason: String,
}

/// What a set of changes does. Holds the files without the refused changes.
#[derive(Debug, Clone)]
pub struct Plan {
    pub files: Vec<FileChange>,
    pub refusals: Vec<Refusal>,
    texts: Texts,
}

/// Works out what `changes` do to the files of `machine`, and writes nothing. Changes to one file apply in their order,
/// except that list entries are removed last, so each position is one of the file as it was read.
///
/// # Errors
///
/// Returns [`Error::Config`] when a file cannot be read.
pub fn plan(machine: &MachineFiles, changes: &[Change]) -> Result<Plan> {
    let mut on_disk = OnDisk::default();
    let all: Vec<usize> = (0..changes.len()).collect();
    let attempt = Attempt::of(machine, changes, &all, &mut on_disk)?;
    let Some(refusal) = attempt.refusal else {
        return Ok(attempt.into_plan(Vec::new()));
    };
    let (accepted, refusals) = sort_out(machine, changes, refusal, &mut on_disk)?;
    Ok(Attempt::of(machine, changes, &accepted, &mut on_disk)?.into_plan(refusals))
}

/// Caches on-disk reads across every validation attempt in one [`plan`] call so `sort_out` sees a consistent snapshot
/// without re-reading the same files repeatedly.
#[derive(Default)]
struct OnDisk {
    raw: Texts,
    cached: BTreeMap<PathBuf, Option<String>>,
}

impl OnDisk {
    fn read(&mut self, path: &Path) -> Result<Option<String>> {
        if let Some(text) = self.cached.get(path) {
            return Ok(text.clone());
        }
        let text = self.raw.read(path)?;
        self.cached.insert(path.to_path_buf(), text.clone());
        Ok(text)
    }
}

/// Separates the changes that load together from the ones that are refused, given the `joint` refusal of all of them.
fn sort_out(
    machine: &MachineFiles,
    changes: &[Change],
    joint: Refusal,
    on_disk: &mut OnDisk,
) -> Result<(Vec<usize>, Vec<Refusal>)> {
    // The newest change comes last. When any of several changes could go, it is the one to name.
    for index in (0..changes.len()).rev() {
        let others: Vec<usize> = (0..changes.len()).filter(|other| *other != index).collect();
        if Attempt::of(machine, changes, &others, on_disk)?.refusal.is_none() {
            return Ok((others, vec![Refusal { change: Some(index), ..joint }]));
        }
    }
    let mut accepted: Vec<usize> = Vec::new();
    let mut refused: BTreeMap<usize, Refusal> = BTreeMap::new();
    let mut waiting: Vec<usize> = (0..changes.len()).collect();
    // A change can need a later one, as `kind = "forgejo"` needs `host`, so each round tries the refused ones again.
    loop {
        let before = waiting.len();
        for index in std::mem::take(&mut waiting) {
            let mut with = accepted.clone();
            with.push(index);
            with.sort_unstable();
            if let Some(refusal) = Attempt::of(machine, changes, &with, on_disk)?.refusal {
                refused.insert(index, Refusal { change: Some(index), ..refusal });
                waiting.push(index);
            } else {
                refused.remove(&index);
                accepted = with;
            }
        }
        if waiting.is_empty() || waiting.len() == before {
            return Ok((accepted, refused.into_values().collect()));
        }
    }
}

/// The files with some of the changes applied, and the first reason egregore would refuse them. Leaves the `lines` of
/// each file empty, because comparing two texts is the slow part and only the attempt that becomes a plan needs it.
struct Attempt {
    files: Vec<FileChange>,
    refusal: Option<Refusal>,
    texts: Texts,
}

impl Attempt {
    fn into_plan(mut self, refusals: Vec<Refusal>) -> Plan {
        for file in &mut self.files {
            let text = |text: &Option<String>| text.clone().unwrap_or_default();
            let tables =
                if file.path.extension().is_some_and(|end| end == "toml") { Tables::Toml } else { Tables::None };
            file.lines = changed_lines(&text(&file.before), &text(&file.after), tables);
        }
        Plan { files: self.files, refusals, texts: self.texts }
    }

    fn of(machine: &MachineFiles, changes: &[Change], chosen: &[usize], on_disk: &mut OnDisk) -> Result<Self> {
        let mut by_path: BTreeMap<&Path, Vec<&Change>> = BTreeMap::new();
        for change in chosen.iter().filter_map(|index| changes.get(*index)) {
            by_path.entry(change.path()).or_default().push(change);
        }
        let mut attempt = Self { files: Vec::new(), refusal: None, texts: Texts::default() };
        // The machine config comes first, since it says which projects there are.
        let machine_changes = by_path.remove_entry(machine.config.as_path());
        let machine_before = on_disk.read(&machine.config)?;
        let mut scope = Scope::of(machine, machine_before.as_deref());
        for (path, changes) in machine_changes.into_iter().chain(by_path) {
            attempt.apply(&scope, path, &changes, on_disk)?;
            if path == machine.config {
                scope.add_projects(attempt.texts.read(path)?.as_deref());
            }
        }
        if attempt.refusal.is_none() {
            attempt.refusal = archons::refusal(machine, &attempt.texts)?;
        }
        if attempt.refusal.is_none() {
            attempt.refusal = attempt.empty_rules_refusal(machine, &scope)?;
        }
        Ok(attempt)
    }

    /// Applies `changes` to the file at `path`, and leaves the file out when they are refused.
    fn apply(&mut self, scope: &Scope, path: &Path, changes: &[&Change], on_disk: &mut OnDisk) -> Result<()> {
        let before = on_disk.read(path)?;
        match scope.target(path).and_then(|target| after(&target, before.as_deref(), changes)) {
            Ok(after) => {
                self.texts.draft(path.to_path_buf(), after.clone());
                if before != after {
                    self.files.push(FileChange { path: path.to_path_buf(), before, after, lines: Vec::new() });
                }
            }
            Err(err) => {
                self.refusal.get_or_insert(Refusal { change: None, path: path.to_path_buf(), reason: reason(err) });
            }
        }
        Ok(())
    }

    /// Returns why a triage step would have no rule left to judge by.
    fn empty_rules_refusal(&self, machine: &MachineFiles, scope: &Scope) -> Result<Option<Refusal>> {
        for file in self.files.iter().filter(|file| file.after.is_none()) {
            let Ok(Target::Rule { kind, root, .. }) = scope.target(&file.path) else { continue };
            if kind == RuleKind::Lints || !rule_paths(&root, kind, &self.texts).is_empty() {
                continue;
            }
            let manifest = self.texts.read(&ProjectConfig::manifest_path(&root))?.unwrap_or_default();
            let defaults = self.defaults(&machine.config)?;
            if ProjectConfig::layered(&manifest, &defaults).is_ok_and(|config| kind.is_judged(&config)) {
                let reason = reason(no_rules_in(&root.join(kind.dir())));
                return Ok(Some(Refusal { change: None, path: file.path.clone(), reason }));
            }
        }
        Ok(None)
    }

    /// Returns the `[defaults]` of the machine config at `path`. A config that does not load has none.
    fn defaults(&self, path: &Path) -> Result<ManifestDefaults> {
        let text = self.texts.read(path)?.unwrap_or_default();
        let archons = ArchonFiles::beside_with(path, &self.texts);
        let config = archons.and_then(|archons| DaemonConfig::parse_beside(&text, &archons));
        Ok(config.map_or_else(|_| ManifestDefaults::default(), |config| config.defaults))
    }
}

/// Returns the text of a file after `changes`, checked as egregore loads it.
fn after(target: &Target, before: Option<&str>, changes: &[&Change]) -> Result<Option<String>> {
    let (mut removals, mut ordered): (Vec<&Change>, Vec<&Change>) =
        changes.iter().partition(|change| change.removed_index().is_some());
    removals.sort_by_key(|change| std::cmp::Reverse(change.removed_index()));
    ordered.append(&mut removals);
    let mut text = before.map(str::to_owned);
    for change in ordered {
        text = changed(target, text, change)?;
    }
    if let Some(text) = &text {
        target.check(text)?;
    }
    Ok(text)
}

fn changed(target: &Target, text: Option<String>, change: &Change) -> Result<Option<String>> {
    let (key, value) = match change {
        Change::Text { text, .. } => return Ok(text.clone()),
        Change::Value { key, value, .. } => (key, value.clone()),
        Change::Table { key, toml, .. } => (key, Some(table_value(toml)?)),
    };
    let text = text.unwrap_or_default();
    match target {
        Target::Config(_) => {
            let mut document = edit::parse_document(&text)?;
            edit::apply(&mut document, key, value.as_ref())?;
            Ok(Some(document.to_string()))
        }
        Target::Rule { .. } => with_rule_value(&text, &names(key)?, value.as_ref()).map(Some),
        Target::Placeholders => {
            let [Step::Key(name)] = key.as_slice() else { return Err(no_placeholder_text()) };
            let placed = value.as_ref().map(|value| value.as_str().ok_or_else(no_placeholder_text)).transpose()?;
            with_placeholder(&text, name, placed).map(Some)
        }
        Target::Text => Err(Error::Config("the file holds text, not settings".to_owned())),
    }
}

fn no_placeholder_text() -> Error {
    Error::Config("a change to the placeholders gives one name its text".to_owned())
}

fn table_value(text: &str) -> Result<Value> {
    let table: toml::Table = toml::from_str(text).map_err(|err| Error::Config(format!("not valid TOML: {err}")))?;
    serde_json::to_value(table).map_err(|err| Error::Config(format!("not a table of settings: {err}")))
}

fn names(key: &[Step]) -> Result<Vec<String>> {
    key.iter()
        .map(|step| match step {
            Step::Key(name) => Ok(name.clone()),
            Step::Index(index) => Err(Error::Classifier(format!("a rule file has no place for entry {index}"))),
        })
        .collect()
}

/// Returns what went wrong, without the kind of error in front of it.
fn reason(err: Error) -> String {
    if let Error::Classifier(reason) = err { reason } else { err.into_reason() }
}

impl Plan {
    /// Returns every place as it is once the plan is written. The instruction files and the library come from `known`,
    /// so this runs git and reads the library only for a project that `known` lacks.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when a file cannot be read.
    pub fn places(&self, machine: &MachineFiles, known: &[Place]) -> Result<Vec<Place>> {
        places(machine, &self.texts, Listing::Known(known))
    }

    /// Writes every file of the plan, or none. `seen` holds the text of each file as the operator saw it, or `None` for
    /// a file that was not there.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when a change was refused, or when a file is not as `seen` has it. Returns
    /// [`Error::Config`] too when a file cannot be written. Files already replaced then get their old text back, and
    /// the message names each one that did not.
    pub fn write(&self, seen: &BTreeMap<PathBuf, Option<String>>) -> Result<()> {
        if let Some(refusal) = self.refusals.first() {
            return Err(Error::Config(refusal.reason.clone()));
        }
        for file in &self.files {
            let now = Texts::default().read(&file.path)?;
            if now != file.before || seen.get(&file.path) != Some(&now) {
                return Err(Error::Config(format!("{} changed since you opened it", file.path.display())));
            }
        }
        let mut files: Vec<&FileChange> = self.files.iter().collect();
        files.sort_by_key(|file| WriteTurn::of(file));
        let staged: Vec<(&FileChange, Option<StagedFile>)> = files
            .into_iter()
            .map(|file| Ok((file, file.after.as_ref().map(|text| stage_through_links(&file.path, text)).transpose()?)))
            .collect::<Result<_>>()?;
        let mut written: Vec<&FileChange> = Vec::new();
        for (file, staged) in staged {
            let replaced = match staged {
                Some(staged) => staged.replace(),
                None => fs::remove_file(&file.path).map_err(Error::from),
            };
            if let Err(err) = replaced {
                return Err(Error::Config(format!("cannot write {}: {err}{}", file.path.display(), restore(&written))));
            }
            written.push(file);
        }
        self.remove_empty_lints()
    }

    /// Removes the folder of a project's lints with its last lint, since egregore refuses an empty one.
    fn remove_empty_lints(&self) -> Result<()> {
        let deleted = self.files.iter().filter(|file| file.after.is_none()).filter_map(|file| file.path.parent());
        let lints: BTreeSet<&Path> = deleted.filter(|dir| dir.ends_with(RuleKind::Lints.dir())).collect();
        for dir in lints {
            if dir.is_dir() && fs::read_dir(dir)?.next().is_none() {
                fs::remove_dir(dir)?;
            }
        }
        Ok(())
    }
}

/// When a plan writes a file. The daemon can reload between two writes, and it refuses a machine config that names an
/// archon without a file, and an archon without its prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum WriteTurn {
    Prompt,
    Archon,
    Rest,
    Deletion,
}

impl WriteTurn {
    fn of(file: &FileChange) -> Self {
        let is_beside_archons = file.path.parent().is_some_and(|dir| dir.ends_with("archons"));
        let extension = file.path.extension().and_then(|extension| extension.to_str());
        match (&file.after, extension) {
            (None, _) => Self::Deletion,
            (Some(_), Some("md")) if is_beside_archons => Self::Prompt,
            (Some(_), Some("toml")) if is_beside_archons => Self::Archon,
            (Some(_), _) => Self::Rest,
        }
    }
}

/// Gives each of `written` its old text back. Returns the end of an error message that names the ones that failed.
fn restore(written: &[&FileChange]) -> String {
    let failed: Vec<String> = written
        .iter()
        .filter(|file| {
            let restored = match &file.before {
                Some(text) => write_through_links(&file.path, text),
                None => fs::remove_file(&file.path).map_err(Error::from),
            };
            restored.is_err()
        })
        .map(|file| file.path.display().to_string())
        .collect();
    if failed.is_empty() {
        "; no file changed".to_owned()
    } else {
        format!("; these files keep the change, since they could not be restored: {}", failed.join(", "))
    }
}

#[cfg(test)]
mod archons_tests;
#[cfg(test)]
mod tests;
