//! Archons that a repository defines in `.agents/archons/<name>.toml` of its main checkout. Whoever can change the
//! repository can change them, so each one stays within its project unless the machine config approves more.

use std::fs;
use std::path::{Component, Path, PathBuf};

use egregore_contracts::ids::RepoId;
use egregore_contracts::xdg::agent_socket_path;

use crate::archon_files::{archon_paths_with, archon_stem, read_file};
use crate::error::{Error, Result};
use crate::machine::{ArchonApproval, ProjectEntry, expand_home};
use crate::persistent::{
    ArchonConfig, ArchonSource, MAX_PROJECT_ARCHON_NAME, is_archon_name_character, is_host_path,
    validate_custom_archon_name,
};
use crate::places::Texts;

/// Longest path that Linux binds a Unix socket to.
const MAX_SOCKET_PATH: usize = 107;

/// The folder of a project's archon files, from the root of its checkout.
pub const PROJECT_ARCHONS_DIR: &str = ".agents/archons";

/// Returns the name of the archon that `<stem>.toml` of the project `repo` defines: `acme__app__docs` for `docs.toml` of
/// `acme/app`. No other pair of a project and a file gives the same name.
///
/// # Errors
///
/// Returns [`Error::Config`] when `stem` is no archon name, or the whole name is over 64 characters.
pub(crate) fn project_archon_name(repo: &str, stem: &str) -> Result<String> {
    validate_custom_archon_name(stem)?;
    let name = format!("{}{}", archon_name_prefix(repo)?, escaped_part(stem));
    if name.len() > MAX_PROJECT_ARCHON_NAME {
        return Err(Error::Config(format!(
            "the archon's name `{name}` has {} characters, and at most {MAX_PROJECT_ARCHON_NAME} fit. Shorten the \
             file's name",
            name.len()
        )));
    }
    Ok(name)
}

/// Separates the parts of a project archon's name: the segments of the repository, then the file.
const PART_SEPARATOR: &str = "__";

/// Starts an escaped character in a part, which its code point in hexadecimal and a `-` follow.
const ESCAPE: &str = "___";

/// Returns what the name of each archon of the project `repo` starts with. The case of `repo` does not count, as on a
/// forge.
fn archon_name_prefix(repo: &str) -> Result<String> {
    let repo = RepoId::parse(repo)?.to_string().to_ascii_lowercase();
    Ok(repo.split('/').map(|segment| escaped_part(segment) + PART_SEPARATOR).collect())
}

/// Returns `part` in the characters of an archon name, because the name becomes part of a socket path, a systemd unit, and
/// a folder. Every other character is escaped, and so is each `_` at an end of `part` or beside another escaped character
/// or `_`. The number of `_` in a row then tells a literal one, a separator, and an escape apart, so the parts can be read
/// back from the whole name.
fn escaped_part(part: &str) -> String {
    let characters: Vec<char> = part.chars().collect();
    let is_plain = |character: Option<&char>| character.is_some_and(|&c| c != '_' && is_archon_name_character(c));
    let is_literal = |at: usize| match characters.get(at) {
        Some('_') => at > 0 && is_plain(characters.get(at - 1)) && is_plain(characters.get(at + 1)),
        character => is_plain(character),
    };
    let escaped = characters.iter().enumerate().map(|(at, &character)| {
        if is_literal(at) { character.to_string() } else { format!("{ESCAPE}{:x}-", u32::from(character)) }
    });
    escaped.collect()
}

/// Returns whether `name` can be the name of an archon of `project`, whether or not a file defines it now.
#[must_use]
pub fn names_archon_of(project: &ProjectEntry, name: &str) -> bool {
    let is_one_part =
        |rest: &str| rest.starts_with(|first: char| first != '_') && !rest.replace(ESCAPE, "").contains(PART_SEPARATOR);
    archon_name_prefix(&project.repo).is_ok_and(|prefix| name.strip_prefix(&prefix).is_some_and(is_one_part))
}

/// Returns the folder of the archon files in the checkout of `project`.
#[must_use]
pub fn project_archons_dir(project: &ProjectEntry) -> PathBuf {
    project.path.join(PROJECT_ARCHONS_DIR)
}

/// Returns the archon files of `project`, sorted. A checkout that is missing or has no such folder has none.
///
/// # Errors
///
/// Returns [`Error::Config`] when the folder cannot be read, or a link leads it out of its place in the checkout.
pub fn project_archon_paths(project: &ProjectEntry) -> Result<Vec<PathBuf>> {
    project_archon_paths_with(project, &Texts::default())
}

/// Returns the archon files as [`project_archon_paths`] does, from `texts`.
pub(crate) fn project_archon_paths_with(project: &ProjectEntry, texts: &Texts) -> Result<Vec<PathBuf>> {
    let dir = project_archons_dir(project);
    let paths = archon_paths_with(&dir, texts)?;
    if !paths.is_empty() && canonical(&dir, texts)? != canonical_archons_dir(project)? {
        return Err(Error::Config(format!(
            "{} is a link or under one. Keep the folder in the checkout, where the guardrails cover it",
            dir.display()
        )));
    }
    Ok(paths)
}

/// Reads one archon file of `project` as it is written, before any default or approval.
///
/// # Errors
///
/// Returns [`Error::Config`] starting with `path` when the file does not parse, gives no valid name, or is a link out of
/// `.agents/archons/`.
pub(crate) fn read_project_file(project: &ProjectEntry, path: &Path, texts: &Texts) -> Result<ArchonConfig> {
    if !canonical(path, texts)?.starts_with(canonical_archons_dir(project)?) {
        return Err(Error::Config(format!("{} is a link out of {PROJECT_ARCHONS_DIR}", path.display())));
    }
    let name = project_archon_name(&project.repo, &archon_stem(path)?)
        .map_err(|err| Error::Config(format!("{}: {}", path.display(), err.into_reason())))?;
    read_file(path, name, ArchonSource::ProjectFile { repo: project.repo.clone(), path: path.to_path_buf() }, texts)
}

/// The archons of one checkout as its files define them, before any default or approval. A reload can settle them again
/// under another machine config.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectArchons(Vec<ArchonConfig>);

impl ProjectArchons {
    /// Reads the archon files of `project`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] for the first file that does not parse, gives no valid name, or is a link out of
    /// `.agents/archons/`, or when the folder cannot be read.
    pub fn read(project: &ProjectEntry) -> Result<Self> {
        let paths = project_archon_paths(project)?;
        let on_disk = Texts::default();
        paths.iter().map(|path| read_project_file(project, path, &on_disk)).collect::<Result<_>>().map(Self)
    }

    /// Returns the archons with the project's defaults applied and each path canonical.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] naming the file and the key of the first archon that reaches beyond the project without an
    /// approval in the machine config, or fails [`ArchonConfig::validate`].
    pub fn settle(&self, project: &ProjectEntry) -> Result<Vec<ArchonConfig>> {
        let on_disk = Texts::default();
        self.0.iter().map(|archon| settle_project_archon(archon, project, &on_disk)).collect()
    }
}

/// Returns `archon` as the daemon runs it: with the defaults of `project`, and its paths canonical.
///
/// # Errors
///
/// Returns [`Error::Config`] naming the file and the key when the archon reaches beyond the project without an approval in
/// the machine config, or fails [`ArchonConfig::validate`].
pub(crate) fn settle_project_archon(
    archon: &ArchonConfig,
    project: &ProjectEntry,
    texts: &Texts,
) -> Result<ArchonConfig> {
    let request = Request::of(archon, project, texts)?;
    request.require_approved_grants()?;
    let mut settled = archon.clone();
    settled.read_only_paths = request.read_only_paths()?;
    settled.prompt_file = archon.prompt_file.as_deref().map(|prompt| request.prompt_file(prompt)).transpose()?;
    settled.implement_in = request.own_repositories("implement_in", &archon.implement_in)?;
    if let Some(watch) = &mut settled.watch.factory {
        request.own_repositories("watch.factory.repos", &watch.repos)?;
        // An empty list would watch every repository of the machine.
        watch.repos = vec![project.repo.clone()];
    }
    settled.validate()?;
    require_bindable_socket(&settled, &agent_socket_path(&settled.name)?)?;
    Ok(settled)
}

/// Refuses a name that makes the path of the archon's `socket` too long. The path starts with the runtime directory of this
/// machine, which contains the user id or the home directory.
fn require_bindable_socket(archon: &ArchonConfig, socket: &Path) -> Result<()> {
    let excess = socket.as_os_str().len().saturating_sub(MAX_SOCKET_PATH);
    if excess == 0 {
        return Ok(());
    }
    Err(archon.refusal(
        "",
        &format!(
            "has a name that makes its socket {} longer than {MAX_SOCKET_PATH} bytes. Shorten the file's name by \
             {excess} characters",
            socket.display()
        ),
    ))
}

/// Refuses to start an archon of a project when one of its settled paths now leads elsewhere, as after a commit put a
/// link in its place. An archon can wake before the next reload settles its paths again.
///
/// # Errors
///
/// Returns [`Error::Config`] naming the first path that is gone or leads elsewhere.
pub fn require_settled_paths(archon: &ArchonConfig) -> Result<()> {
    if !matches!(archon.source, ArchonSource::ProjectFile { .. }) {
        return Ok(());
    }
    let mut paths = archon.read_only_paths.iter().chain(&archon.prompt_file);
    match paths.find(|path| !fs::canonicalize(path).is_ok_and(|target| target == **path)) {
        None => Ok(()),
        Some(moved) => Err(archon.refusal("", &format!("names {}, which is gone or is now a link", moved.display()))),
    }
}

/// What an archon file asks for, beside what its project and the machine config allow.
struct Request<'a> {
    archon: &'a ArchonConfig,
    project: &'a ProjectEntry,
    texts: &'a Texts,
    checkout: PathBuf,
    /// The file's name without `.toml`, which keys the approval.
    stem: String,
    approval: Option<&'a ArchonApproval>,
}

impl<'a> Request<'a> {
    fn of(archon: &'a ArchonConfig, project: &'a ProjectEntry, texts: &'a Texts) -> Result<Self> {
        let stem = archon.path().map(archon_stem).transpose()?.unwrap_or_default();
        let approval = project.archons.iter().find(|approval| approval.name == stem);
        Ok(Self { archon, project, texts, checkout: canonical(&project.path, texts)?, stem, approval })
    }

    fn refusal(&self, reason: &str) -> Error {
        self.archon.refusal("", reason)
    }

    fn unapproved(&self, key: &str, asked: &str) -> Error {
        let table = ArchonApproval::table(&self.project.repo, &self.stem);
        self.refusal(&format!(
            "asks for {key} `{asked}`, which the machine config does not approve. To approve it, add it to {key} in \
             {table}"
        ))
    }

    fn require_approved_grants(&self) -> Result<()> {
        let approved = self.approval.map_or(&[][..], |approval| &approval.swarm_grants);
        match self.archon.swarm_grants.iter().find(|grant| !approved.contains(grant)) {
            Some(grant) => Err(self.unapproved("swarm_grants", grant.as_str())),
            None => Ok(()),
        }
    }

    fn read_only_paths(&self) -> Result<Vec<PathBuf>> {
        match self.archon.read_only_paths.as_slice() {
            [] => Ok(vec![self.checkout.clone()]),
            paths => paths.iter().map(|path| self.read_only_path(path)).collect(),
        }
    }

    fn read_only_path(&self, path: &Path) -> Result<PathBuf> {
        let shown = path.display();
        if path.as_os_str().is_empty() {
            return Err(self.refusal("read_only_paths entries must not be empty"));
        }
        if path.components().any(|part| part == Component::ParentDir) {
            return Err(self.refusal(&format!("read_only_paths entry `{shown}` must not contain `..`")));
        }
        if is_host_path(path) {
            return self.approved_host_path(path);
        }
        // Bubblewrap follows links, so compare where the path leads.
        let target = self.resolve("read_only_paths", path, &self.checkout.join(path))?;
        if !target.starts_with(&self.checkout) {
            return Err(self.refusal(&format!("read_only_paths entry `{shown}` leads out of the checkout")));
        }
        Ok(target)
    }

    fn approved_host_path(&self, path: &Path) -> Result<PathBuf> {
        let unapproved = || self.unapproved("read_only_paths", &path.display().to_string());
        let approved = self.approval.map_or(&[][..], |approval| &approval.read_only_paths);
        if approved.is_empty() {
            return Err(unapproved());
        }
        let target = self.resolve("read_only_paths", path, &expand_home(path, "read_only_paths")?)?;
        for approved in approved {
            let approved = expand_home(approved, "read_only_paths")?;
            // An approved path that is not there covers nothing.
            if fs::canonicalize(approved).is_ok_and(|approved| target.starts_with(approved)) {
                return Ok(target);
            }
        }
        Err(unapproved())
    }

    fn prompt_file(&self, prompt: &Path) -> Result<PathBuf> {
        let dir = self.checkout.join(PROJECT_ARCHONS_DIR);
        let target = self.resolve("prompt_file", prompt, &dir.join(prompt))?;
        if !target.starts_with(&dir) {
            return Err(self.refusal(&format!(
                "prompt_file `{}` leads out of {PROJECT_ARCHONS_DIR}, where the guardrails cover it",
                prompt.display()
            )));
        }
        Ok(target)
    }

    /// Returns `repos` as the machine config spells the project, and refuses any other repository in `key`.
    fn own_repositories(&self, key: &str, repos: &[String]) -> Result<Vec<String>> {
        let own = &self.project.repo;
        match repos.iter().find(|repo| !repo.eq_ignore_ascii_case(own)) {
            Some(other) => {
                Err(self.refusal(&format!("{key} names `{other}`, and an archon of {own} may name only {own}")))
            }
            None => Ok(repos.iter().map(|_| own.clone()).collect()),
        }
    }

    fn resolve(&self, key: &str, written: &Path, path: &Path) -> Result<PathBuf> {
        self.texts
            .canonicalize(path)
            .map_err(|err| self.refusal(&format!("{key} names `{}`, which cannot be read: {err}", written.display())))
    }
}

fn canonical_archons_dir(project: &ProjectEntry) -> Result<PathBuf> {
    Ok(canonical(&project.path, &Texts::default())?.join(PROJECT_ARCHONS_DIR))
}

fn canonical(path: &Path, texts: &Texts) -> Result<PathBuf> {
    texts.canonicalize(path).map_err(|err| Error::Config(format!("{}: cannot be read: {err}", path.display())))
}

#[cfg(test)]
mod tests;
