//! The settings in force in each config file of a folder.

use std::fs;
use std::path::{Path, PathBuf};

use toml_edit::Value;

use crate::archon_files::{ArchonFiles, MachineText};
use crate::error::{Error, Result};
use crate::migration::ConfigFile;
use crate::resolved::ResolvedConfig;
use crate::schema::{Field, checkout_fields, fields};

/// A config file and every setting in force in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsFile {
    pub file: ConfigFile,
    pub path: PathBuf,
    pub fields: Vec<Field>,
}

impl ResolvedConfig {
    /// Returns the settings of the project's manifest and of the machine config, without the ones that are absent.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::Io`] when a file can no longer be read, and [`crate::Error::Config`] when it is no longer TOML.
    pub fn settings_files(&self) -> Result<Vec<SettingsFile>> {
        let manifest = self.project.as_ref().and_then(|project| project.manifest.as_ref()).map(|loaded| &loaded.path);
        let machine = self.machine.as_ref().map(|loaded| loaded.path.as_path());
        let manifest = manifest.map(|path| SettingsFile::read_manifest(path, machine));
        let machine = machine.map(|path| SettingsFile::read(ConfigFile::Machine, path));
        manifest.into_iter().chain(machine).collect()
    }
}

impl SettingsFile {
    fn read(file: ConfigFile, path: &Path) -> Result<Self> {
        Ok(Self { file, path: path.to_path_buf(), fields: fields(file, &fs::read_to_string(path)?)? })
    }

    /// Reads the manifest at `path` over the `[defaults]` of the machine config at `machine`.
    fn read_manifest(path: &Path, machine: Option<&Path>) -> Result<Self> {
        let machine = machine.map(|path| Ok::<_, Error>((fs::read_to_string(path)?, ArchonFiles::beside(path)?)));
        let machine = machine.transpose()?;
        let machine = machine.as_ref().map(|(text, archons)| MachineText { text, archons });
        let fields = checkout_fields(path, &fs::read_to_string(path)?, machine)?;
        Ok(Self { file: ConfigFile::Manifest, path: path.to_path_buf(), fields })
    }
}

impl Field {
    /// Returns the value as a person types it: a string without quotes, and anything else as TOML.
    #[must_use]
    pub fn text(&self) -> String {
        let value = &self.setting.value;
        self.is_string()
            .then(|| value.parse::<Value>().ok()?.as_str().map(str::to_owned))
            .flatten()
            .unwrap_or_else(|| value.clone())
    }

    /// Returns the value as JSON, or its TOML text when JSON has no form for it.
    #[must_use]
    pub fn json(&self) -> serde_json::Value {
        let value = &self.setting.value;
        toml::from_str::<toml::Table>(&format!("value = {value}"))
            .ok()
            .and_then(|mut table| serde_json::to_value(table.remove("value")).ok())
            .unwrap_or_else(|| value.clone().into())
    }

    fn is_string(&self) -> bool {
        self.doc.kind == "string"
    }
}

#[cfg(test)]
mod tests;
