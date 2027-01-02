//! The issue templates of a project: the Markdown files that its forge offers for a new issue.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::ForgeKind;
use crate::library::front_matter;
use crate::places::{TextFile, Texts};

const EXTENSION: &str = "md";

/// The issue templates of a project, and where a new one goes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IssueTemplates {
    /// The folder of the first template, or the first folder that the forge reads when there is none.
    pub folder: PathBuf,
    pub files: Vec<IssueTemplate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IssueTemplate {
    pub path: PathBuf,
    /// The `name` in its front matter, or else the name of its file.
    pub name: String,
    pub text: String,
}

impl IssueTemplates {
    pub(crate) fn new(root: &Path, forge: ForgeKind, files: Vec<TextFile>) -> Self {
        let in_use = files.first().and_then(|file| file.path.parent()).map(Path::to_path_buf);
        let first = || root.join(forge.issue_template_dirs().iter().take(1).collect::<PathBuf>());
        Self { folder: in_use.unwrap_or_else(first), files: files.into_iter().map(IssueTemplate::from).collect() }
    }
}

impl From<TextFile> for IssueTemplate {
    fn from(TextFile { path, text }: TextFile) -> Self {
        #[derive(Deserialize)]
        struct FrontMatter {
            name: String,
        }
        let named = front_matter(&text).map(|FrontMatter { name }| name.trim().to_owned());
        let of_file = || path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
        let name = named.filter(|name| !name.is_empty()).unwrap_or_else(of_file);
        Self { path, name, text }
    }
}

/// Returns the issue templates that `forge` reads in the checkout at `root`, in the order of its folders.
pub(crate) fn issue_template_paths(root: &Path, forge: ForgeKind, texts: &Texts) -> Vec<PathBuf> {
    let folders = forge.issue_template_dirs().iter();
    folders.flat_map(|dir| texts.files_in(&root.join(dir))).filter(|path| is_markdown(path)).collect()
}

/// Returns whether some forge reads an issue template at `relative`, a path from the repository root.
pub(crate) fn is_issue_template(relative: &Path) -> bool {
    let mut folders = ForgeKind::ALL.into_iter().flat_map(ForgeKind::issue_template_dirs);
    is_markdown(relative) && folders.any(|dir| relative.parent() == Some(Path::new(dir)))
}

fn is_markdown(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == EXTENSION)
}
