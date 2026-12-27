//! The settings of a config file as a person reads and types them.

use std::fs;
use std::path::{Path, PathBuf};

use toml_edit::Value;

use crate::edit::set_value;
use crate::error::{Error, Result};
use crate::migration::ConfigFile;
use crate::resolved::ResolvedConfig;
use crate::schema::{Field, Source, fields};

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
    /// Returns [`Error::Io`] when a file can no longer be read, and [`Error::Config`] when it is no longer TOML.
    pub fn settings_files(&self) -> Result<Vec<SettingsFile>> {
        let manifest = self.project.as_ref().and_then(|project| project.manifest.as_ref()).map(|loaded| &loaded.path);
        let machine = self.machine.as_ref().map(|loaded| &loaded.path);
        [(ConfigFile::Manifest, manifest), (ConfigFile::Machine, machine)]
            .into_iter()
            .filter_map(|(file, path)| path.map(|path| SettingsFile::read(file, path)))
            .collect()
    }
}

impl SettingsFile {
    fn read(file: ConfigFile, path: &Path) -> Result<Self> {
        Ok(Self { file, path: path.to_path_buf(), fields: fields(file, &fs::read_to_string(path)?)? })
    }

    /// Sets `field` to `text` as a person types it, or back to its default when `text` is `None`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`], and leaves the file as it was, when `text` is not a value the setting accepts.
    pub fn set(&self, field: &Field, text: Option<&str>) -> Result<()> {
        let value = text.map(|text| field.parse(text)).transpose()?;
        set_value(self.file, &self.path, &field.steps, value)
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

    /// Returns the values to pick from, or nothing for a setting that takes any value of its type.
    #[must_use]
    pub fn choices(&self) -> Vec<String> {
        match self.doc.kind.as_str() {
            "boolean" => vec!["true".to_owned(), "false".to_owned()],
            _ => self.doc.allowed.iter().map(|(value, _)| value.clone()).collect(),
        }
    }

    /// Whether the file sets the value.
    #[must_use]
    pub fn is_set(&self) -> bool {
        self.setting.source != Source::Default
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

    fn parse(&self, text: &str) -> Result<Value> {
        if self.is_string() {
            return Ok(text.into());
        }
        text.trim().parse().ok().ok_or_else(|| {
            Error::Config(format!("`{}` takes a value of type {}, not `{text}`", self.setting.key, self.doc.kind))
        })
    }

    fn is_string(&self) -> bool {
        self.doc.kind == "string"
    }
}

#[cfg(test)]
mod tests;
