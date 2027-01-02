//! The skills, commands, and MCP servers on this machine that a role can receive.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use egregore_contracts::declared_env::{resolve_manifest_path, skills_in};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::places::Texts;

/// Folders under the home directory whose `skills` and `commands` folders are listed.
const HOME_LIBRARIES: [&str; 2] = [".claude", ".agents"];

/// The folder of a repository whose `skills` and `commands` folders are listed.
const PROJECT_LIBRARY: &str = ".agents";

/// A skill or a command that `agents.<role>` can name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LibraryEntry {
    pub name: String,
    /// What the file says it is for, or nothing when it does not say.
    pub description: String,
    /// The path as a config file names it: from `~/`, from the repository root, or as the config already writes it.
    pub path: String,
}

/// Where a place looks for its entries.
#[derive(Debug, Clone, Copy)]
pub enum Shelf<'a> {
    /// The home directory.
    Home(&'a Path),
    /// A project's checkout, with the home directory that `~/` stands for.
    Project { root: &'a Path, home: &'a Path },
}

impl<'a> Shelf<'a> {
    /// Returns the skills that `declared`, a config file's `skills` entries, name, then the other ones on the shelf.
    #[must_use]
    pub fn skills(self, declared: &[String]) -> Vec<LibraryEntry> {
        self.entries("skills", declared, skill_files)
    }

    /// Returns the names of the skills that `declared` names and those on the shelf, without reading `SKILL.md` files.
    #[must_use]
    pub fn skill_names(self, declared: &[String]) -> Vec<String> {
        self.locate("skills", declared, skill_files).into_iter().map(|(name, _, _)| name).collect()
    }

    /// Returns the commands that `declared`, a config file's `commands` entries, name, then the other ones on the
    /// shelf.
    #[must_use]
    pub fn commands(self, declared: &[String]) -> Vec<LibraryEntry> {
        self.entries("commands", declared, |path| {
            if path.is_file() {
                return vec![(None, path.to_path_buf())];
            }
            let mut files = Texts::default().files_in(path);
            files.retain(|file| file.extension().is_some_and(|ext| ext == "md"));
            files.into_iter().map(|file| (file_name(&file), file)).collect()
        })
    }

    /// Returns one entry per file, reading each file's front matter for its description.
    fn entries(
        self,
        folder: &str,
        declared: &[String],
        find: impl Fn(&Path) -> Vec<(Option<String>, PathBuf)>,
    ) -> Vec<LibraryEntry> {
        self.locate(folder, declared, find)
            .into_iter()
            .map(|(name, path, file)| LibraryEntry { name, description: description(&file), path })
            .collect()
    }

    /// Returns `(name, written_path, file)` for each distinct file below `declared` and the shelf's own `folder`.
    fn locate(
        self,
        folder: &str,
        declared: &[String],
        find: impl Fn(&Path) -> Vec<(Option<String>, PathBuf)>,
    ) -> Vec<(String, String, PathBuf)> {
        let mut seen = BTreeSet::new();
        let mut found = Vec::new();
        let (root, home) = self.roots();
        for written in declared.iter().cloned().chain(self.folders(folder)) {
            let Ok(path) = resolve_manifest_path(&written, folder, root, home) else { continue };
            for (below, file) in find(&path) {
                if seen.insert(fs::canonicalize(&file).unwrap_or_else(|_| file.clone())) {
                    let written = written.trim_end_matches('/');
                    let path = below.map_or_else(|| written.to_owned(), |below| format!("{written}/{below}"));
                    found.push((entry_name(&path), path, file));
                }
            }
        }
        found
    }

    fn folders(self, folder: &str) -> Vec<String> {
        match self {
            Self::Home(_) => HOME_LIBRARIES.iter().map(|library| format!("~/{library}/{folder}")).collect(),
            Self::Project { .. } => vec![format!("{PROJECT_LIBRARY}/{folder}")],
        }
    }

    const fn roots(self) -> (Option<&'a Path>, &'a Path) {
        match self {
            Self::Home(home) => (None, home),
            Self::Project { root, home } => (Some(root), home),
        }
    }
}

/// Returns the names of the MCP servers in Claude Code's own setup. Their definitions can hold secrets, so nothing else
/// of them leaves this function.
#[must_use]
pub fn user_servers(home: &Path) -> Vec<String> {
    #[derive(Deserialize)]
    struct Setup {
        #[serde(default, rename = "mcpServers")]
        servers: std::collections::BTreeMap<String, serde::de::IgnoredAny>,
    }
    let setup = fs::read_to_string(home.join(".claude.json")).ok().and_then(|text| serde_json::from_str(&text).ok());
    setup.map(|setup: Setup| setup.servers.into_keys().collect()).unwrap_or_default()
}

fn skill_files(path: &Path) -> Vec<(Option<String>, PathBuf)> {
    let is_one = path.join("SKILL.md").is_file();
    skills_in(path).into_iter().map(|dir| (if is_one { None } else { file_name(&dir) }, dir.join("SKILL.md"))).collect()
}

fn file_name(path: &Path) -> Option<String> {
    path.file_name().map(|name| name.to_string_lossy().into_owned())
}

fn entry_name(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.strip_suffix(".md").unwrap_or(name).to_owned()
}

/// Returns the `description` in the front matter of `file`.
fn description(file: &Path) -> String {
    #[derive(Deserialize)]
    struct FrontMatter {
        #[serde(default)]
        description: String,
    }
    let text = fs::read_to_string(file).unwrap_or_else(|_| String::new());
    front_matter(&text).map_or_else(String::new, |matter: FrontMatter| matter.description.trim().to_owned())
}

/// Returns the YAML front matter of `text`, or `None` when it has none that reads as a `T`.
pub(crate) fn front_matter<T: DeserializeOwned>(text: &str) -> Option<T> {
    let mut lines = text.lines();
    if lines.next() != Some("---") {
        return None;
    }
    let mut matter = Vec::new();
    for line in lines {
        if line == "---" {
            return serde_yaml_ng::from_str(&matter.join("\n")).ok();
        }
        matter.push(line);
    }
    None
}

#[cfg(test)]
mod tests;
