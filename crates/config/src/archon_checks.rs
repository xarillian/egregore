//! The archons of a machine and its projects, checked one file at a time, so that a file that does not load hides no
//! other. The daemon itself refuses every file of a scope together.

use std::fs;
use std::path::{Path, PathBuf};

use crate::archon_files::{ArchonFiles, archon_paths_with, archons_dir, read_machine_file};
use crate::error::Result;
use crate::machine::{DaemonConfig, ProjectEntry};
use crate::persistent::ArchonConfig;
use crate::places::Texts;
use crate::project_archons::{
    project_archon_paths_with, project_archons_dir, read_project_file, settle_project_archon,
};

/// One archon file, or a folder of them that cannot be read.
#[derive(Debug)]
pub struct CheckedFile {
    pub path: PathBuf,
    /// The archon as the daemon runs it, or why it does not load.
    pub archon: Result<ArchonConfig>,
}

/// Every archon file of a machine config and of the projects it lists.
#[derive(Debug)]
pub struct CheckedArchons {
    pub files: Vec<CheckedFile>,
    /// The machine's own archon files that load.
    pub machine_files: ArchonFiles,
    /// The machine config with each archon that loads.
    pub config: Result<DaemonConfig>,
}

impl CheckedArchons {
    /// Reads the archon files that go with `text`, the machine config at `path`. When the machine config does not load,
    /// the projects it lists are not known, and only the machine's own files are read.
    #[must_use]
    pub fn read(path: &Path, text: &str) -> Self {
        Self::read_with(path, text, &Texts::default())
    }

    /// Reads the archon files as [`Self::read`] does, from `texts`.
    pub(crate) fn read_with(path: &Path, text: &str, texts: &Texts) -> Self {
        let dir = archons_dir(path);
        let mut files = check_each(&dir, archon_paths_with(&dir, texts), |file| read_machine_file(file, texts));
        let loaded = files.iter().filter_map(|file| file.archon.as_ref().ok()).cloned().collect();
        let machine_files = ArchonFiles::of(path, loaded);
        let mut config = DaemonConfig::parse_beside(text, &machine_files);
        if let Ok(config) = &mut config {
            for mut project in config.projects.clone() {
                // Drafts and places name a checkout by where it really is.
                project.path = fs::canonicalize(&project.path).unwrap_or(project.path);
                files.extend(check_project(config, &project, path, texts));
            }
        }
        Self { files, machine_files, config }
    }
}

/// Adds each archon of `project` that loads to `config`, the machine config at `path`.
fn check_project(config: &mut DaemonConfig, project: &ProjectEntry, path: &Path, texts: &Texts) -> Vec<CheckedFile> {
    check_each(&project_archons_dir(project), project_archon_paths_with(project, texts), |file| {
        let archon = settle_project_archon(&read_project_file(project, file, texts)?, project, texts)?;
        *config = config.with_project_archons(vec![archon.clone()], path)?;
        Ok(archon)
    })
}

fn check_each(
    dir: &Path,
    paths: Result<Vec<PathBuf>>,
    mut read: impl FnMut(&Path) -> Result<ArchonConfig>,
) -> Vec<CheckedFile> {
    match paths {
        Ok(paths) => paths.into_iter().map(|path| CheckedFile { archon: read(&path), path }).collect(),
        Err(err) => vec![CheckedFile { path: dir.to_path_buf(), archon: Err(err) }],
    }
}

#[cfg(test)]
mod tests;
