//! The configuration that applies to a folder.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use egregore_contracts::git::git_in;
use egregore_contracts::ids::RepoId;

use crate::config::{ManifestDefaults, ProjectConfig};
use crate::error::{Error, Result};
use crate::machine::{DaemonConfig, ProjectEntry};

/// A parsed config file and the path it was read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded<T> {
    pub path: PathBuf,
    pub config: T,
}

/// The machine config and the project that apply to a folder. Either can be absent.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedConfig {
    pub machine: Option<Loaded<DaemonConfig>>,
    pub project: Option<ResolvedProject>,
}

/// A project the machine config lists, or a checkout that holds a manifest.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedProject {
    /// The canonical path of the main checkout, which holds the manifest for every worktree.
    pub root: PathBuf,
    /// The project's table in the machine config, or `None` when the machine config does not list it.
    pub entry: Option<ProjectEntry>,
    pub manifest: Option<Loaded<ProjectConfig>>,
}

impl ResolvedConfig {
    /// Resolves `folder` against the machine config at its default path.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::Config`] when a file exists and does not parse, or when no home directory is set.
    pub fn for_space(folder: &Path) -> Result<Self> {
        Self::resolve(folder, &DaemonConfig::default_path()?)
    }

    /// Resolves `folder` against the machine config at `machine_path`. A worktree resolves to its main checkout,
    /// wherever the worktree is.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::Config`] when a file exists and does not parse, and [`crate::Error::Io`] when git's
    /// own files cannot be read.
    pub fn resolve(folder: &Path, machine_path: &Path) -> Result<Self> {
        let machine = DaemonConfig::load_if_present(machine_path)?
            .map(|config| Loaded { path: machine_path.to_path_buf(), config });
        let listed = machine.as_ref().map_or(&[][..], |machine| &machine.config.projects);
        let no_defaults = ManifestDefaults::default();
        let defaults = machine.as_ref().map_or(&no_defaults, |machine| &machine.config.defaults);
        let project = match main_checkout(folder)? {
            Some(root) => ResolvedProject::at(root, listed, defaults)?,
            None => None,
        };
        Ok(Self { machine, project })
    }
}

impl ResolvedProject {
    fn at(root: PathBuf, listed: &[ProjectEntry], defaults: &ManifestDefaults) -> Result<Option<Self>> {
        let entry = listed.iter().find(|entry| fs::canonicalize(&entry.path).is_ok_and(|path| path == root)).cloned();
        let path = ProjectConfig::manifest_path(&root);
        let manifest = if path.is_file() {
            Some(Loaded { config: ProjectConfig::load_layered(&root, defaults)?, path })
        } else {
            None
        };
        Ok((entry.is_some() || manifest.is_some()).then_some(Self { root, entry, manifest }))
    }
}

/// Returns the canonical main checkout of the repository that holds `folder`, or `None` outside every repository and
/// for a folder that does not exist.
///
/// This reads git's files instead of running git, because the window resolves a folder while it draws.
///
/// # Errors
///
/// Returns [`crate::Error::Io`] when git's own files cannot be read.
pub fn main_checkout(folder: &Path) -> Result<Option<PathBuf>> {
    let Some(folder) = present(fs::canonicalize(folder))? else { return Ok(None) };
    let Some(checkout) = folder.ancestors().find(|dir| dir.join(".git").exists()) else { return Ok(None) };
    let git = checkout.join(".git");
    if git.is_dir() {
        return Ok(Some(checkout.to_path_buf()));
    }
    let link = fs::read_to_string(&git)?;
    let git_dir = checkout.join(link.trim().trim_start_matches("gitdir:").trim());
    // A submodule's git directory has no `commondir`: it is a repository of its own.
    let Some(common) = present(fs::read_to_string(git_dir.join("commondir")))? else {
        return Ok(Some(checkout.to_path_buf()));
    };
    let common = fs::canonicalize(git_dir.join(common.trim()))?;
    let main = common.parent().filter(|_| common.ends_with(".git")).unwrap_or(checkout);
    Ok(Some(main.to_path_buf()))
}

/// Returns the main checkout of the repository that holds `folder`, and the repository's name in the address of its
/// `origin` remote.
///
/// # Errors
///
/// Returns [`Error::Config`] when `folder` is in no repository, or the repository has no `origin` remote, and
/// [`Error::Validation`] when the address names no repository.
pub fn repository_at(folder: &Path) -> Result<(PathBuf, RepoId)> {
    let root = main_checkout(folder)?
        .ok_or_else(|| Error::Config(format!("{} is not in a git repository", folder.display())))?;
    let remote = git_in(&root).args(["remote", "get-url", "origin"]).output()?;
    if !remote.status.success() {
        return Err(Error::Config(format!("{} has no remote named origin", root.display())));
    }
    let repo = RepoId::from_remote_url(&String::from_utf8_lossy(&remote.stdout))?;
    Ok((root, repo))
}

fn present<T>(read: io::Result<T>) -> Result<Option<T>> {
    match read {
        Ok(value) => Ok(Some(value)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

#[cfg(test)]
mod tests;
