//! The templates a person can edit: the pull request description, the snag issue, and the comment signature.
//!
//! Each is the first file found of the project's, the machine's, and the one egregore ships, used whole.

use std::path::{Path, PathBuf};
use std::{fmt, fs, io};

use egregore_contracts::git::git_in;
use egregore_contracts::xdg::xdg_path;

use crate::config::{ForgeKind, TemplatePlaces};
use crate::error::{Error, Result};
use crate::placeholders::{OwnPlaceholders, PROJECT_FILE, machine_file};
use crate::places::Texts;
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
    placeholders: &["summary", "hypothesis", "kind", "repo", "model", "occurrences", "fingerprint"],
};

/// The visible signature at the end of each forge comment an agent posts.
pub const COMMENT_SIGNATURE: Template = Template {
    name: "comment-signature",
    shipped: include_str!("templates/comment-signature.md"),
    project_file: ProjectFile::At(".agents/templates/comment-signature.md"),
    placeholders: &["model", "work"],
};

/// Every template a person can edit.
pub const TEMPLATES: [Template; 3] = [PULL_REQUEST, SNAG, COMMENT_SIGNATURE];

/// A template that egregore ships and a project or a machine can replace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Template {
    name: &'static str,
    shipped: &'static str,
    project_file: ProjectFile,
    placeholders: &'static [&'static str],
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

    /// Returns the names of the placeholders that egregore fills in.
    #[must_use]
    pub const fn placeholders(&self) -> &'static [&'static str] {
        self.placeholders
    }

    /// Finds the template in use in `scope`: the project's file, then the machine's, then the shipped text. Fills in the
    /// placeholders that the person added.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] naming the path when a file exists and cannot be read, such as a dangling symlink, or
    /// when a project's file links out of the checkout or to a file that git does not track. It never goes on to the next
    /// place, because the person would not learn that egregore ignores their template. The same holds for a file of
    /// placeholders, which can also fail to parse.
    pub fn find(&self, scope: &TemplateScope) -> Result<FoundTemplate> {
        let on_disk = Texts::default();
        Ok(self.find_written(scope, &on_disk)?.with(&own_placeholders(scope, &on_disk)?))
    }

    /// Finds the template as [`Self::find`] does, with the drafted texts of `texts` in place of the files, and fills
    /// nothing in.
    pub(crate) fn find_written(&self, scope: &TemplateScope, texts: &Texts) -> Result<FoundTemplate> {
        if let Some(path) = self.project_path(scope, texts)?
            && let Some(text) = read_if_present(&path, texts)?
        {
            refuse_link_to_untracked(self.project_file.root(scope), &path)?;
            return Ok(self.found(text, TemplateSource::Project(path)));
        }
        self.find_on_machine(scope.machine_dir.as_deref(), texts)
    }

    /// Finds the template that a project without a file of its own gets, and fills nothing in.
    pub(crate) fn find_on_machine(&self, machine_dir: Option<&Path>, texts: &Texts) -> Result<FoundTemplate> {
        if let Some(path) = machine_dir.map(|dir| self.machine_path(dir))
            && let Some(text) = read_if_present(&path, texts)?
        {
            return Ok(self.found(text, TemplateSource::Machine(path)));
        }
        Ok(self.as_shipped())
    }

    pub(crate) fn machine_path(&self, machine_dir: &Path) -> PathBuf {
        machine_dir.join(self.name).with_extension("md")
    }

    /// Returns the project's file, or the first place that egregore looks for one when there is none.
    pub(crate) fn project_path_or_first(&self, scope: &TemplateScope, texts: &Texts) -> Result<PathBuf> {
        let first = || {
            let places = scope.forge.pull_request_template_places();
            let file = places.directories.first().into_iter().chain(places.names.first());
            self.project_file.root(scope).join(file.collect::<PathBuf>())
        };
        Ok(self.project_path(scope, texts)?.unwrap_or_else(first))
    }

    /// Returns whether a project on some forge can keep the template at `relative`, a path from the repository root.
    pub(crate) fn is_kept_at(&self, relative: &Path) -> bool {
        match self.project_file {
            ProjectFile::At(path) => relative == Path::new(path),
            ProjectFile::ReadByForge => {
                let (Some(directory), Some(file)) =
                    (relative.parent(), relative.file_name().and_then(|name| name.to_str()))
                else {
                    return false;
                };
                [ForgeKind::GitHub, ForgeKind::GitLab, ForgeKind::Forgejo].into_iter().any(|forge| {
                    let places = forge.pull_request_template_places();
                    places.directories.iter().any(|place| directory == Path::new(place))
                        && places.names.iter().any(|name| places.letter_case.matches(name, file))
                })
            }
        }
    }

    /// Returns the template as egregore ships it, whatever files exist.
    #[must_use]
    pub fn as_shipped(&self) -> FoundTemplate {
        self.found(self.shipped.to_owned(), TemplateSource::Shipped)
    }

    const fn found(&self, text: String, source: TemplateSource) -> FoundTemplate {
        FoundTemplate { template: *self, text, source }
    }

    fn project_path(&self, scope: &TemplateScope, texts: &Texts) -> Result<Option<PathBuf>> {
        let root = self.project_file.root(scope);
        match self.project_file {
            ProjectFile::At(path) => Ok(Some(root.join(path))),
            ProjectFile::ReadByForge => first_in(root, scope.forge.pull_request_template_places(), texts),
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
    /// Returns the text, where only the placeholders that egregore fills in are left.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Returns the template with the placeholders `own` filled in.
    pub(crate) fn with(self, own: &OwnPlaceholders) -> Self {
        Self { text: own.fill(&self.text), ..self }
    }

    #[must_use]
    pub const fn source(&self) -> &TemplateSource {
        &self.source
    }

    /// Returns the placeholders in the template that nothing fills in. A template that egregore fills nothing into has
    /// none.
    #[must_use]
    pub fn unfilled_placeholders(&self) -> Vec<&str> {
        let known = self.template.placeholders;
        if known.is_empty() {
            return Vec::new();
        }
        placeholders(&self.text).into_iter().filter(|name| !known.contains(name)).collect()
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

/// Returns the placeholders that a person added in `scope`: the machine's, with the project's on top.
fn own_placeholders(scope: &TemplateScope, texts: &Texts) -> Result<OwnPlaceholders> {
    let machine = scope.machine_dir.as_deref().map(|dir| read_placeholders(&machine_file(dir), texts)).transpose()?;
    Ok(machine.unwrap_or_default().under(project_placeholders(&scope.main_checkout, texts)?))
}

/// Returns the placeholders that a person added to the project whose main checkout is at `root`.
pub(crate) fn project_placeholders(root: &Path, texts: &Texts) -> Result<OwnPlaceholders> {
    let path = root.join(PROJECT_FILE);
    refuse_link_to_untracked(root, &path)?;
    read_placeholders(&path, texts)
}

/// Returns the placeholders in the file at `path`, or none when there is no file.
pub(crate) fn read_placeholders(path: &Path, texts: &Texts) -> Result<OwnPlaceholders> {
    let text = read_if_present(path, texts)?;
    text.map_or_else(|| Ok(OwnPlaceholders::default()), |text| OwnPlaceholders::parse(&text))
        .map_err(|err| Error::Config(format!("{}: {}", path.display(), err.into_reason())))
}

/// Returns the first file under `checkout` that `places` names.
fn first_in(checkout: &Path, places: TemplatePlaces, texts: &Texts) -> Result<Option<PathBuf>> {
    for directory in places.directories {
        let files = files_in(&checkout.join(directory), texts)?;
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
fn files_in(directory: &Path, texts: &Texts) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    match fs::read_dir(directory) {
        Ok(entries) => {
            for entry in entries {
                let path = entry.map_err(|err| unreadable(directory, &err))?.path();
                if !path.is_dir() {
                    files.push(path);
                }
            }
        }
        Err(err) if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => {}
        Err(err) => return Err(unreadable(directory, &err)),
    }
    texts.apply_drafts(directory, &mut files);
    files.sort();
    Ok(files)
}

/// Reads the file at `path`, or returns `None` when nothing is there. A dangling symlink is an error.
fn read_if_present(path: &Path, texts: &Texts) -> Result<Option<String>> {
    if let Some(drafted) = texts.drafted(path) {
        return Ok(drafted.map(str::to_owned));
    }
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == io::ErrorKind::NotFound && !path.is_symlink() => Ok(None),
        Err(err) => Err(unreadable(path, &err)),
    }
}

/// Refuses a project's template or placeholders at `path` when a link on the way to it leads out of `checkout`, or to a file there that git
/// does not track. A merged branch could otherwise point the comment signature at a secret of this machine, such as an
/// ignored `.env`, which agents would then post.
pub(crate) fn refuse_link_to_untracked(checkout: &Path, path: &Path) -> Result<()> {
    // Nothing is at the path of a template that is only drafted.
    if !path.exists() && !path.is_symlink() {
        return Ok(());
    }
    let resolve = |path: &Path| fs::canonicalize(path).map_err(|err| unreadable(path, &err));
    let (root, target) = (resolve(checkout)?, resolve(path)?);
    let Ok(target) = target.strip_prefix(&root) else {
        return Err(Error::Config(format!("{} links to a file outside the project", path.display())));
    };
    if path.strip_prefix(checkout).is_ok_and(|named| named == target) || is_tracked(&root, target)? {
        return Ok(());
    }
    Err(Error::Config(format!("{} links to a file that git does not track", path.display())))
}

/// Returns whether git tracks the file at `relative` in the checkout at `root`.
fn is_tracked(root: &Path, relative: &Path) -> Result<bool> {
    let listed = git_in(root).args(["--literal-pathspecs", "ls-files", "-z", "--"]).arg(relative).output();
    let listed = listed.map_err(|err| Error::Config(format!("cannot run git in {}: {err}", root.display())))?;
    Ok(listed.status.success() && !listed.stdout.is_empty())
}

fn unreadable(path: &Path, err: &io::Error) -> Error {
    Error::Config(format!("cannot read {}: {err}", path.display()))
}

#[cfg(test)]
mod tests;
