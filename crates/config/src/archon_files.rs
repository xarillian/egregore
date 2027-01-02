//! Archons that each have a file of their own, `<name>.toml`, in the `archons/` folder beside the machine config.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::keyed::Keyed as _;
use crate::machine::DaemonConfig;
use crate::persistent::{ArchonConfig, ArchonFields, ArchonSource, is_host_path};
use crate::places::Texts;

/// The extension of an archon's file. Any other file in the folder, such as a prompt, is no archon. Neither is a hidden
/// file, such as the lock `.#docs.toml` that Emacs keeps beside a file with unsaved changes.
const ARCHON_EXTENSION: &str = "toml";

/// The archons that the machine defines in files, which load together with its config.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArchonFiles {
    /// The machine config beside the folder, which errors name.
    config: PathBuf,
    archons: Vec<ArchonConfig>,
}

impl ArchonFiles {
    /// Reads the archons in the `archons/` folder beside the machine config at `config`. A missing folder holds none.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] starting with the path when the folder or a file in it cannot be read or parsed.
    pub fn beside(config: &Path) -> Result<Self> {
        Self::beside_with(config, &Texts::default())
    }

    /// Reads the archons as [`Self::beside`] does, from `texts`.
    pub(crate) fn beside_with(config: &Path, texts: &Texts) -> Result<Self> {
        let paths = archon_paths_with(&archons_dir(config), texts)?;
        let archons = paths.iter().map(|path| read_machine_file(path, texts)).collect::<Result<_>>()?;
        Ok(Self::of(config, archons))
    }

    pub(crate) fn of(config: &Path, archons: Vec<ArchonConfig>) -> Self {
        Self { config: config.to_path_buf(), archons }
    }

    pub(crate) fn config(&self) -> &Path {
        &self.config
    }

    pub(crate) fn archons(&self) -> &[ArchonConfig] {
        &self.archons
    }
}

/// The text of a machine config and the archon files that load with it.
#[derive(Debug, Clone, Copy)]
pub struct MachineText<'a> {
    pub text: &'a str,
    pub archons: &'a ArchonFiles,
}

impl MachineText<'_> {
    /// Loads the text as [`DaemonConfig::load`] loads the file.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] if the text does not parse or fails validation.
    pub fn parse(self) -> Result<DaemonConfig> {
        DaemonConfig::parse_beside(self.text, self.archons)
    }
}

/// Returns the folder of the machine's archon files, which is beside the machine config at `config`.
#[must_use]
pub fn archons_dir(config: &Path) -> PathBuf {
    config.with_file_name("archons")
}

/// Returns the archon files directly in `dir`, sorted. A missing folder has none.
///
/// # Errors
///
/// Returns [`Error::Config`] for any other failure to read the folder, because an empty answer would stop every archon
/// in it.
pub fn archon_paths(dir: &Path) -> Result<Vec<PathBuf>> {
    archon_paths_with(dir, &Texts::default())
}

/// Returns the archon files as [`archon_paths`] does, with the ones that `texts` drafts and without the ones that are to
/// go.
pub(crate) fn archon_paths_with(dir: &Path, texts: &Texts) -> Result<Vec<PathBuf>> {
    let mut paths = match fs::read_dir(dir) {
        Ok(entries) => entries.map(|entry| entry.map(|entry| entry.path())).collect(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err),
    }
    .map_err(|err: io::Error| Error::Config(format!("{}: cannot read the folder: {err}", dir.display())))?;
    texts.apply_drafts(dir, &mut paths);
    paths.retain(|path| is_archon_file(path));
    paths.sort();
    Ok(paths)
}

fn is_archon_file(path: &Path) -> bool {
    let is_hidden = path.file_name().is_some_and(|name| name.to_string_lossy().starts_with('.'));
    path.extension().is_some_and(|extension| extension == ARCHON_EXTENSION) && !is_hidden && !path.is_dir()
}

/// Reads one archon file of the machine. A relative `prompt_file` starts at the folder of the file.
///
/// # Errors
///
/// Returns [`Error::Config`] starting with `path` when the file cannot be read or parsed.
pub(crate) fn read_machine_file(path: &Path, texts: &Texts) -> Result<ArchonConfig> {
    let mut archon = read_file(path, archon_stem(path)?, ArchonSource::MachineFile(path.to_path_buf()), texts)?;
    if let (Some(prompt), Some(dir)) = (&mut archon.prompt_file, path.parent())
        && !is_host_path(prompt)
    {
        *prompt = dir.join(&*prompt);
    }
    archon.validate()?;
    Ok(archon)
}

/// Reads the archon `name` from the file at `path`, whose keys are those of `[archons.<name>]`, without a check of the
/// values.
///
/// # Errors
///
/// Returns [`Error::Config`] starting with `path` when the file cannot be read, is not TOML, or holds an unknown key.
pub(crate) fn read_file(path: &Path, name: String, source: ArchonSource, texts: &Texts) -> Result<ArchonConfig> {
    let refused = |reason: String| Error::Config(format!("{}: {reason}", path.display()));
    let text = texts
        .read(path)
        .map_err(|err| refused(err.into_reason()))?
        .ok_or_else(|| refused("the file is gone".to_owned()))?;
    let fields: ArchonFields = toml::from_str(&text).map_err(|err| refused(err.to_string()))?;
    Ok(ArchonConfig { source, ..ArchonConfig::from_keyed(name, fields) })
}

/// Returns the name that the file at `path` gives its archon.
pub(crate) fn archon_stem(path: &Path) -> Result<String> {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .map(str::to_owned)
        .ok_or_else(|| Error::Config(format!("{}: the file name is not valid Unicode", path.display())))
}

#[cfg(test)]
mod tests;
