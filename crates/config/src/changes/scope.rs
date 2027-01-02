//! The files that the operator can change, and how egregore reads each.

use std::path::{Component, Path, PathBuf};

use crate::archon_files::{ArchonFiles, archons_dir};
use crate::config::ProjectConfig;
use crate::edit;
use crate::error::{Error, Result};
use crate::issue_templates::is_issue_template;
use crate::migration::ConfigFile;
use crate::persistent::validate_custom_archon_name;
use crate::placeholders::{OwnPlaceholders, PROJECT_FILE, machine_file};
use crate::places::{DOCUMENTS, LISTS, MachineFiles, listed_projects, machine_prompts};
use crate::project_archons::PROJECT_ARCHONS_DIR;
use crate::rules::{RULE_EXTENSION, RuleKind};
use crate::templates::{TEMPLATES, refuse_link_to_untracked};

/// What a file is to egregore.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Target {
    Config(ConfigFile),
    Rule {
        kind: RuleKind,
        name: String,
        root: PathBuf,
    },
    /// The placeholders that a person added.
    Placeholders,
    /// An instruction file, a list of paths, a template, or the prompt of an archon. egregore accepts any text in it.
    Text,
}

impl Target {
    /// Checks `text` as far as egregore can load the file by itself.
    pub(super) fn check(&self, text: &str) -> Result<()> {
        match self {
            // The machine config loads together with the archon files, which other changes can still touch.
            Self::Config(ConfigFile::Machine) => Ok(()),
            Self::Config(file) => edit::check(*file, text, &ArchonFiles::default()),
            Self::Rule { kind, name, .. } => kind.check(name, text),
            Self::Placeholders => OwnPlaceholders::parse(text).map(drop),
            Self::Text => Ok(()),
        }
    }
}

/// The machine config and the checkouts of the projects that it lists.
#[derive(Debug)]
pub(super) struct Scope {
    machine: MachineFiles,
    /// The text of the machine config on disk. A change can name any file as a prompt, so only the prompts that this text
    /// and the archon files on disk name are part of the configuration.
    on_disk: String,
    /// The machine's templates.
    templates: PathBuf,
    /// The machine's archon files, and the prompts beside them.
    archons: PathBuf,
    roots: Vec<PathBuf>,
}

impl Scope {
    pub(super) fn of(machine: &MachineFiles, text: Option<&str>) -> Self {
        let mut scope = Self {
            machine: machine.clone(),
            on_disk: text.unwrap_or_default().to_owned(),
            templates: machine.templates_dir(),
            archons: archons_dir(&machine.config),
            roots: Vec::new(),
        };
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
        if path == self.machine.config {
            return Ok(Target::Config(ConfigFile::Machine));
        }
        if TEMPLATES.iter().any(|template| path == template.machine_path(&self.templates)) {
            return Ok(Target::Text);
        }
        if path == machine_file(&self.templates) {
            return Ok(Target::Placeholders);
        }
        if path.parent() == Some(&self.archons)
            && let Some(target) = archon_target(path)
        {
            return Ok(target);
        }
        // The longest root holds the file when one checkout is inside another.
        let root = self.roots.iter().filter(|root| path.starts_with(root)).max_by_key(|root| root.components().count());
        // The prompts come last, because finding them reads every archon file.
        root.and_then(|root| target_in(root, path)).or_else(|| self.is_prompt(path).then_some(Target::Text)).ok_or_else(
            || Error::Config(format!("{} is not part of the configuration of a listed project", path.display())),
        )
    }

    fn is_prompt(&self, path: &Path) -> bool {
        machine_prompts(&self.machine, &self.on_disk).iter().any(|prompt| prompt == path)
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
    let stays = || is_in_checkout(root, path) && refuse_link_to_untracked(root, path).is_ok();
    if relative == Path::new(PROJECT_FILE) {
        return stays().then_some(Target::Placeholders);
    }
    if is_issue_template(relative) || TEMPLATES.iter().any(|template| template.is_kept_at(relative)) {
        return stays().then_some(Target::Text);
    }
    if relative.parent() == Some(Path::new(PROJECT_ARCHONS_DIR)) {
        let is_link = path.is_symlink();
        return archon_target(path).filter(|_| is_in_checkout(root, path) && !is_link);
    }
    let name = path.file_name()?.to_str()?;
    if DOCUMENTS.contains(&name) {
        return is_in_checkout(root, path).then_some(Target::Text);
    }
    let kind = RuleKind::ALL.into_iter().find(|kind| relative.parent() == Some(Path::new(kind.dir())))?;
    let name = name.strip_suffix(RULE_EXTENSION)?.strip_suffix('.').filter(|name| !name.is_empty())?;
    Some(Target::Rule { kind, name: name.to_owned(), root: root.to_path_buf() })
}

/// Returns what the file at `path`, right in a folder of archons, is: the settings of an archon, or a prompt.
fn archon_target(path: &Path) -> Option<Target> {
    match path.extension()?.to_str()? {
        "toml" => {
            validate_custom_archon_name(path.file_stem()?.to_str()?).ok()?;
            Some(Target::Config(ConfigFile::Archon))
        }
        "md" => Some(Target::Text),
        _ => None,
    }
}

/// Returns whether the folder of `path` belongs to the checkout at `root`, and not to git, to a repository inside it, or
/// to a place that a link leads to.
fn is_in_checkout(root: &Path, path: &Path) -> bool {
    let folders = path.ancestors().skip(1).take_while(|folder| *folder != root);
    let mut inside =
        folders.map(|folder| folder.ends_with(".git") || folder.join(".git").exists() || folder.is_symlink());
    !inside.any(|is_foreign| is_foreign)
}
