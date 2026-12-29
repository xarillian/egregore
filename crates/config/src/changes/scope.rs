//! The files that the operator can change, and how egregore reads each.

use std::path::{Component, Path, PathBuf};

use crate::config::ProjectConfig;
use crate::edit;
use crate::error::{Error, Result};
use crate::migration::ConfigFile;
use crate::places::{DOCUMENTS, LISTS, MachineFiles, listed_projects};
use crate::rules::{RULE_EXTENSION, RuleKind};

/// What a file is to egregore.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Target {
    Config(ConfigFile),
    Rule {
        kind: RuleKind,
        name: String,
        root: PathBuf,
    },
    /// An instruction file or a list of paths. egregore accepts any text in it.
    Text,
}

impl Target {
    /// Checks `text` as egregore loads the file on its own.
    pub(super) fn check(&self, text: &str) -> Result<()> {
        match self {
            Self::Config(file) => edit::check(*file, text),
            Self::Rule { kind, name, .. } => kind.check(name, text),
            Self::Text => Ok(()),
        }
    }
}

/// The machine config and the checkouts of the projects that it lists.
#[derive(Debug)]
pub(super) struct Scope {
    machine: PathBuf,
    roots: Vec<PathBuf>,
}

impl Scope {
    pub(super) fn of(machine: &MachineFiles, text: Option<&str>) -> Self {
        let mut scope = Self { machine: machine.config.clone(), roots: Vec::new() };
        scope.add_projects(text);
        scope
    }

    /// Adds the projects that the machine config `text` lists.
    pub(super) fn add_projects(&mut self, text: Option<&str>) {
        self.roots.extend(listed_projects(text.unwrap_or_default()).into_iter().map(|(_, root)| root));
    }

    /// Returns what the file at `path` is.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] for a file that is no part of the configuration.
    pub(super) fn target(&self, path: &Path) -> Result<Target> {
        if path == self.machine {
            return Ok(Target::Config(ConfigFile::Machine));
        }
        // The longest root holds the file when one checkout is inside another.
        let root = self.roots.iter().filter(|root| path.starts_with(root)).max_by_key(|root| root.components().count());
        root.and_then(|root| target_in(root, path)).ok_or_else(|| {
            Error::Config(format!("{} is not part of the configuration of a listed project", path.display()))
        })
    }
}

fn target_in(root: &Path, path: &Path) -> Option<Target> {
    let relative = path.strip_prefix(root).ok()?;
    if !relative.components().all(|part| matches!(part, Component::Normal(_))) {
        return None;
    }
    if path == ProjectConfig::manifest_path(root) {
        return Some(Target::Config(ConfigFile::Manifest));
    }
    if LISTS.iter().any(|list| relative == Path::new(list)) {
        return Some(Target::Text);
    }
    let name = path.file_name()?.to_str()?;
    if DOCUMENTS.contains(&name) {
        return is_in_checkout(root, path).then_some(Target::Text);
    }
    let kind = RuleKind::ALL.into_iter().find(|kind| relative.parent() == Some(Path::new(kind.dir())))?;
    let name = name.strip_suffix(RULE_EXTENSION)?.strip_suffix('.').filter(|name| !name.is_empty())?;
    Some(Target::Rule { kind, name: name.to_owned(), root: root.to_path_buf() })
}

/// Returns whether the folder of `path` belongs to the checkout at `root`, and not to git, to a repository inside it, or
/// to a place that a link leads to.
fn is_in_checkout(root: &Path, path: &Path) -> bool {
    let folders = path.ancestors().skip(1).take_while(|folder| *folder != root);
    let mut inside =
        folders.map(|folder| folder.ends_with(".git") || folder.join(".git").exists() || folder.is_symlink());
    !inside.any(|is_foreign| is_foreign)
}
