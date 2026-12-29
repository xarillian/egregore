//! The templates a person can edit: the pull request description, the snag issue, and the comment signature.
//!
//! Each is the first file found of the project's, the machine's, and the one egregore ships, used whole.

use std::path::{Path, PathBuf};
use std::{fmt, fs, io};

use egregore_contracts::xdg::xdg_path;

use crate::config::{ForgeKind, TemplatePlaces};
use crate::error::{Error, Result};
use crate::template::placeholders;

/// The description of a pull request. An agent or a person fills it in, so it has no placeholders.
pub const PULL_REQUEST: Template = Template {
    name: "pull-request",
    shipped: include_str!("templates/pull-request.md"),
    project_file: ProjectFile::ReadByForge,
    placeholders: &[],
};

/// The body of the issue that `egregore snag` files.
pub const SNAG: Template = Template {
    name: "snag",
    shipped: include_str!("templates/snag.md"),
    project_file: ProjectFile::At(".agents/templates/snag.md"),
    placeholders: &[
        Placeholder { name: "summary", meaning: "What the reporting agent observed" },
        Placeholder { name: "hypothesis", meaning: "The suspected cause, marked as not verified" },
        Placeholder { name: "kind", meaning: "`repair` or `improvement`" },
        Placeholder { name: "repo", meaning: "The repository the snag was seen in" },
        Placeholder { name: "model", meaning: "The model of the reporting agent" },
        Placeholder { name: "occurrences", meaning: "How many times the ledger recorded the snag" },
        Placeholder { name: "fingerprint", meaning: "The ID that the ledger groups repeats of the snag by" },
    ],
};

/// The visible signature at the end of each forge comment an agent posts.
pub const COMMENT_SIGNATURE: Template = Template {
    name: "comment-signature",
    shipped: include_str!("templates/comment-signature.md"),
    project_file: ProjectFile::At(".agents/templates/comment-signature.md"),
    placeholders: &[
        Placeholder { name: "model", meaning: "The model of the agent that comments" },
        Placeholder { name: "work", meaning: "What the agent works on, such as `issue-12` or `pr-47`" },
    ],
};

/// Every template a person can edit.
pub const TEMPLATES: [Template; 3] = [PULL_REQUEST, SNAG, COMMENT_SIGNATURE];

/// A `{{name}}` that egregore fills in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placeholder {
    pub name: &'static str,
    pub meaning: &'static str,
}

/// A template that egregore ships and a project or a machine can replace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Template {
    name: &'static str,
    shipped: &'static str,
    project_file: ProjectFile,
    placeholders: &'static [Placeholder],
}

/// Where to look for the templates of a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateScope {
    /// Root of the checkout that a command works on, which can be a worktree.
    pub checkout: PathBuf,
    /// Root of the main checkout, which is `checkout` itself outside a worktree.
    pub main_checkout: PathBuf,
    pub forge: ForgeKind,
    /// The machine's templates. `None` leaves them out.
    pub machine_dir: Option<PathBuf>,
}

/// Where a project keeps its own version of a template.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProjectFile {
    /// Where the project's forge reads its pull request template, in the checkout that a command works on. A branch
    /// that changes the template is checked against its own copy.
    ReadByForge,
    /// This path in the main checkout. `.agents/` can be untracked, and an unmerged branch must not put text into
    /// another agent's prompt.
    At(&'static str),
}

impl ProjectFile {
    /// Returns the root of the checkout that holds the file.
    fn root(self, scope: &TemplateScope) -> &Path {
        match self {
            Self::ReadByForge => &scope.checkout,
            Self::At(_) => &scope.main_checkout,
        }
    }
}

impl Template {
    /// Returns the template called `name`.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        TEMPLATES.into_iter().find(|template| template.name == name)
    }

    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// Returns the text that egregore ships.
    #[must_use]
    pub const fn shipped(&self) -> &'static str {
        self.shipped
    }

    /// Returns the placeholders that egregore fills in.
    #[must_use]
    pub const fn placeholders(&self) -> &'static [Placeholder] {
        self.placeholders
    }

    /// Finds the template in use in `scope`: the project's file, then the machine's, then the shipped text.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] naming the path when a file exists and cannot be read, such as a dangling symlink, or
    /// when a project's file links out of the checkout. It never goes on to the next place, because the person would not learn that egregore ignores their template.
    pub fn find(&self, scope: &TemplateScope) -> Result<FoundTemplate> {
        if let Some(path) = self.project_path(scope)?
            && let Some(text) = read_if_present(&path)?
        {
            refuse_link_out_of(self.project_file.root(scope), &path)?;
            return Ok(self.found(text, TemplateSource::Project(path)));
        }
        if let Some(path) = scope.machine_dir.as_ref().map(|dir| dir.join(self.name).with_extension("md"))
            && let Some(text) = read_if_present(&path)?
        {
            return Ok(self.found(text, TemplateSource::Machine(path)));
        }
        Ok(self.as_shipped())
    }

    /// Returns the template as egregore ships it, whatever files exist.
    #[must_use]
    pub fn as_shipped(&self) -> FoundTemplate {
        self.found(self.shipped.to_owned(), TemplateSource::Shipped)
    }

    const fn found(&self, text: String, source: TemplateSource) -> FoundTemplate {
        FoundTemplate { template: *self, text, source }
    }

    fn project_path(&self, scope: &TemplateScope) -> Result<Option<PathBuf>> {
        let root = self.project_file.root(scope);
        match self.project_file {
            ProjectFile::At(path) => Ok(Some(root.join(path))),
            ProjectFile::ReadByForge => first_in(root, scope.forge.pull_request_template_places()),
        }
    }
}

/// The template in use, and where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundTemplate {
    template: Template,
    text: String,
    source: TemplateSource,
}

impl FoundTemplate {
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    #[must_use]
    pub const fn source(&self) -> &TemplateSource {
        &self.source
    }

    /// Returns the placeholders in the template that egregore does not fill in. A template that egregore fills nothing
    /// into has none.
    #[must_use]
    pub fn unfilled_placeholders(&self) -> Vec<&str> {
        let known = self.template.placeholders;
        if known.is_empty() {
            return Vec::new();
        }
        let is_known = |name: &str| known.iter().any(|placeholder| placeholder.name == name);
        placeholders(&self.text).into_iter().filter(|name| !is_known(name)).collect()
    }
}

/// Where a template in use came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplateSource {
    Project(PathBuf),
    Machine(PathBuf),
    Shipped,
}

impl fmt::Display for TemplateSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Project(path) | Self::Machine(path) => path.display().fmt(f),
            Self::Shipped => f.write_str("the template that egregore ships"),
        }
    }
}

/// Resolves the directory that holds this machine's templates, `~/.config/egregore/templates`.
///
/// # Errors
///
/// Returns [`Error::Config`] if neither `XDG_CONFIG_HOME` nor `HOME` is set.
pub fn machine_templates_dir() -> Result<PathBuf> {
    xdg_path("XDG_CONFIG_HOME", &[".config"], "templates", "the machine's templates")
}

/// Returns the first file under `checkout` that `places` names.
fn first_in(checkout: &Path, places: TemplatePlaces) -> Result<Option<PathBuf>> {
    for directory in places.directories {
        let files = files_in(&checkout.join(directory))?;
        let named = |name: &str| {
            files.iter().find(|path| {
                path.file_name()
                    .and_then(|file| file.to_str())
                    .is_some_and(|file| places.letter_case.matches(name, file))
            })
        };
        if let Some(path) = places.names.iter().find_map(|name| named(name)) {
            return Ok(Some(path.clone()));
        }
    }
    Ok(None)
}

/// Returns the entries of `directory` that are not directories, sorted, or none when there is no such directory. A
/// dangling symlink is among them.
fn files_in(directory: &Path) -> Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(err) if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => {
            return Ok(Vec::new());
        }
        Err(err) => return Err(unreadable(directory, &err)),
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = entry.map_err(|err| unreadable(directory, &err))?.path();
        if !path.is_dir() {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

/// Reads the file at `path`, or returns `None` when nothing is there. A dangling symlink is an error.
fn read_if_present(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == io::ErrorKind::NotFound && !path.is_symlink() => Ok(None),
        Err(err) => Err(unreadable(path, &err)),
    }
}

/// Refuses a project's template at `path` that links to a file outside `checkout`. A merged branch could otherwise point
/// the comment signature at a secret of this machine, which agents would then post.
fn refuse_link_out_of(checkout: &Path, path: &Path) -> Result<()> {
    if !path.is_symlink() {
        return Ok(());
    }
    let resolve = |path: &Path| fs::canonicalize(path).map_err(|err| unreadable(path, &err));
    if resolve(path)?.starts_with(resolve(checkout)?) {
        return Ok(());
    }
    Err(Error::Config(format!("the template at {} links to a file outside the project", path.display())))
}

fn unreadable(path: &Path, err: &io::Error) -> Error {
    Error::Config(format!("cannot read the template at {}: {err}", path.display()))
}

#[cfg(test)]
mod tests;
